use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use elsmith::trust::Allowlist;
use serde_json::{Value, json};

const HEADER: &str = ";;; -*- lexical-binding: t; -*-\n";
const WAIT: Duration = Duration::from_secs(30);

struct Session {
    dir: tempfile::TempDir,
    child: Child,
    input: ChildStdin,
    output: Receiver<Value>,
    messages: Vec<Value>,
    id: u64,
}

fn uri(file: &Path) -> String {
    url::Url::from_file_path(file).unwrap().to_string()
}

fn emacs() -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join("emacs"))
        .find(|path| path.is_absolute() && path.is_file())
}

/// The cache file name and contents of the catalog of the system Emacs, extracted once per run.
fn catalog() -> &'static (OsString, Vec<u8>) {
    static CATALOG: OnceLock<(OsString, Vec<u8>)> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let cache = tempfile::tempdir().unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_elsmith"))
            .args(["catalog", "build-catalog", "--emacs"])
            .arg(emacs().unwrap())
            .env("ELSMITH_CONFIG_DIR", cache.path().join("config"))
            .env("XDG_CACHE_HOME", cache.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let file = PathBuf::from(report["CacheFile"].as_str().unwrap());
        (file.file_name().unwrap().into(), fs::read(&file).unwrap())
    })
}

impl Session {
    fn start(capabilities: Value, trusted: bool, emacs: Option<&Path>) -> Self {
        Self::start_with_args(capabilities, trusted, emacs, &[])
    }

    fn start_with_args(
        capabilities: Value,
        trusted: bool,
        emacs: Option<&Path>,
        args: &[&str],
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        fs::create_dir(&root).unwrap();
        let config = dir.path().join("config");
        if trusted {
            Allowlist::add(&config, &root).unwrap();
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_elsmith"));
        command.args(["server", "run-server", "--debug"]).args(args);
        if let Some(emacs) = emacs {
            // The server ignores the seeded file when `emacs` is a wrapper script.
            let (name, contents) = catalog();
            let seeded = dir.path().join("cache/elsmith/catalog");
            fs::create_dir_all(&seeded).unwrap();
            fs::write(seeded.join(name), contents).unwrap();
            command.arg("--emacs").arg(emacs);
        } else {
            command.env("PATH", "");
        }
        let mut child = command
            .env("ELSMITH_CONFIG_DIR", &config)
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .env_remove("EMACSLOADPATH")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n != 0) {
                let length = line
                    .trim()
                    .strip_prefix("Content-Length: ")
                    .unwrap()
                    .parse()
                    .unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line, "\r\n");
                line.clear();
                let mut data = vec![0; length];
                reader.read_exact(&mut data).unwrap();
                if sender.send(serde_json::from_slice(&data).unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut session = Self {
            dir,
            child,
            input,
            output,
            messages: Vec::new(),
            id: 0,
        };
        let result = session.call(
            "initialize",
            json!({
                "rootUri": uri(&root),
                "capabilities": capabilities,
            }),
        );
        assert!(result.get("result").is_some(), "{result}");
        session.notify("initialized", json!({}));
        session
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join("workspace").join(name)
    }

    fn send(&mut self, message: Value) {
        let message = serde_json::to_vec(&message).unwrap();
        write!(self.input, "Content-Length: {}\r\n\r\n", message.len()).unwrap();
        self.input.write_all(&message).unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.id += 1;
        let id = self.id;
        self.send(json!({"jsonrpc": "2.0", "method": method, "id": id, "params": params}));
        id
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params);
        self.wait(|message| message["id"] == id)
    }

    fn wait(&mut self, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let message = self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|err| panic!("{err}: {:#?}", self.messages));
            let matched = predicate(&message);
            self.messages.push(message.clone());
            if matched {
                return message;
            }
        }
    }

    fn drain(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        while let Ok(message) = self
            .output
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            self.messages.push(message);
        }
    }

    fn open(&mut self, file: &Path, version: i32, text: &str) {
        self.notify("textDocument/didOpen", json!({
            "textDocument": {"uri": uri(file), "languageId": "emacs-lisp", "version": version, "text": text}
        }));
    }

    fn change(&mut self, file: &Path, version: i32, text: &str) {
        self.notify("textDocument/didChange", json!({
            "textDocument": {"uri": uri(file), "version": version}, "contentChanges": [{"text": text}]
        }));
    }

    fn document_notification(&mut self, method: &str, file: &Path) {
        self.notify(method, json!({"textDocument": {"uri": uri(file)}}));
    }

    fn pull(&mut self, file: &Path, previous: Option<&Value>) -> Value {
        let mut params = json!({"textDocument": {"uri": uri(file)}});
        if let Some(previous) = previous {
            params["previousResultId"] = previous.clone();
        }
        self.call("textDocument/diagnostic", params)["result"].clone()
    }

    fn revoke(&mut self) {
        let config = self.dir.path().join("config");
        Allowlist::remove(&config, &self.dir.path().join("workspace")).unwrap();
        self.notify("workspace/didChangeConfiguration", json!({"settings": {}}));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn items(report: &Value) -> &[Value] {
    report.as_array().unwrap()
}

fn code<'a>(items: &'a [Value], code: &str) -> &'a Value {
    items
        .iter()
        .find(|item| item["code"] == code)
        .unwrap_or_else(|| panic!("{code}: {items:?}"))
}

fn published(message: &Value) -> bool {
    message["method"] == "textDocument/publishDiagnostics"
}

fn progress_create(message: &Value) -> bool {
    message["method"] == "window/workDoneProgress/create"
}

#[test]
fn push_ranges_count_emoji_and_clear_after_an_edit() {
    let mut wire = Session::start(
        json!({"textDocument": {"publishDiagnostics": {"versionSupport": true}}}),
        false,
        None,
    );
    let file = wire.file("sample.el");
    wire.open(&file, 0, "(message \"日本😀\") )\n");
    let push = wire.wait(published);
    let params = &push["params"];
    assert_eq!(params["version"], 0);
    assert_eq!(
        code(items(&params["diagnostics"]), "syntax")["range"],
        json!({
            "start": {"line": 0, "character": 17},
            "end": {"line": 0, "character": 18},
        })
    );
    wire.change(&file, 1, "(message \"日本😀\")\n");
    assert_eq!(
        wire.wait(published)["params"],
        json!({"uri": uri(&file), "version": 1, "diagnostics": []})
    );
}

#[test]
fn pull_result_ids_code_actions_and_same_version_reopen() {
    let caps = json!({
        "workspace": {"diagnostics": {"refreshSupport": true}, "workspaceEdit": {"documentChanges": true}},
        "textDocument": {"diagnostic": {}, "codeAction": {
            "codeActionLiteralSupport": {"codeActionKind": {"valueSet": ["quickfix", "refactor.rewrite"]}},
            "dataSupport": true,
            "resolveSupport": {"properties": ["edit"]}
        }}
    });
    let mut wire = Session::start(caps, false, None);
    let file = wire.file("sample.el");
    let text = format!("{HEADER}(defun one (x) x)\n(let ((unused 0)) (one))\n");
    wire.open(&file, 1, &text);
    let refresh = wire.wait(|message| message["method"] == "workspace/diagnostic/refresh");
    wire.send(json!({"jsonrpc": "2.0", "id": refresh["id"], "result": null}));
    let first = wire.pull(&file, None);
    let id = &first["resultId"];
    code(items(&first["items"]), "arity");
    let unused = code(items(&first["items"]), "unused-local");
    assert_eq!(
        wire.pull(&file, Some(id)),
        json!({"kind": "unchanged", "resultId": id})
    );
    let actions = wire.call(
        "textDocument/codeAction",
        json!({
            "textDocument": {"uri": uri(&file)},
            "range": unused["range"],
            "context": {"diagnostics": [unused], "only": ["quickfix"]}
        }),
    );
    let action = &items(&actions["result"])[0];
    assert!(action.get("edit").is_none());
    let resolved = wire.call("codeAction/resolve", action.clone());
    assert_eq!(
        resolved["result"]["edit"]["documentChanges"][0]["edits"][0]["newText"],
        "_unused"
    );
    wire.document_notification("textDocument/didClose", &file);
    wire.open(&file, 1, "(defun one (x) x)\n(one 1)\n");
    assert_eq!(
        wire.call("codeAction/resolve", action.clone())["error"]["code"],
        -32801
    );
    let current = wire.pull(&file, Some(id));
    assert_eq!(current["kind"], "full");
    assert!(items(&current["items"]).is_empty());
    assert_ne!(&current["resultId"], id);
    assert!(!wire.messages.iter().any(published));
}

#[test]
fn footer_cookie_is_an_explicit_refactor() {
    let mut wire = Session::start(json!({"textDocument": {"diagnostic": {}}}), false, None);
    let file = wire.file("sample.el");
    wire.open(
        &file,
        0,
        "#!/bin/sh\n(message \"hi\")\n;; Local Variables:\n;; lexical-binding: t\n;; End:\n",
    );
    let report = wire.pull(&file, None);
    let footer = code(items(&report["items"]), "footer-lexical-binding");
    let params = json!({
        "textDocument": {"uri": uri(&file)},
        "range": footer["range"],
        "context": {"diagnostics": [footer], "only": ["quickfix"]}
    });
    assert_eq!(
        wire.call("textDocument/codeAction", params.clone())["result"],
        json!([])
    );
    let mut params = params;
    params["context"]["only"] = json!(["refactor"]);
    let actions = wire.call("textDocument/codeAction", params);
    let action = &items(&actions["result"])[0];
    assert_eq!(action["kind"], "refactor.rewrite");
    assert_eq!(
        action["edit"]["changes"][uri(&file)][0]["range"]["start"]["line"],
        1
    );
}

fn eval_diagnostics(message: &Value) -> bool {
    published(message)
        && items(&message["params"]["diagnostics"]).iter().any(|item| {
            matches!(
                item["source"].as_str(),
                Some("elsmith-bytecomp" | "elsmith-checkdoc" | "elsmith-package-lint")
            )
        })
}

#[test]
fn byte_compile_and_checkdoc_report_structured_ranges_and_no_elc() {
    let Some(emacs) = emacs() else {
        return;
    };
    let mut wire = Session::start(
        json!({"window": {"workDoneProgress": true}}),
        true,
        Some(&emacs),
    );
    let file = wire.file("sample.el");
    let text = format!("{HEADER}(defun els-test ()\n  \"bad doc\"\n  \"日本😀\" els-unknown)\n");
    fs::write(&file, &text).unwrap();
    wire.open(&file, 1, &text);
    wire.document_notification("textDocument/didSave", &file);
    let create = wire.wait(progress_create);
    wire.send(json!({"jsonrpc": "2.0", "id": create["id"], "result": null}));
    let result = wire.wait(eval_diagnostics);
    let diagnostics = items(&result["params"]["diagnostics"]);
    let compiled = diagnostics
        .iter()
        .find(|item| {
            item["source"] == "elsmith-bytecomp"
                && item["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("els-unknown"))
        })
        .unwrap();
    assert_eq!(
        compiled["range"]["start"],
        json!({"line": 3, "character": 9})
    );
    assert!(
        diagnostics
            .iter()
            .any(|item| item["source"] == "elsmith-checkdoc")
    );
    assert!(!file.with_extension("elc").exists());
    assert!(
        wire.messages.iter().any(
            |item| item["method"] == "$/progress" && item["params"]["value"]["kind"] == "begin"
        )
    );
    assert!(
        wire.messages
            .iter()
            .any(|item| item["method"] == "$/progress" && item["params"]["value"]["kind"] == "end")
    );
    wire.revoke();
    assert!(!eval_diagnostics(&wire.wait(published)));
}

#[test]
fn project_macros_expand_on_demand_and_cache_the_result() {
    let Some(emacs) = emacs() else {
        return;
    };
    let mut wire = Session::start(
        json!({"window": {"workDoneProgress": true}}),
        true,
        Some(&emacs),
    );
    let file = wire.file("sample.el");
    let text = format!("{HEADER}(defmacro els-twice (x) (list 'progn x x))\n(els-twice 7)\n");
    fs::write(&file, &text).unwrap();
    wire.open(&file, 1, &text);
    let params = json!({"command": "elsmith.expandMacro", "arguments": [{
        "uri": uri(&file), "position": {"line": 2, "character": 2}
    }]});
    let id = wire.request("workspace/executeCommand", params.clone());
    let create = wire.wait(progress_create);
    wire.send(json!({"jsonrpc": "2.0", "id": create["id"], "error": {"code": -32601, "message": "Unsupported"}}));
    assert_eq!(
        wire.wait(|message| message["id"] == id)["result"],
        json!({"once": "(progn 7 7)", "all": "(progn 7 7)"})
    );
    assert_eq!(
        wire.call("workspace/executeCommand", params.clone())["result"]["once"],
        "(progn 7 7)"
    );
    assert_eq!(
        wire.messages
            .iter()
            .filter(|message| progress_create(message))
            .count(),
        1
    );
    assert!(
        !wire
            .messages
            .iter()
            .any(|message| message["method"] == "$/progress")
    );
    wire.revoke();
    assert!(
        wire.call("workspace/executeCommand", params)
            .get("error")
            .is_some()
    );
}

#[test]
fn macro_expansion_honors_shorthands_inhibit_prefix_and_local_variables_end() {
    let Some(emacs) = emacs() else {
        return;
    };
    let mut wire = Session::start(json!({}), true, Some(&emacs));
    let file = wire.file("shorthand-macro.el");
    let text = format!(
        "{HEADER}(defun d-item () 1)\n(defun #_d-item () 2)\n(defmacro d-wrap (x) (list 'list ''from-shorthand x))\n(defmacro #_d-wrap (x) (list 'list ''from-inhibited x))\n(defun d-caller ()\n(d-wrap (d-item))\n(#_d-wrap (#_d-item)))\n;; Local Variables:\n;; read-symbol-shorthands: ((\"d-\" . \"my-\"))\n;; End:\n;; Trailing note outside block: read-symbol-shorthands: ((\"d-\" . \"wrong-\"))\n"
    );
    fs::write(&file, &text).unwrap();
    wire.open(&file, 1, &text);

    let short_line = text
        .lines()
        .position(|line| line.starts_with("(d-wrap "))
        .unwrap();
    let short_id = wire.request(
        "workspace/executeCommand",
        json!({
            "command": "elsmith.expandMacro",
            "arguments": [{"uri": uri(&file), "position": {"line": short_line, "character": 2}}]
        }),
    );
    let short_res = wire.wait(|message| message["id"] == short_id)["result"].clone();
    assert_eq!(
        short_res,
        json!({
            "once": "(list 'from-shorthand (my-item))",
            "all": "(list 'from-shorthand (my-item))"
        })
    );

    let raw_line = text
        .lines()
        .position(|line| line.starts_with("(#_d-wrap "))
        .unwrap();
    let raw_id = wire.request(
        "workspace/executeCommand",
        json!({
            "command": "elsmith.expandMacro",
            "arguments": [{"uri": uri(&file), "position": {"line": raw_line, "character": 3}}]
        }),
    );
    let raw_res = wire.wait(|message| message["id"] == raw_id)["result"].clone();
    assert_eq!(
        raw_res,
        json!({
            "once": "(list 'from-inhibited (d-item))",
            "all": "(list 'from-inhibited (d-item))"
        })
    );
}

fn run_pass(emacs: &Path, package: Option<&str>) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sample.el");
    fs::write(&file, format!("{HEADER}(message \"hello\")\n")).unwrap();
    if let Some(package) = package {
        fs::write(dir.path().join("package-lint.el"), package).unwrap();
    }
    fs::write(
        dir.path().join("pass.el"),
        include_bytes!("../src/oracle/pass.el"),
    )
    .unwrap();
    fs::write(
        dir.path().join("request.json"),
        json!({
            "file": file, "loadPaths": [dir.path()]
        })
        .to_string(),
    )
    .unwrap();
    let output = Command::new(emacs)
        .args(["-Q", "--batch", "-l", "pass.el"])
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&fs::read(dir.path().join("result.json")).unwrap()).unwrap()
}

#[test]
fn optional_package_lint_distinguishes_missing_empty_findings_and_failure() {
    let Some(emacs) = emacs() else {
        return;
    };
    let missing = run_pass(&emacs, None);
    assert_eq!(
        missing["packageLint"],
        json!({"status": "missing", "findings": []})
    );

    let empty = run_pass(
        &emacs,
        Some("(defun package-lint-buffer () nil) (provide 'package-lint)"),
    );
    assert_eq!(
        empty["packageLint"],
        json!({"status": "ok", "findings": []})
    );

    let finding = run_pass(
        &emacs,
        Some(
            "(defun package-lint-buffer () '((2 3 warning \"A lint finding\"))) (provide 'package-lint)",
        ),
    );
    assert_eq!(finding["packageLint"]["status"], "ok");
    assert_eq!(
        finding["packageLint"]["findings"][0]["message"],
        "A lint finding"
    );
    assert_eq!(
        finding["packageLint"]["findings"][0]["start"],
        HEADER.chars().count() + 3
    );

    let failed = run_pass(
        &emacs,
        Some("(defun package-lint-buffer () (error \"lint failed\")) (provide 'package-lint)"),
    );
    assert_eq!(
        failed["packageLint"],
        json!({"status": "failed", "findings": [], "message": "lint failed"})
    );
}

struct DelayedEmacs {
    temp: tempfile::TempDir,
    emacs: PathBuf,
}

impl DelayedEmacs {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("emacs");
        let path = env::var_os("PATH").unwrap();
        let tool = |name| {
            env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|path| path.is_absolute() && path.is_file())
                .unwrap()
        };
        let marker = temp.path().join("spawned");
        let extracted = temp.path().join("catalog.json");
        let stored: Value = serde_json::from_slice(&catalog().1).unwrap();
        fs::write(&extracted, stored["catalog"].to_string()).unwrap();
        let result = json!({
            "byteCompile": [{"source": "elsmith-bytecomp", "start": 0, "severity": 2, "message": "delayed result"}],
            "checkdoc": [], "packageLint": {"status": "missing", "findings": []}
        });
        fs::write(
            &script,
            format!(
                "#!{shell}\nif [ \"$4\" != ./pass.el ]; then exec '{cat}' '{extracted}' > catalog.json; fi\n\
             '{sleep}' 120 &\nchild=$!\n\
             set -m\n'{sleep}' 120 &\ndetached=$!\nset +m\n\
             printf '%s %s %s\\n' \"$$\" \"$child\" \"$detached\" >> '{marker}'\n\
             printf '%s' '{result}' > result.json\n\
             wait \"$child\"\n",
                shell = tool("bash").display(),
                cat = tool("cat").display(),
                extracted = extracted.display(),
                sleep = tool("sleep").display(),
                marker = marker.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            temp,
            emacs: script,
        }
    }

    fn pids(&self) -> Vec<libc::pid_t> {
        fs::read_to_string(self.temp.path().join("spawned"))
            .unwrap_or_default()
            .split_whitespace()
            .map(|pid| pid.parse().unwrap())
            .collect()
    }
}

fn until(mut finished: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !finished() {
        assert!(Instant::now() < deadline, "condition did not become true");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn gone(pids: &[libc::pid_t]) -> bool {
    pids.iter().all(|pid| {
        let missing = unsafe { libc::kill(*pid, 0) } == -1;
        missing && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    })
}

fn start_delayed(wire: &mut Session, file: &Path, oracle: &DelayedEmacs) -> Vec<libc::pid_t> {
    let previous = oracle.pids().len();
    wire.document_notification("textDocument/didSave", file);
    wire.wait(progress_create);
    until(|| oracle.pids().len() == previous + 3);
    let pids = oracle.pids()[previous..].to_vec();
    let group = |pid| unsafe { libc::getpgid(pid) };
    assert_eq!(group(pids[0]), group(pids[1]));
    assert_ne!(
        group(pids[0]),
        group(pids[2]),
        "the third process is detached"
    );
    pids
}

#[test]
fn delayed_jobs_are_killed_on_change_reopen_revocation_and_parent_exit() {
    if emacs().is_none() {
        return;
    }
    let fake = DelayedEmacs::new();
    let mut wire = Session::start(
        json!({
            "window": {"workDoneProgress": true},
            "textDocument": {"diagnostic": {}}
        }),
        true,
        Some(&fake.emacs),
    );
    let file = wire.file("sample.el");
    let text = format!("{HEADER}(message \"hello\")\n");
    fs::write(&file, &text).unwrap();
    wire.open(&file, 3, &text);

    let pids = start_delayed(&mut wire, &file, &fake);
    wire.change(&file, 4, &text);
    until(|| gone(&pids));
    let pids = start_delayed(&mut wire, &file, &fake);
    wire.document_notification("textDocument/didClose", &file);
    wire.open(&file, 4, &text);
    until(|| gone(&pids));
    let first = wire.pull(&file, None);
    assert_eq!(first["items"], json!([]));

    let pids = start_delayed(&mut wire, &file, &fake);
    wire.revoke();
    until(|| gone(&pids));
    assert_eq!(
        wire.pull(&file, Some(&first["resultId"]))["kind"],
        "unchanged"
    );
    assert!(!wire.messages.iter().any(published));

    let config = wire.dir.path().join("config");
    Allowlist::add(&config, &wire.dir.path().join("workspace")).unwrap();
    wire.notify("workspace/didChangeConfiguration", json!({"settings": {}}));
    let pids = start_delayed(&mut wire, &file, &fake);
    wire.child.kill().unwrap();
    wire.child.wait().unwrap();
    until(|| gone(&pids));
}

#[test]
fn jobs_defer_for_dirty_siblings_and_untrusted_workspaces_never_spawn_them() {
    if emacs().is_none() {
        return;
    }
    let fake = DelayedEmacs::new();
    let capabilities = json!({"window": {"workDoneProgress": true}});
    {
        let mut wire = Session::start(capabilities.clone(), false, Some(&fake.emacs));
        let file = wire.file("sample.el");
        let text = format!("{HEADER}(message \"hello\")\n");
        fs::write(&file, &text).unwrap();
        wire.open(&file, 1, &text);
        wire.document_notification("textDocument/didSave", &file);
        wire.call(
            "textDocument/diagnostic",
            json!({"textDocument": {"uri": uri(&file)}}),
        );
        wire.drain(Duration::from_millis(400));
        assert!(!wire.messages.iter().any(progress_create));
        assert!(fake.pids().is_empty());
    }

    let mut wire = Session::start(capabilities, true, Some(&fake.emacs));
    let dep = wire.file("els-dep.el");
    let file = wire.file("sample.el");
    let dependency = format!("{HEADER}(provide 'els-dep)\n");
    let dirty = format!("{dependency}(defvar els-dep-dirty)\n");
    let text = format!("{HEADER}(require 'els-dep)\n");
    fs::write(&dep, &dependency).unwrap();
    fs::write(&file, &text).unwrap();
    wire.open(&dep, 1, &dirty);
    wire.open(&file, 1, &text);
    wire.document_notification("textDocument/didSave", &file);
    wire.call(
        "textDocument/diagnostic",
        json!({"textDocument": {"uri": uri(&file)}}),
    );
    wire.drain(Duration::from_millis(400));
    assert!(!wire.messages.iter().any(progress_create));
    assert!(fake.pids().is_empty());

    fs::write(&dep, &dirty).unwrap();
    wire.notify(
        "workspace/didChangeWatchedFiles",
        json!({
            "changes": [{"uri": uri(&dep), "type": 2}]
        }),
    );
    let create = wire.wait(progress_create);
    wire.send(json!({"jsonrpc": "2.0", "id": create["id"], "result": null}));
    wire.wait(|message| message["method"] == "$/progress");
    until(|| fake.pids().len() == 3);
    wire.notify(
        "window/workDoneProgress/cancel",
        json!({"token": create["params"]["token"]}),
    );
    until(|| gone(&fake.pids()));
    assert!(!wire.messages.iter().any(eval_diagnostics));
}

#[test]
fn static_symbol_diagnostics_offer_a_require_only_for_a_resolved_provider() {
    let Some(emacs) = emacs() else {
        return;
    };
    let mut wire = Session::start(
        json!({"textDocument": {"diagnostic": {}}}),
        false,
        Some(&emacs),
    );
    let file = wire.file("sample.el");
    let dependency = wire.file("els-lib.el");
    let provider = format!("{HEADER}(defun els-lib-hello () 0)\n(provide 'els-lib)\n");
    fs::write(&dependency, &provider).unwrap();
    let text = format!("{HEADER}(els-lib-hello)\n(els-diagnostic-unknown)\n");
    wire.open(&file, 1, &text);
    wire.call(
        "textDocument/hover",
        json!({
            "textDocument": {"uri": uri(&file)}, "position": {"line": 1, "character": 2}
        }),
    );
    let report = wire.pull(&file, None);
    let diagnostics = items(&report["items"]);
    code(diagnostics, "unbound-symbol");
    let missing = code(diagnostics, "missing-require");
    let actions = wire.call(
        "textDocument/codeAction",
        json!({
            "textDocument": {"uri": uri(&file)}, "range": missing["range"],
            "context": {"only": ["quickfix"], "diagnostics": [missing]}
        }),
    );
    assert_eq!(items(&actions["result"]).len(), 1);
    assert_eq!(
        actions["result"][0]["edit"]["changes"][uri(&file)][0]["newText"],
        "(require 'els-lib)\n\n"
    );

    let workspace = wire.call(
        "workspace/diagnostic",
        json!({
            "previousResultIds": [{"uri": uri(&file), "value": report["resultId"]}]
        }),
    );
    let docs = items(&workspace["result"]["items"]);
    assert!(docs.iter().any(|item| item["uri"] == uri(&file)
        && item["version"] == 1
        && item["kind"] == "unchanged"));
    assert!(
        docs.iter()
            .any(|item| item["uri"] == uri(&dependency) && item["version"].is_null())
    );
}

#[test]
fn timeout_and_shutdown_reap_the_emacs_process_group() {
    if emacs().is_none() {
        return;
    }
    let fake = DelayedEmacs::new();
    let mut wire = Session::start(
        json!({"window": {"workDoneProgress": true}}),
        true,
        Some(&fake.emacs),
    );
    let file = wire.file("sample.el");
    let text = format!("{HEADER}(message \"hello\")\n");
    fs::write(&file, &text).unwrap();
    wire.open(&file, 1, &text);
    let start = Instant::now();
    let pids = start_delayed(&mut wire, &file, &fake);
    until(|| gone(&pids));
    assert!(start.elapsed() >= Duration::from_secs(10));

    let pids = start_delayed(&mut wire, &file, &fake);
    assert_eq!(wire.call("shutdown", Value::Null)["result"], Value::Null);
    wire.notify("exit", Value::Null);
    assert!(wire.child.wait().unwrap().success());
    assert!(gone(&pids));
    assert!(!wire.messages.iter().any(eval_diagnostics));
}

#[test]
fn diagnostic_controls_suppress_configured_static_and_oracle_findings() {
    let Some(emacs) = emacs() else {
        return;
    };
    let mut wire = Session::start(
        json!({"textDocument": {"diagnostic": {}}}),
        true,
        Some(&emacs),
    );
    let dependency = wire.file("els-lib.el");
    let file = wire.file("sample.el");
    fs::write(
        &dependency,
        format!("{HEADER}(defun els-lib-hello () 0)\n(provide 'els-lib)\n"),
    )
    .unwrap();
    let text = format!("{HEADER}(els-lib-hello)\n(let ((unused 1)) nil)\n");
    fs::write(&file, &text).unwrap();
    fs::write(
        wire.file("elsmith.toml"),
        "[diagnostics]\ndisabled = [\"missing-require\"]\n",
    )
    .unwrap();
    wire.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": uri(&wire.file("elsmith.toml")), "type": 2}]}),
    );
    wire.open(&file, 1, &text);
    // Wait for workspace & catalog to finish reloading with elsmith.toml.
    wire.call(
        "textDocument/hover",
        json!({
            "textDocument": {"uri": uri(&file)}, "position": {"line": 1, "character": 2}
        }),
    );
    let report = wire.pull(&file, None);
    let diagnostics = items(&report["items"]);
    assert!(
        diagnostics
            .iter()
            .all(|item| item["code"] != "missing-require"),
        "{diagnostics:?}"
    );
    code(diagnostics, "unused-local");

    // Re-enable missing-require and disable unused-local via didChangeConfiguration.
    wire.notify(
        "workspace/didChangeConfiguration",
        json!({
            "settings": {
                "diagnostics": {
                    "disabled": ["unused-local"],
                    "enabled": ["missing-require"]
                }
            }
        }),
    );
    wire.call(
        "textDocument/hover",
        json!({
            "textDocument": {"uri": uri(&file)}, "position": {"line": 1, "character": 2}
        }),
    );
    let updated = wire.pull(&file, None);
    let diagnostics = items(&updated["items"]);
    assert!(
        diagnostics
            .iter()
            .all(|item| item["code"] != "unused-local"),
        "{diagnostics:?}"
    );
    code(diagnostics, "missing-require");
}

#[test]
fn server_disable_flags_suppress_codes_after_every_configuration_layer() {
    let mut wire = Session::start_with_args(
        json!({"textDocument": {"diagnostic": {}}}),
        false,
        None,
        &[
            "--disable",
            "unused-local",
            "--disable",
            "footer-lexical-binding",
        ],
    );
    let file = wire.file("sample.el");
    let text = format!("{HEADER}(defun one (x) x)\n(let ((unused 0)) (one))\n");
    fs::write(&file, &text).unwrap();
    wire.open(&file, 1, &text);
    let report = wire.pull(&file, None);
    let diagnostics = items(&report["items"]);
    code(diagnostics, "arity");
    assert!(
        diagnostics
            .iter()
            .all(|item| item["code"] != "unused-local"),
        "{diagnostics:?}"
    );

    wire.notify(
        "workspace/didChangeConfiguration",
        json!({"settings": {"diagnostics": {"enabled": ["unused-local"], "disabled": ["arity"]}}}),
    );
    let updated = wire.pull(&file, None);
    let diagnostics = items(&updated["items"]);
    assert!(
        diagnostics
            .iter()
            .all(|item| item["code"] != "unused-local" && item["code"] != "arity"),
        "{diagnostics:?}"
    );
}

fn unknown<'a>(items: &'a [Value], name: &str) -> Option<&'a Value> {
    items.iter().find(|item| {
        item["code"] == "unbound-symbol"
            && item["message"]
                .as_str()
                .is_some_and(|message| message.ends_with(&format!("`{name}`")))
    })
}

#[test]
fn required_libraries_bind_minor_mode_keymaps_and_loaded_autoloads() {
    let Some(emacs) = emacs() else {
        return;
    };
    let mut wire = Session::start(
        json!({"textDocument": {"diagnostic": {}}}),
        false,
        Some(&emacs),
    );
    let deps = wire.dir.path().join("deps");
    fs::create_dir(&deps).unwrap();
    fs::write(
        deps.join("demo-src.el"),
        format!(
            "{HEADER}(define-minor-mode demo-src-mode \"Doc.\"\n  :keymap `(([remap vc-diff] . ignore)))\n(define-minor-mode demo-plain-mode \"Doc.\")\n(provide 'demo-src)\n"
        ),
    )
    .unwrap();
    fs::write(
        deps.join("demo-bin.elc"),
        b";ELC\x1f\0\0\0\n(defvar demo-bin-mode-map (byte-code \"\\300\\207\" [nil] 1) (#$ . 1))\n(defalias 'demo-bin-mode #[256 \"\\300\\207\" [nil] 2])\n(provide 'demo-bin)\n",
    )
    .unwrap();
    fs::write(wire.file("elsmith.toml"), "load_paths = [\"../deps\"]\n").unwrap();
    wire.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": uri(&wire.file("elsmith.toml")), "type": 1}]}),
    );
    let file = wire.file("init.el");
    let text = format!(
        "{HEADER}(require 'demo-src)\n(require 'demo-bin)\n(require 'cl-lib)\n(defun init-use (xs)\n  (list demo-src-mode-map demo-src-mode-hook demo-bin-mode-map demo-plain-mode-map)\n  (demo-src-mode 1)\n  (cl-remove-if #'null xs))\n"
    );
    fs::write(&file, &text).unwrap();
    let other = wire.file("other.el");
    let other_text = format!("{HEADER}(defun other-use (xs) (cl-remove-if #'null xs))\n");
    fs::write(&other, &other_text).unwrap();
    wire.open(&file, 1, &text);
    wire.open(&other, 1, &other_text);
    wire.call(
        "textDocument/hover",
        json!({
            "textDocument": {"uri": uri(&file)}, "position": {"line": 4, "character": 3}
        }),
    );
    let report = wire.pull(&file, None);
    let diagnostics = items(&report["items"]);
    for bound in [
        "demo-src-mode-map",
        "demo-src-mode-hook",
        "demo-bin-mode-map",
        "demo-src-mode",
        "cl-remove-if",
    ] {
        assert!(
            unknown(diagnostics, bound).is_none(),
            "{bound}: {diagnostics:?}"
        );
    }
    assert!(
        unknown(diagnostics, "demo-plain-mode-map").is_some(),
        "{diagnostics:?}"
    );

    let report = wire.pull(&other, None);
    assert!(
        unknown(items(&report["items"]), "cl-remove-if").is_some(),
        "{report:?}"
    );
}

#[test]
fn reload_preserves_diagnostics_without_flicker_and_refreshes_closed_files() {
    let Some(emacs) = emacs() else {
        return;
    };
    let mut wire = Session::start(
        json!({
            "workspace": {"diagnostics": {"refreshSupport": true}},
            "textDocument": {"diagnostic": {}}
        }),
        false,
        Some(&emacs),
    );
    let mut seen = 0usize;
    fn ack_refresh(wire: &mut Session, seen: &mut usize) {
        let refresh = if let Some(pos) = wire.messages[*seen..]
            .iter()
            .position(|message| message["method"] == "workspace/diagnostic/refresh")
        {
            *seen += pos + 1;
            wire.messages[*seen - 1].clone()
        } else {
            let found = wire.wait(|message| message["method"] == "workspace/diagnostic/refresh");
            *seen = wire.messages.len();
            found
        };
        wire.send(json!({"jsonrpc": "2.0", "id": refresh["id"], "result": null}));
    }

    // Initial background loader completion notifies pull clients even with zero open buffers.
    ack_refresh(&mut wire, &mut seen);

    let dependency = wire.file("els-lib.el");
    let closed = wire.file("closed.el");
    let file = wire.file("sample.el");
    fs::write(
        &dependency,
        format!("{HEADER}(defun els-lib-hello () 0)\n(provide 'els-lib)\n"),
    )
    .unwrap();
    fs::write(&closed, format!("{HEADER}(els-closed-unknown)\n")).unwrap();
    let text = format!("{HEADER}(els-lib-hello)\n(let ((unused 1)) nil)\n");
    fs::write(&file, &text).unwrap();
    wire.notify(
        "workspace/didChangeWatchedFiles",
        json!({
            "changes": [
                {"uri": uri(&dependency), "type": 1},
                {"uri": uri(&closed), "type": 1}
            ]
        }),
    );
    ack_refresh(&mut wire, &mut seen);

    wire.open(&file, 1, &text);
    ack_refresh(&mut wire, &mut seen);
    wire.call(
        "textDocument/hover",
        json!({
            "textDocument": {"uri": uri(&file)},
            "position": {"line": 1, "character": 2}
        }),
    );
    // Acknowledge any queued refresh before testing configuration changes.
    while let Some(pos) = wire.messages[seen..]
        .iter()
        .position(|m| m["method"] == "workspace/diagnostic/refresh")
    {
        seen += pos + 1;
        let id = wire.messages[seen - 1]["id"].clone();
        wire.send(json!({"jsonrpc": "2.0", "id": id, "result": null}));
    }

    let initial = wire.pull(&file, None);
    let initial_items = items(&initial["items"]);
    code(initial_items, "missing-require");
    code(initial_items, "unused-local");

    // didChangeConfiguration without trust change must not drop workspace/catalog diagnostics.
    wire.notify(
        "workspace/didChangeConfiguration",
        json!({"settings": {"diagnostics": {"disabled": ["unused-local"]}}}),
    );
    let after_cfg = wire.pull(&file, None);
    let after_cfg_items = items(&after_cfg["items"]);
    code(after_cfg_items, "missing-require");
    assert!(
        after_cfg_items
            .iter()
            .all(|item| item["code"] != "unused-local"),
        "{after_cfg_items:?}"
    );
    ack_refresh(&mut wire, &mut seen);

    // Updating a closed file on disk must emit workspace/diagnostic/refresh even when open buffer findings are unchanged.
    fs::write(&closed, format!("{HEADER}(defun els-closed-ok () 0)\n")).unwrap();
    wire.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": uri(&closed), "type": 2}]}),
    );
    ack_refresh(&mut wire, &mut seen);

    // Reloading via elsmith.toml must keep previous catalog/workspace active without dropping missing-require.
    fs::write(wire.file("elsmith.toml"), "[diagnostics]\ndisabled = []\n").unwrap();
    wire.notify(
        "workspace/didChangeWatchedFiles",
        json!({"changes": [{"uri": uri(&wire.file("elsmith.toml")), "type": 1}]}),
    );
    let during_reload = wire.pull(&file, None);
    code(items(&during_reload["items"]), "missing-require");
    ack_refresh(&mut wire, &mut seen);
}

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{env, fs};

use serde_json::{Value, json};

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_elsmith"))
}

fn send(input: &mut impl Write, bytes: &[u8]) {
    write!(input, "Content-Length: {}\r\n\r\n", bytes.len()).unwrap();
    input.write_all(bytes).unwrap();
}

fn session(workdir: &Path, messages: &[Value], invalid_json: bool) -> Output {
    let mut child = binary()
        .args(["server", "run-server", "--debug"])
        .current_dir(workdir)
        .env("PATH", "")
        .env("ELSMITH_CONFIG_DIR", workdir.join("user-config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut input = child.stdin.take().unwrap();
        if invalid_json {
            send(&mut input, b"{");
        }
        for message in messages {
            send(&mut input, &serde_json::to_vec(message).unwrap());
        }
    }
    child.wait_with_output().unwrap()
}

fn responses(mut bytes: &[u8]) -> Vec<Value> {
    let mut messages = Vec::new();
    while !bytes.is_empty() {
        let separator = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let header = str::from_utf8(&bytes[..separator]).unwrap();
        let length = header
            .strip_prefix("Content-Length: ")
            .unwrap()
            .parse()
            .unwrap();
        let (body, rest) = bytes[separator + 4..].split_at(length);
        messages.push(serde_json::from_slice(body).unwrap());
        bytes = rest;
    }
    messages
}

#[test]
fn works_without_emacs_and_workspace_settings_cannot_execute_a_process() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let script = dir.join("workspace-emacs");
    let marker = dir.join("spawned");
    let path = env::var_os("PATH").unwrap_or_default();
    let shell = std::iter::once(PathBuf::from("/bin/sh"))
        .chain(env::split_paths(&path).map(|dir| dir.join("sh")))
        .find(|path| path.is_absolute() && path.is_file())
        .expect("the test needs a POSIX shell for its executable");
    fs::write(
        &script,
        format!(
            "#!{}\nprintf spawned > \"${{0%/*}}/spawned\"\n",
            shell.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        Command::new(shell)
            .arg(&script)
            .current_dir(dir)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(fs::read_to_string(&marker).unwrap(), "spawned");
    fs::remove_file(&marker).unwrap();
    fs::write(
        dir.join("elsmith.toml"),
        "trustWorkspace = true\nemacs_path = \"./workspace-emacs\"\n",
    )
    .unwrap();
    let settings = json!({"trustWorkspace": true, "emacs_path": script});
    let uri = url::Url::from_directory_path(dir).unwrap();
    let fake_uri = uri.join("sample.el").unwrap();
    let output = session(
        dir,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":uri.as_str(),"capabilities":{},"initializationOptions":settings}}),
            json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
            json!({"jsonrpc":"2.0","method":"workspace/didChangeConfiguration","params":{"settings":settings}}),
            json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":fake_uri.as_str(),"languageId":"emacs-lisp","version":0,"text":"(message \"日本😀\")\r\n"}}}),
            json!({"jsonrpc":"2.0","method":"textDocument/didSave","params":{"textDocument":{"uri":fake_uri.as_str()}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"workspace/executeCommand","params":{"command":"elsmith.trustWorkspace","arguments":[settings]}}),
            json!({"jsonrpc":"2.0","id":3,"method":"shutdown"}),
            json!({"jsonrpc":"2.0","method":"exit"}),
        ],
        false,
    );
    assert!(output.status.success());
    assert!(!marker.exists());
    assert!(!dir.join("user-config/trusted-roots.toml").exists());
    let log = str::from_utf8(&output.stderr).unwrap();
    assert_eq!(
        log.matches("Trust epoch 0, 0/1 file workspace roots trusted")
            .count(),
        2
    );
    let messages = responses(&output.stdout);
    assert_eq!(messages.len(), 3);
    assert_eq!(
        messages[0]["result"]["capabilities"]["positionEncoding"],
        "utf-16"
    );
    assert_eq!(messages[1]["error"]["code"], -32602);
    assert!(messages[2]["result"].is_null());
}

#[test]
fn lifecycle_and_rpc_errors_have_the_expected_codes() {
    let temp = tempfile::tempdir().unwrap();
    for exit in [
        json!({"jsonrpc":"2.0","method":"exit"}),
        json!({"jsonrpc":"2.0","method":"exit","params":{}}),
        json!({"jsonrpc":"2.0","method":"exit","params":null}),
    ] {
        let output = session(temp.path(), std::slice::from_ref(&exit), false);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let output = session(
            temp.path(),
            &[
                json!({"jsonrpc":"2.0","id":0,"method":"shutdown"}),
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{"general":{"positionEncodings":["utf-32","utf-8"]}}}}),
                json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
                json!({"jsonrpc":"2.0","id":"a","method":"unknown"}),
                json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":"a"}}),
                json!({"jsonrpc":"2.0","id":2,"method":"shutdown"}),
                json!({"jsonrpc":"2.0","id":3,"method":"initialize","params":{"capabilities":{}}}),
                exit,
            ],
            true,
        );
        assert!(output.status.success());
        let responses = responses(&output.stdout);
        assert_eq!(responses.len(), 6);
        assert_eq!(responses[0]["error"]["code"], -32700);
        assert_eq!(responses[0]["id"], Value::Null);
        assert_eq!(responses[1]["error"]["code"], -32002);
        assert_eq!(
            responses[2]["result"]["capabilities"]["positionEncoding"],
            "utf-32"
        );
        assert_eq!(responses[3]["error"]["code"], -32601);
        assert_eq!(responses[3]["id"], "a");
        assert!(responses[4]["result"].is_null());
        assert_eq!(responses[5]["error"]["code"], -32600);
    }
}

#[test]
fn file_check_and_trust_use_pascal_case_and_cli_exit_codes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let run = |args: &[&str]| {
        binary()
            .args(args)
            .current_dir(dir)
            .env("PATH", "")
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env_remove("ELSMITH_CONFIG_DIR")
            .output()
            .unwrap()
    };
    let text = "#!/bin/sh\r\n;; -*- lexical-binding: t; -*-\r\n\"日本😀\"\r\n";
    fs::write(dir.join("sample.el"), text).unwrap();
    let output = run(&["check", "check-file", "--file", "sample.el"]);
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"File":"sample.el","LexicalBinding":true,"Lines":3,"Bytes":text.len(),"Diagnostics":[]})
    );
    assert!(run(&["check", "check-file", "help"]).status.success());
    fs::write(dir.join("help"), text).unwrap();
    let file_named_help = run(&["check", "check-file", "--file", "help"]);
    assert!(file_named_help.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&file_named_help.stdout).unwrap()["File"],
        "help"
    );
    let version = format!(" {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(
        run(&["--version"]).stdout,
        format!("elsmith{version}").as_bytes()
    );
    let nested_version = run(&["server", "run-server", "--version"]);
    assert!(nested_version.status.success());
    assert!(nested_version.stdout.ends_with(version.as_bytes()));
    assert_eq!(run(&["check", "check-file"]).status.code(), Some(252));
    assert_eq!(
        run(&["check", "check-file", "--file", "missing"])
            .status
            .code(),
        Some(254)
    );
    let bad_server_disable = run(&["server", "run-server", "--disable", "disable"]);
    assert_eq!(bad_server_disable.status.code(), Some(254));
    assert!(bad_server_disable.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&bad_server_disable.stderr)
            .contains("Unknown diagnostic `disable`")
    );
    assert_eq!(
        run(&["server", "run-server", "--log-file", "missing/log"])
            .status
            .code(),
        Some(255)
    );
    let add = run(&["trust", "add-root", "--path", "."]);
    assert!(add.status.success(), "{:?}", add);
    assert!(dir.join("config/elsmith/trusted-roots.toml").exists());
    assert_eq!(
        serde_json::from_slice::<Value>(&add.stdout).unwrap(),
        json!({"Roots":[dir.canonicalize().unwrap()]})
    );
    assert_eq!(run(&["trust", "list-roots"]).stdout, add.stdout);
    let remove = run(&["trust", "remove-root", "--path", "."]);
    assert!(remove.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&remove.stdout).unwrap(),
        json!({"Roots":[]})
    );
}

#[test]
fn navigates_within_a_file_over_stdio() {
    let temp = tempfile::tempdir().unwrap();
    let uri = "file:///tmp/nav.el";
    let text = ";;; nav.el --- Navigation -*- lexical-binding: t -*-\r\n;;; Code:\r\n(defun nav-emoji (😀 x) \"Doc 日本.\" (list 😀 x))\r\n(nav-emoji 1 2)\r\n(provide 'nav)\r\n;;; nav.el ends here\r\n";
    let at = |line: u32, character: u32| json!({"line": line, "character": character});
    let doc = json!({"uri": uri});
    let request = |id: u32, method: &str, params: Value| json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    let output = session(
        temp.path(),
        &[
            request(1, "initialize", json!({"capabilities":{}})),
            json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
            json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"emacs-lisp","version":1,"text":text}}}),
            request(
                2,
                "textDocument/definition",
                json!({"textDocument":doc,"position":at(3, 4)}),
            ),
            request(
                3,
                "textDocument/references",
                json!({"textDocument":doc,"position":at(2, 18),"context":{"includeDeclaration":true}}),
            ),
            request(
                4,
                "textDocument/documentHighlight",
                json!({"textDocument":doc,"position":at(2, 40)}),
            ),
            request(
                5,
                "textDocument/documentSymbol",
                json!({"textDocument":doc}),
            ),
            request(6, "textDocument/foldingRange", json!({"textDocument":doc})),
            request(
                7,
                "textDocument/selectionRange",
                json!({"textDocument":doc,"positions":[at(2, 43)]}),
            ),
            request(
                8,
                "textDocument/declaration",
                json!({"textDocument":doc,"position":at(3, 4)}),
            ),
            request(9, "shutdown", Value::Null),
            json!({"jsonrpc":"2.0","method":"exit"}),
        ],
        false,
    );
    let messages = responses(&output.stdout);
    let capabilities = &messages[0]["result"]["capabilities"];
    for provider in [
        "documentSymbolProvider",
        "definitionProvider",
        "declarationProvider",
        "referencesProvider",
        "documentHighlightProvider",
        "foldingRangeProvider",
        "selectionRangeProvider",
    ] {
        assert_eq!(capabilities[provider], true, "{provider}");
    }
    let range =
        |line: u32, start: u32, end: u32| json!({"start": at(line, start), "end": at(line, end)});
    assert_eq!(
        messages[1]["result"],
        json!([{"uri": uri, "range": range(2, 7, 16)}])
    );
    assert_eq!(
        messages[2]["result"],
        json!([{"uri": uri, "range": range(2, 18, 20)}, {"uri": uri, "range": range(2, 40, 42)}])
    );
    assert_eq!(
        messages[3]["result"],
        json!([{"range": range(2, 18, 20), "kind": 3}, {"range": range(2, 40, 42), "kind": 2}])
    );
    assert_eq!(messages[4]["result"][0]["name"], "Code:");
    assert_eq!(messages[4]["result"][0]["children"][0]["name"], "nav-emoji");
    assert_eq!(
        messages[4]["result"][0]["children"][0]["selectionRange"],
        range(2, 7, 16)
    );
    assert!(
        messages[5]["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|fold| fold["kind"] == "region")
    );
    assert_eq!(messages[6]["result"][0]["range"], range(2, 43, 44));
    assert_eq!(
        messages[6]["result"][0]["parent"]["range"],
        range(2, 34, 45)
    );
    assert_eq!(messages[7]["result"], messages[1]["result"]);
    assert_eq!(messages[8]["result"], Value::Null);
}

#[test]
fn file_check_accepts_stdin_and_optionally_fails_at_a_diagnostic_threshold() {
    let temp = tempfile::tempdir().unwrap();
    let run = |input: &[u8], args: &[&str]| {
        // Invalid options can make the child exit before it reads stdin.
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(input).unwrap();
        drop(writer);
        binary()
            .args(["check", "check-file", "--file", "-"])
            .args(args)
            .env("PATH", "")
            .env("ELSMITH_CONFIG_DIR", temp.path())
            .stdin(reader)
            .output()
            .unwrap()
    };

    let warning = b";; -*- lexical-binding: t; -*-\r\n(let ((unused 1)) nil)\r\n";
    let default = run(warning, &[]);
    assert_eq!(default.status.code(), Some(0));
    let report = serde_json::from_slice::<Value>(&default.stdout).unwrap();
    assert_eq!(report["File"], "-");
    assert_eq!(report["LexicalBinding"], true);
    assert_eq!(report["Lines"], 2);
    assert_eq!(report["Bytes"], warning.len());
    assert_eq!(report["Diagnostics"][0]["Code"], "unused-local");
    assert_eq!(report["Diagnostics"][0]["Line"], 1);

    for (threshold, code) in [("error", 0), ("warning", 1)] {
        let output = run(warning, &["--fail-on", threshold]);
        assert_eq!(output.status.code(), Some(code));
        assert_eq!(output.stdout, default.stdout);
        assert!(output.stderr.is_empty());
    }
    let syntax_error = run(b"(", &["--fail-on", "error"]);
    assert_eq!(syntax_error.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&syntax_error.stdout).unwrap()["Diagnostics"][0]["Code"],
        "syntax"
    );
    let clean = run(b"nil", &["--fail-on", "warning"]);
    assert_eq!(clean.status.code(), Some(0));
    let suppressed = run(
        warning,
        &["--disable", "unused-local", "--fail-on", "warning"],
    );
    assert_eq!(suppressed.status.code(), Some(0));
    assert_eq!(
        serde_json::from_slice::<Value>(&suppressed.stdout).unwrap()["Diagnostics"],
        json!([])
    );
    let bad_disable = run(warning, &["--disable", "no-such-code"]);
    assert_eq!(bad_disable.status.code(), Some(254));
    for code in ["checkdoc", "bytecomp", "elsmith-package-lint"] {
        let emacs_only = run(warning, &["--disable", code]);
        assert_eq!(emacs_only.status.code(), Some(254), "{code}");
        let stderr = String::from_utf8_lossy(&emacs_only.stderr);
        assert!(
            stderr.contains(code) && stderr.contains("comes from Emacs"),
            "{stderr}"
        );
    }
    let invalid = run(&[0xff], &["--fail-on", "error"]);
    assert_eq!(invalid.status.code(), Some(254));
    assert!(invalid.stdout.is_empty());
}

#[test]
fn deeply_nested_input_does_not_overflow() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("deep.el");
    fs::write(&file, "(".repeat(1_000_000)).unwrap();
    let output = binary()
        .args(["check", "check-file", "--file"])
        .arg(&file)
        .env("PATH", "")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let diagnostics = report["Diagnostics"].as_array().unwrap();
    assert!(
        diagnostics.iter().any(|item| item["Code"] == "syntax"),
        "{report}"
    );
}

#[test]
fn cli_help_fail_closed_config_size_limit_and_lexical_trust_removal() {
    for sub in [
        &["--help"][..],
        &["server", "help"][..],
        &["server", "run-server", "--help"][..],
        &["check", "help"][..],
        &["check", "check-file", "--help"][..],
        &["catalog", "help"][..],
        &["catalog", "build-catalog", "--help"][..],
        &["catalog", "show-catalog", "--help"][..],
        &["trust", "help"][..],
        &["trust", "list-roots", "--help"][..],
        &["trust", "add-root", "--help"][..],
        &["trust", "remove-root", "--help"][..],
    ] {
        let out = binary().args(sub).output().unwrap();
        assert!(out.status.success(), "{sub:?}");
        let help = String::from_utf8_lossy(&out.stdout);
        assert!(help.contains("Usage:"), "{sub:?}: {help}");
    }

    let temp = tempfile::tempdir().unwrap();
    let cfg = temp.path().join("cfg");
    fs::create_dir_all(&cfg).unwrap();

    // Relative ELSMITH_CONFIG_DIR on trust must return 254.
    let rel = binary()
        .args(["trust", "list-roots"])
        .env("ELSMITH_CONFIG_DIR", "relative/cfg")
        .output()
        .unwrap();
    assert_eq!(rel.status.code(), Some(254));

    // Malformed trusted-roots.toml must return 254.
    fs::write(cfg.join("trusted-roots.toml"), "not = [valid\n").unwrap();
    let bad_trust = binary()
        .args(["trust", "list-roots"])
        .env("ELSMITH_CONFIG_DIR", &cfg)
        .output()
        .unwrap();
    assert_eq!(bad_trust.status.code(), Some(254));
    fs::remove_file(cfg.join("trusted-roots.toml")).unwrap();

    // Malformed config.toml must fail closed with 254 instead of falling back to PATH.
    fs::write(cfg.join("config.toml"), "emacs_path = [broken\n").unwrap();
    let sample = temp.path().join("ok.el");
    fs::write(&sample, "nil\n").unwrap();
    let bad_cfg = binary()
        .args(["check", "check-file", "--file"])
        .arg(&sample)
        .env("ELSMITH_CONFIG_DIR", &cfg)
        .output()
        .unwrap();
    assert_eq!(bad_cfg.status.code(), Some(254));
    fs::remove_file(cfg.join("config.toml")).unwrap();

    // Oversized (> 4 MiB) and non-UTF-8 files must fail with 254 and name the file.
    let huge = temp.path().join("huge.el");
    fs::write(&huge, vec![b' '; 4 * 1024 * 1024 + 1]).unwrap();
    let huge_out = binary()
        .args(["check", "check-file", "--file"])
        .arg(&huge)
        .env("ELSMITH_CONFIG_DIR", &cfg)
        .env("PATH", "")
        .output()
        .unwrap();
    assert_eq!(huge_out.status.code(), Some(254));
    let huge_err = String::from_utf8_lossy(&huge_out.stderr);
    assert!(
        huge_err.contains("huge.el") && huge_err.contains("4 MiB"),
        "{huge_err}"
    );

    let non_utf8 = temp.path().join("latin1.el");
    fs::write(&non_utf8, [0xff, 0xfe]).unwrap();
    let utf8_out = binary()
        .args(["check", "check-file", "--file"])
        .arg(&non_utf8)
        .env("ELSMITH_CONFIG_DIR", &cfg)
        .env("PATH", "")
        .output()
        .unwrap();
    assert_eq!(utf8_out.status.code(), Some(254));
    let utf8_err = String::from_utf8_lossy(&utf8_out.stderr);
    assert!(
        utf8_err.contains("latin1.el") && utf8_err.contains("valid UTF-8"),
        "{utf8_err}"
    );

    // Lexical normalization in remove-root removes a deleted directory passed with '..' segments.
    let root = temp.path().join("workspace-dir");
    fs::create_dir_all(&root).unwrap();
    let added = binary()
        .args(["trust", "add-root", "--path"])
        .arg(&root)
        .env("ELSMITH_CONFIG_DIR", &cfg)
        .output()
        .unwrap();
    assert!(added.status.success());
    let parent_canon = fs::canonicalize(temp.path()).unwrap();
    fs::remove_dir_all(&root).unwrap();
    let dotted = parent_canon.join("sub/../workspace-dir/.");
    let removed = binary()
        .args(["trust", "remove-root", "--path"])
        .arg(&dotted)
        .env("ELSMITH_CONFIG_DIR", &cfg)
        .output()
        .unwrap();
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    let roots: Value = serde_json::from_slice(&removed.stdout).unwrap();
    assert_eq!(roots["Roots"], json!([]));

    // Removing an unlisted path must return 254 and point to `list-roots`.
    let missing_remove = binary()
        .args(["trust", "remove-root", "--path"])
        .arg(&dotted)
        .env("ELSMITH_CONFIG_DIR", &cfg)
        .output()
        .unwrap();
    assert_eq!(missing_remove.status.code(), Some(254));
    assert!(
        String::from_utf8_lossy(&missing_remove.stderr).contains("list-roots"),
        "{}",
        String::from_utf8_lossy(&missing_remove.stderr)
    );
}

#[test]
fn text_and_table_reports_give_each_diagnostic_and_root_a_line() {
    let temp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(temp.path()).unwrap();
    let run = |args: &[&str]| {
        let output = binary()
            .args(args)
            .current_dir(&dir)
            .env("PATH", "")
            .env("ELSMITH_CONFIG_DIR", dir.join("config"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let text = ";; -*- lexical-binding: t; -*-\n(let ((日本 1) (long-name 2)) nil)\n(let ((a\u{7f}b 3)) nil)\n";
    fs::write(dir.join("sample.el"), text).unwrap();
    let check = |format: &str| {
        run(&[
            "--output",
            format,
            "check",
            "check-file",
            "--file",
            "sample.el",
        ])
    };
    assert_eq!(
        check("text"),
        format!(
            "Bytes\t{}\nDiagnostics\t3\nFile\tsample.el\nLexicalBinding\ttrue\nLines\t3\n\
             sample.el:2:8: warning: Unused local variable `日本` [unused-local]\n\
             sample.el:2:15: warning: Unused local variable `long-name` [unused-local]\n\
             sample.el:3:8: warning: Unused local variable `a\\u{{7f}}b` [unused-local]\n",
            text.len()
        )
    );
    let table = check("table");
    let (summary, diagnostics) = table.split_once("\n\n").unwrap();
    assert!(
        summary.starts_with("Field          | Value\n---------------+------\n"),
        "{summary}"
    );
    assert!(summary.contains("\nDiagnostics    | 3\n"), "{summary}");
    assert_eq!(
        diagnostics,
        "Line | Column | Severity | Code         | Message\n\
         -----+--------+----------+--------------+--------\n\
         2    | 8      | warning  | unused-local | Unused local variable `日本`\n\
         2    | 15     | warning  | unused-local | Unused local variable `long-name`\n\
         3    | 8      | warning  | unused-local | Unused local variable `a\\u{7f}b`\n"
    );

    fs::write(dir.join("sample.el"), "nil\n").unwrap();
    assert!(check("text").starts_with("Bytes\t4\nDiagnostics\t0\n"));
    assert!(!check("table").contains("Severity"));

    let list = |format: &str| run(&["--output", format, "trust", "list-roots"]);
    assert_eq!(list("text"), "Roots\t0\n");
    for name in ["one", "two"] {
        fs::create_dir(dir.join(name)).unwrap();
        run(&["trust", "add-root", "--path", name]);
    }
    let (one, two) = (dir.join("one"), dir.join("two"));
    let (one, two) = (one.display(), two.display());
    assert_eq!(list("text"), format!("Roots\t2\n{one}\n{two}\n"));
    assert_eq!(
        list("table"),
        format!("Field | Value\n------+------\nRoots | 2\n\nRoot\n----\n{one}\n{two}\n")
    );
}

#[test]
fn trusting_a_directory_that_contains_the_home_directory_requires_force() {
    let temp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    let home = base.join("home/me");
    fs::create_dir_all(home.join("project")).unwrap();
    let add = |path: &Path, args: &[&str]| {
        binary()
            .args(["trust", "add-root", "--path"])
            .arg(path)
            .args(args)
            .env("HOME", &home)
            .env("ELSMITH_CONFIG_DIR", base.join("config"))
            .output()
            .unwrap()
    };
    for broad in [Path::new("/"), &base.join("home"), &home] {
        let refused = add(broad, &[]);
        assert_eq!(refused.status.code(), Some(254), "{}", broad.display());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("--force"));
    }
    assert!(!base.join("config/trusted-roots.toml").exists());
    assert!(add(&home.join("project"), &[]).status.success());
    let forced = add(&home, &["--force"]);
    assert!(forced.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&forced.stdout).unwrap(),
        json!({"Roots": [home, home.join("project")]})
    );
}

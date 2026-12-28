use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::analysis::{Form, forms};
use crate::syntax::{Kind, Tree};
use crate::trust;

pub const DIAGNOSTIC_CODES: &[&str] = &[
    "syntax",
    "footer-lexical-binding",
    "unused-local",
    "missing-require",
    "unbound-symbol",
    "arity",
    "emacs-version-requirement",
    "key-binding-convention",
    "naming-convention",
    "package-header-convention",
    "loading-convention",
    "mode-and-custom-convention",
    "programming-convention",
    "byte-compile",
    "checkdoc",
    "package-lint",
];

/// The codes that only the Emacs job of the server reports.
const EMACS_DIAGNOSTIC_CODES: &[&str] = &["byte-compile", "checkdoc", "package-lint"];

const WORKSPACE_MARKERS: &[&str] = &["elsmith.toml", "Keg", "Eask", "Cask", ".git"];

/// The ancestors of `dir`, nearest first and including `dir`, that hold a project marker.
/// The filesystem root, the home directory and the parents of the home directory never count.
pub fn workspace_ancestors(dir: &Path) -> impl Iterator<Item = &Path> {
    dir.ancestors().filter(|dir| {
        WORKSPACE_MARKERS
            .iter()
            .any(|marker| dir.join(marker).exists())
            && !trust::is_broad(dir)
    })
}

pub fn canonical_diagnostic_name(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "syntax" => Some("syntax"),
        "footer-lexical-binding" => Some("footer-lexical-binding"),
        "unused-local" => Some("unused-local"),
        "missing-require" => Some("missing-require"),
        "unbound-symbol" => Some("unbound-symbol"),
        "arity" => Some("arity"),
        "emacs-version-requirement" => Some("emacs-version-requirement"),
        "key-binding-convention" => Some("key-binding-convention"),
        "naming-convention" => Some("naming-convention"),
        "package-header-convention" => Some("package-header-convention"),
        "loading-convention" => Some("loading-convention"),
        "mode-and-custom-convention" => Some("mode-and-custom-convention"),
        "programming-convention" => Some("programming-convention"),
        "byte-compile" | "bytecomp" | "elsmith-bytecomp" => Some("elsmith-bytecomp"),
        "checkdoc" | "elsmith-checkdoc" => Some("elsmith-checkdoc"),
        "package-lint" | "elsmith-package-lint" => Some("elsmith-package-lint"),
        _ => None,
    }
}

/// The keys of a table that no field reads, so that they can be reported.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnknownKeys(pub Vec<String>);

impl<'de> Deserialize<'de> for UnknownKeys {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Keys;
        impl<'de> serde::de::Visitor<'de> for Keys {
            type Value = UnknownKeys;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a table")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<UnknownKeys, A::Error> {
                let mut keys = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    map.next_value::<serde::de::IgnoredAny>()?;
                    keys.push(key);
                }
                keys.sort();
                Ok(UnknownKeys(keys))
            }
        }
        deserializer.deserialize_map(Keys)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct DiagnosticsConfig {
    #[serde(default)]
    pub disabled: Vec<String>,
    #[serde(default)]
    pub enabled: Vec<String>,
    #[serde(flatten)]
    pub unknown: UnknownKeys,
    #[serde(skip)]
    pub(crate) type_notes: Vec<String>,
    #[serde(skip)]
    pub(crate) ignored: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticFilter {
    disabled: HashSet<String>,
}

impl DiagnosticFilter {
    pub fn apply(&mut self, config: &DiagnosticsConfig, notes: &mut Vec<String>, origin: &str) {
        for note in &config.type_notes {
            notes.push(format!("{origin}: {note}"));
        }
        for key in &config.unknown.0 {
            notes.push(format!(
                "{origin}: diagnostics key `{key}` is ignored; expected `disabled` or `enabled`"
            ));
        }
        for raw in &config.disabled {
            match canonical_diagnostic_name(raw) {
                Some(canon) => {
                    self.disabled.insert(canon.to_owned());
                }
                None => notes.push(format!("{origin}: unknown diagnostic `{raw}` is ignored")),
            }
        }
        for raw in &config.enabled {
            match canonical_diagnostic_name(raw) {
                Some(canon) => {
                    self.disabled.remove(canon);
                }
                None => notes.push(format!("{origin}: unknown diagnostic `{raw}` is ignored")),
            }
        }
    }

    pub fn disable_strict(&mut self, names: &[String]) -> Result<(), String> {
        for raw in names {
            match canonical_diagnostic_name(raw) {
                Some(canon) => {
                    self.disabled.insert(canon.to_owned());
                }
                None => {
                    return Err(format!(
                        "Unknown diagnostic `{raw}`; expected one of: {}",
                        DIAGNOSTIC_CODES.join(", ")
                    ));
                }
            }
        }
        Ok(())
    }

    /// Like `disable_strict`, but rejects the codes that a static check never reports.
    pub fn disable_static(&mut self, names: &[String]) -> Result<(), String> {
        let emacs_only = names.iter().find(|raw| {
            canonical_diagnostic_name(raw).is_some_and(|canon| canon.starts_with("elsmith-"))
        });
        if let Some(raw) = emacs_only {
            let codes: Vec<_> = DIAGNOSTIC_CODES
                .iter()
                .filter(|code| !EMACS_DIAGNOSTIC_CODES.contains(code))
                .copied()
                .collect();
            return Err(format!(
                "Diagnostic `{raw}` comes from Emacs and is never part of a static check; expected one of: {}",
                codes.join(", ")
            ));
        }
        self.disable_strict(names)
    }

    pub fn merge(&mut self, other: &DiagnosticFilter) {
        self.disabled.extend(other.disabled.iter().cloned());
    }

    pub fn is_disabled(&self, code_or_source: &str) -> bool {
        canonical_diagnostic_name(code_or_source).is_some_and(|canon| self.disabled.contains(canon))
    }

    pub fn oracle_enabled(&self) -> bool {
        !(self.is_disabled("elsmith-bytecomp")
            && self.is_disabled("elsmith-checkdoc")
            && self.is_disabled("elsmith-package-lint"))
    }
}

pub fn diagnostics_from_lsp_value(value: &Value) -> Option<DiagnosticsConfig> {
    let section = value
        .get("diagnostics")
        .or_else(|| value.pointer("/elsmith/diagnostics"))?;
    let Some(object) = section.as_object() else {
        return Some(DiagnosticsConfig {
            type_notes: vec!["`diagnostics` must be a JSON object and was ignored".to_owned()],
            ignored: true,
            ..DiagnosticsConfig::default()
        });
    };
    let mut type_notes = Vec::new();
    let mut read_list = |key: &str| -> Vec<String> {
        let Some(raw) = object.get(key) else {
            return Vec::new();
        };
        let Some(items) = raw.as_array() else {
            type_notes.push(format!(
                "`diagnostics.{key}` must be an array of strings and was ignored"
            ));
            return Vec::new();
        };
        let mut out = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            match item.as_str() {
                Some(text) => out.push(text.to_owned()),
                None => type_notes.push(format!(
                    "`diagnostics.{key}[{idx}]` must be a string and was ignored"
                )),
            }
        }
        out
    };
    let disabled = read_list("disabled");
    let enabled = read_list("enabled");
    let mut unknown: Vec<String> = object
        .keys()
        .filter(|key| !matches!(key.as_str(), "disabled" | "enabled"))
        .cloned()
        .collect();
    unknown.sort();
    Some(DiagnosticsConfig {
        disabled,
        enabled,
        unknown: UnknownKeys(unknown),
        type_notes,
        ignored: false,
    })
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct UserConfig {
    #[serde(default)]
    pub emacs_path: Option<PathBuf>,
    #[serde(default)]
    pub load_paths: Vec<PathBuf>,
    #[serde(default)]
    pub diagnostics: DiagnosticsConfig,
    #[serde(flatten)]
    pub unknown: UnknownKeys,
}

impl UserConfig {
    pub fn load(dir: &Path) -> Result<Self, String> {
        match fs::read_to_string(dir.join("config.toml")) {
            Ok(text) => toml::from_str(&text).map_err(|err| format!("config.toml: {err}")),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!("config.toml: {err}")),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct ProjectFile {
    #[serde(default)]
    load_paths: Vec<String>,
    #[serde(default)]
    ignored_paths: Vec<String>,
    #[serde(default)]
    diagnostics: DiagnosticsConfig,
    #[serde(flatten)]
    other: toml::Table,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadPath {
    pub path: PathBuf,
    pub source: &'static str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    pub root: PathBuf,
    pub load_paths: Vec<LoadPath>,
    pub ignored: Vec<PathBuf>,
    pub diagnostics: DiagnosticFilter,
    pub notes: Vec<String>,
    /// The packages that `Keg`, `Eask` and `Cask` declare.
    pub packages: Vec<String>,
}

impl Environment {
    pub fn json(&self) -> Value {
        json!({
            "Root": self.root,
            "LoadPath": self.load_paths.iter().map(|entry| json!({"Path": entry.path, "Source": entry.source})).collect::<Vec<_>>(),
            "Ignored": self.ignored,
            "Notes": self.notes,
        })
    }

    pub fn is_ignored(&self, path: &Path) -> bool {
        self.ignored.iter().any(|ignored| path.starts_with(ignored))
    }
}

fn strings(form: &Form, text: &str) -> Vec<String> {
    match form {
        Form::Atom {
            kind: Kind::String,
            start,
            end,
        } => vec![unquote(&text[*start..*end])],
        Form::List { items, .. } => items
            .iter()
            .filter_map(|item| match item {
                Form::Atom {
                    kind: Kind::String,
                    start,
                    end,
                } => Some(unquote(&text[*start..*end])),
                _ => None,
            })
            .collect(),
        Form::Prefixed {
            prefix: Kind::Quote,
            inner: Some(inner),
            ..
        } => strings(inner, text),
        _ => Vec::new(),
    }
}

fn unquote(literal: &str) -> String {
    let body = literal
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(literal);
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('\n') | None => {}
                Some(other) => out.push(other),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn symbol<'a>(form: &Form, text: &'a str) -> Option<&'a str> {
    match form {
        Form::Atom {
            kind: Kind::Symbol,
            start,
            end,
        } => Some(&text[*start..*end]),
        _ => None,
    }
}

fn eask_load_paths(text: &str) -> Vec<String> {
    let tree = Tree::parse_str(text);
    let mut out = Vec::new();
    for form in forms(&tree) {
        let Form::List { items, .. } = &form else {
            continue;
        };
        if let Some(head) = items.first().and_then(|head| symbol(head, text))
            && matches!(head, "load-path" | "load-paths")
        {
            for item in &items[1..] {
                out.extend(strings(item, text));
            }
        }
    }
    out
}

const DIR_LOCAL_VARIABLES: &[&str] = &["elisp-flymake-byte-compile-load-path", "load-path"];
const DIR_LOCAL_MODES: &[&str] = &["nil", "emacs-lisp-mode", "lisp-data-mode", "prog-mode"];

fn dir_locals_load_paths(text: &str) -> Vec<String> {
    let tree = Tree::parse_str(text);
    let Some(first) = forms(&tree).into_iter().next() else {
        return Vec::new();
    };
    let alist = match first {
        Form::Prefixed {
            prefix: Kind::Quote,
            inner: Some(inner),
            ..
        } => *inner,
        other => other,
    };
    let Form::List { items: modes, .. } = alist else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in &modes {
        let Form::List { items, .. } = entry else {
            continue;
        };
        let Some(mode) = items.first().and_then(|mode| symbol(mode, text)) else {
            continue;
        };
        if !DIR_LOCAL_MODES.contains(&mode) {
            continue;
        }
        let variables: Vec<&Form> = match items.as_slice() {
            [
                _,
                Form::Atom {
                    kind: Kind::Dot, ..
                },
                Form::List { items, .. },
            ] => items.iter().collect(),
            [_, rest @ ..] => rest.iter().collect(),
            [] => Vec::new(),
        };
        for variable in variables {
            let Form::List { items: pair, .. } = variable else {
                continue;
            };
            let Some(name) = pair.first().and_then(|name| symbol(name, text)) else {
                continue;
            };
            if !DIR_LOCAL_VARIABLES.contains(&name) {
                continue;
            }
            let value = match pair.as_slice() {
                [
                    _,
                    Form::Atom {
                        kind: Kind::Dot, ..
                    },
                    value,
                ] => Some(value),
                [_, value] => Some(value),
                _ => None,
            };
            if let Some(value) = value {
                out.extend(strings(value, text));
            }
        }
    }
    out
}

fn parse_version(name: &str) -> Option<Vec<u64>> {
    let parts: Option<Vec<u64>> = name
        .split('.')
        .map(|part| part.parse::<u64>().ok())
        .collect();
    parts.filter(|parts| !parts.is_empty())
}

fn major_minor(version: &str) -> Option<&str> {
    let mut parts = version.splitn(3, '.');
    let major = parts.next()?;
    let minor = parts.next()?;
    Some(&version[..major.len() + 1 + minor.len()])
}

fn package_dirs(root: &Path, dot: &str, version: Option<&str>) -> Vec<PathBuf> {
    let base = root.join(dot);
    let Ok(entries) = fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.join("elpa").is_dir())
        .collect();
    versions.sort_by(|a, b| {
        let name_a = a.file_name().and_then(|name| name.to_str()).unwrap_or("");
        let name_b = b.file_name().and_then(|name| name.to_str()).unwrap_or("");
        parse_version(name_b)
            .cmp(&parse_version(name_a))
            .then_with(|| name_b.cmp(name_a))
    });
    if let Some(version) = version {
        let matched = versions
            .iter()
            .find(|path| path.file_name().is_some_and(|name| name == version))
            .or_else(|| {
                let short = major_minor(version)?;
                versions
                    .iter()
                    .find(|path| path.file_name().is_some_and(|name| name == short))
            })
            .cloned();
        if let Some(matched) = matched {
            versions = vec![matched];
        } else {
            versions.truncate(1);
        }
    } else {
        versions.truncate(1);
    }
    let mut out = Vec::new();
    for version in versions {
        let Ok(packages) = fs::read_dir(version.join("elpa")) else {
            continue;
        };
        let mut packages: Vec<PathBuf> = packages
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.is_dir()
                    && path
                        .file_name()
                        .is_some_and(|name| name != "archives" && name != "gnupg")
            })
            .collect();
        packages.sort();
        out.extend(packages);
    }
    out
}

pub struct Inputs<'a> {
    pub user: &'a UserConfig,
    pub emacs_version: Option<&'a str>,
    pub trusted: bool,
    pub emacs_load_path: Option<OsString>,
}

pub fn resolve(root: &Path, inputs: &Inputs) -> Environment {
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let mut env = Environment {
        root: root.clone(),
        ..Environment::default()
    };
    let push = |env: &mut Environment, path: PathBuf, source: &'static str| {
        let Ok(real) = fs::canonicalize(&path) else {
            return;
        };
        if real.is_dir() && !env.load_paths.iter().any(|entry| entry.path == real) {
            env.load_paths.push(LoadPath { path: real, source });
        }
    };
    for path in &inputs.user.load_paths {
        if path.is_absolute() {
            push(&mut env, path.clone(), "config.toml");
        } else {
            env.notes.push(format!(
                "config.toml load path is not absolute: {}",
                path.display()
            ));
        }
    }
    let mut diagnostics = DiagnosticFilter::default();
    diagnostics.apply(&inputs.user.diagnostics, &mut env.notes, "config.toml");
    match fs::read_to_string(root.join("elsmith.toml")) {
        Ok(text) => match toml::from_str::<ProjectFile>(&text) {
            Ok(project) => {
                for path in project.load_paths {
                    push(&mut env, root.join(path), "elsmith.toml");
                }
                for path in project.ignored_paths {
                    let path = root.join(path);
                    env.ignored.push(fs::canonicalize(&path).unwrap_or(path));
                }
                diagnostics.apply(&project.diagnostics, &mut env.notes, "elsmith.toml");
                for key in project.other.keys() {
                    env.notes
                        .push(format!("elsmith.toml key `{key}` is ignored"));
                }
            }
            Err(err) => env.notes.push(format!("elsmith.toml: {err}")),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => env.notes.push(format!("elsmith.toml: {err}")),
    }
    env.diagnostics = diagnostics;
    for (file, dot) in [("Keg", ".keg"), ("Eask", ".eask"), ("Cask", ".cask")] {
        let Ok(text) = fs::read_to_string(root.join(file)) else {
            continue;
        };
        let source: &'static str = match file {
            "Keg" => "Keg",
            "Eask" => "Eask",
            _ => "Cask",
        };
        env.packages
            .extend(crate::package::manifest_packages(&text));
        if file == "Eask" {
            for path in eask_load_paths(&text) {
                push(&mut env, root.join(path), source);
            }
        }
        for dir in package_dirs(&root, dot, inputs.emacs_version) {
            push(&mut env, dir, source);
        }
    }
    if let Ok(text) = fs::read_to_string(root.join(".dir-locals.el")) {
        for path in dir_locals_load_paths(&text) {
            push(&mut env, root.join(path), ".dir-locals.el");
        }
    }
    push(&mut env, root.join("lisp"), "lisp");
    push(&mut env, root.join("test"), "test");
    push(&mut env, root.clone(), "root");
    if inputs.trusted
        && let Some(paths) = &inputs.emacs_load_path
    {
        for path in std::env::split_paths(paths) {
            if path.is_absolute() {
                push(&mut env, path, "EMACSLOADPATH");
            }
        }
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(user: &UserConfig) -> Inputs<'_> {
        Inputs {
            user,
            emacs_version: Some("31.1"),
            trusted: false,
            emacs_load_path: Some(OsString::from("/nonexistent")),
        }
    }

    #[test]
    fn resolves_static_load_paths_in_priority_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for path in [
            "extra",
            "lisp",
            "test",
            "vendor",
            "ignored",
            ".keg/31.1/elpa/dep-1.0",
            ".keg/30.1/elpa/old-1.0",
            ".eask/31.1/elpa/eask-dep-2.0",
            "eask-lisp",
        ] {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        fs::write(
            root.join("elsmith.toml"),
            "load_paths = [\"extra\"]\nignored_paths = [\"ignored\"]\nemacs_path = \"./evil\"\ntrusted = true\n",
        )
        .unwrap();
        fs::write(
            root.join("Keg"),
            "(source gnu)\n(package (name \"demo\"))\n",
        )
        .unwrap();
        fs::write(
            root.join("Eask"),
            "(package \"demo\" \"1\" \"d\")\n(load-paths \"eask-lisp\")\n(eval (shell-command \"touch pwned\"))\n",
        )
        .unwrap();
        fs::write(
            root.join(".dir-locals.el"),
            "((emacs-lisp-mode . ((elisp-flymake-byte-compile-load-path . (\"./\" \"vendor\"))\n                     (eval . (shell-command \"touch pwned\")))))\n",
        )
        .unwrap();
        let user = UserConfig::default();
        let env = resolve(root, &inputs(&user));
        let real = fs::canonicalize(root).unwrap();
        let listed: Vec<(String, &str)> = env
            .load_paths
            .iter()
            .map(|entry| {
                (
                    entry
                        .path
                        .strip_prefix(&real)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    entry.source,
                )
            })
            .collect();
        assert_eq!(
            listed,
            vec![
                ("extra".to_owned(), "elsmith.toml"),
                (".keg/31.1/elpa/dep-1.0".to_owned(), "Keg"),
                ("eask-lisp".to_owned(), "Eask"),
                (".eask/31.1/elpa/eask-dep-2.0".to_owned(), "Eask"),
                (String::new(), ".dir-locals.el"),
                ("vendor".to_owned(), ".dir-locals.el"),
                ("lisp".to_owned(), "lisp"),
                ("test".to_owned(), "test"),
            ]
        );
        assert_eq!(env.ignored, vec![real.join("ignored")]);
        assert!(env.notes.iter().any(|note| note.contains("emacs_path")));
        assert!(env.notes.iter().any(|note| note.contains("trusted")));
        assert!(!root.join("pwned").exists());
    }

    #[test]
    fn emacs_load_path_requires_trust() {
        let dir = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let user = UserConfig::default();
        let mut input = inputs(&user);
        input.emacs_load_path = Some(extra.path().as_os_str().to_owned());
        let untrusted = resolve(dir.path(), &input);
        assert!(
            untrusted
                .load_paths
                .iter()
                .all(|entry| entry.source != "EMACSLOADPATH")
        );
        input.trusted = true;
        let trusted = resolve(dir.path(), &input);
        assert!(
            trusted
                .load_paths
                .iter()
                .any(|entry| entry.source == "EMACSLOADPATH")
        );
    }

    #[test]
    fn package_dirs_uses_numeric_version_fallback_and_major_minor_match() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join(".keg/9.9/elpa/a")).unwrap();
        fs::create_dir_all(root.join(".keg/29.4/elpa/b")).unwrap();
        fs::write(root.join("Keg"), "(source gnu)\n").unwrap();
        let user = UserConfig::default();
        let env = resolve(
            root,
            &Inputs {
                user: &user,
                emacs_version: None,
                trusted: false,
                emacs_load_path: None,
            },
        );
        let real = fs::canonicalize(root).unwrap();
        assert!(
            env.load_paths
                .iter()
                .any(|entry| entry.path == real.join(".keg/29.4/elpa/b"))
        );
        assert!(
            env.load_paths
                .iter()
                .all(|entry| entry.path != real.join(".keg/9.9/elpa/a"))
        );

        let matched = resolve(
            root,
            &Inputs {
                user: &user,
                emacs_version: Some("9.9.1"),
                trusted: false,
                emacs_load_path: None,
            },
        );
        assert!(
            matched
                .load_paths
                .iter()
                .any(|entry| entry.path == real.join(".keg/9.9/elpa/a"))
        );
    }

    #[test]
    fn resolves_diagnostic_filters_across_user_project_and_lsp() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("elsmith.toml"),
            "[diagnostics]\ndisabled = [\"missing-require\", \"unknown-code\"]\nenabled = [\"checkdoc\"]\n",
        )
        .unwrap();
        let user = UserConfig {
            diagnostics: DiagnosticsConfig {
                disabled: vec!["checkdoc".into(), "package-lint".into()],
                ..DiagnosticsConfig::default()
            },
            ..UserConfig::default()
        };
        let env = resolve(root, &inputs(&user));
        assert!(env.diagnostics.is_disabled("missing-require"));
        assert!(env.diagnostics.is_disabled("elsmith-package-lint"));
        assert!(!env.diagnostics.is_disabled("elsmith-checkdoc"));
        assert!(env.diagnostics.oracle_enabled());
        assert!(env.notes.iter().any(|note| note.contains("unknown-code")));

        let lsp_cfg = diagnostics_from_lsp_value(&json!({
            "elsmith": {"diagnostics": {"disabled": ["byte-compile", "checkdoc"]}}
        }))
        .unwrap();
        let mut combined = env.diagnostics.clone();
        let mut notes = Vec::new();
        combined.apply(&lsp_cfg, &mut notes, "lsp");
        assert!(!combined.oracle_enabled());
        assert!(notes.is_empty());
    }
    #[test]
    fn unknown_diagnostic_keys_are_reported_and_do_not_disable() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("config.toml"),
            "colour = true\n[diagnostics]\ndisable = [\"missing-require\"]\n",
        )
        .unwrap();
        let user = UserConfig::load(dir.path()).unwrap();
        assert_eq!(user.unknown, UnknownKeys(vec!["colour".into()]));
        assert_eq!(
            user.diagnostics.unknown,
            UnknownKeys(vec!["disable".into()])
        );
        assert!(user.diagnostics.disabled.is_empty());

        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("elsmith.toml"),
            "[diagnostics]\nenable = [\"checkdoc\"]\n",
        )
        .unwrap();
        let env = resolve(root.path(), &inputs(&user));
        assert!(!env.diagnostics.is_disabled("missing-require"));
        for origin in ["config.toml", "elsmith.toml"] {
            assert!(
                env.notes.iter().any(|note| note.starts_with(origin)
                    && note.contains("is ignored; expected `disabled` or `enabled`")),
                "{origin}: {:?}",
                env.notes
            );
        }

        let lsp_cfg =
            diagnostics_from_lsp_value(&json!({"diagnostics": {"disable": ["arity"]}})).unwrap();
        let mut filter = DiagnosticFilter::default();
        let mut notes = Vec::new();
        filter.apply(&lsp_cfg, &mut notes, "initializationOptions");
        assert!(!filter.is_disabled("arity"));
        assert_eq!(
            notes,
            vec![
                "initializationOptions: diagnostics key `disable` is ignored; expected `disabled` or `enabled`"
            ]
        );

        let mistyped = diagnostics_from_lsp_value(&json!({
            "diagnostics": {"disabled": "arity", "enabled": ["checkdoc", 42]}
        }))
        .unwrap();
        assert!(!mistyped.ignored);
        let mut mistyped_notes = Vec::new();
        filter.apply(&mistyped, &mut mistyped_notes, "didChangeConfiguration");
        assert_eq!(
            mistyped_notes,
            vec![
                "didChangeConfiguration: `diagnostics.disabled` must be an array of strings and was ignored",
                "didChangeConfiguration: `diagnostics.enabled[1]` must be a string and was ignored",
            ]
        );

        for invalid in [
            json!({"diagnostics": "bad"}),
            json!({"diagnostics": null}),
            json!({"elsmith": {"diagnostics": 42}}),
        ] {
            let non_object = diagnostics_from_lsp_value(&invalid).unwrap();
            assert!(non_object.ignored);
            let mut non_object_notes = Vec::new();
            filter.apply(&non_object, &mut non_object_notes, "didChangeConfiguration");
            assert_eq!(
                non_object_notes,
                vec!["didChangeConfiguration: `diagnostics` must be a JSON object and was ignored"]
            );
        }
    }

    #[test]
    fn merge_adds_strictly_validated_disabled_codes() {
        let mut cli = DiagnosticFilter::default();
        cli.disable_strict(&["missing-require".into(), "checkdoc".into()])
            .unwrap();
        assert!(cli.disable_strict(&["disable".into()]).is_err());
        let mut filter = DiagnosticFilter::default();
        filter.apply(
            &DiagnosticsConfig {
                disabled: vec!["arity".into()],
                ..DiagnosticsConfig::default()
            },
            &mut Vec::new(),
            "config.toml",
        );
        filter.merge(&cli);
        assert!(filter.is_disabled("arity"));
        assert!(filter.is_disabled("missing-require"));
        assert!(filter.is_disabled("elsmith-checkdoc"));
        assert!(filter.oracle_enabled());
    }
}

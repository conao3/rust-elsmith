//! Which files belong to an Emacs Lisp package, and what their library
//! headers say.
//!
//! The convention checks apply to package library files only. Tests, scripts,
//! generated files and the files of a user configuration are never library
//! files.

use std::path::Path;

use crate::analysis::{Form, Space, forms, symbol_name};
use crate::emacs_version::{code_marker, continuation, header_value};
use crate::intel::{View, string_value};
use crate::syntax::{Kind, Tree};
use crate::workspace::Workspace;

const USER_INIT_FILES: [&str; 5] = [".emacs", ".emacs.el", "_emacs", "init.el", "early-init.el"];

/// Directories of a repository whose files are not installed with a package.
const DEVELOPMENT_DIRECTORIES: [&str; 13] = [
    "test", "tests", "bench", "bin", "script", "scripts", "tools", "maint", "example", "examples",
    "sample", "samples", "elpa",
];

pub(crate) const VERSION_HEADERS: &[&str] = &["Package-Version", "Version"];

pub(crate) fn user_init_file(name: &str) -> bool {
    USER_INIT_FILES.contains(&name)
}

/// The last segment of a `file:` URI.
fn file_name(uri: &str) -> Option<String> {
    let path = url::Url::parse(uri).ok()?.to_file_path().ok()?;
    Some(path.file_name()?.to_str()?.to_owned())
}

/// Whether the view is a user init file without package headers.
pub(crate) fn user_init_view(view: View<'_>) -> bool {
    file_name(view.uri).is_some_and(|name| user_init_file(&name))
        && header(view.text, &["Package-Requires"]).is_none()
}

/// The byte range of the value of the first header with one of `names`, as
/// `lm-header` finds it before the `;;; Code:` marker. The value can be empty.
pub(crate) fn header(text: &str, names: &[&str]) -> Option<(usize, usize)> {
    let mut start = 0;
    for full in text.split_inclusive('\n') {
        let line = full.trim_end_matches(['\n', '\r']);
        let blank = line.trim().is_empty();
        if code_marker(line) || !(blank || line.starts_with([';', '#'])) {
            return None;
        }
        for name in names {
            if let Some(value) = header_value(line, name) {
                let value = value.unwrap_or_default().trim_end();
                let from = if value.is_empty() {
                    start + line.len()
                } else {
                    value.as_ptr() as usize - text.as_ptr() as usize
                };
                return Some((from, from + value.len()));
            }
        }
        start += full.len();
    }
    None
}

/// The range of a header value with its continuation lines.
pub(crate) fn multiline_header(text: &str, names: &[&str]) -> Option<(usize, usize)> {
    let (start, mut end) = header(text, names)?;
    let mut cursor = end + text[end..].find('\n').map_or(text.len() - end, |lf| lf + 1);
    for full in text[cursor..].split_inclusive('\n') {
        let line = full.trim_end_matches(['\n', '\r']);
        if continuation(line).is_none() {
            break;
        }
        end = cursor + line.len();
        cursor += full.len();
    }
    Some((start, end))
}

/// The parts of a first line `;;; FILE --- SUMMARY -*- ... -*-`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SummaryLine<'t> {
    pub file: &'t str,
    pub summary: &'t str,
}

pub(crate) fn summary_line(text: &str) -> Option<SummaryLine<'_>> {
    let line = first_line(text);
    let (file, rest) = line.strip_prefix(";;; ")?.split_once(" ---")?;
    let file = file.trim();
    if file.is_empty() || file.contains(char::is_whitespace) || !file.ends_with(".el") {
        return None;
    }
    let summary = rest.split("-*-").next().unwrap_or_default().trim();
    Some(SummaryLine { file, summary })
}

/// The first line, or the second one after a `#!` line.
pub(crate) fn first_line(text: &str) -> &str {
    let mut lines = text.lines();
    match lines.next() {
        Some(line) if line.starts_with("#!") => lines.next().unwrap_or_default(),
        line => line.unwrap_or_default(),
    }
}

/// `version-to-list`. The result is `None` for an invalid version.
pub(crate) fn version_to_list(text: &str) -> Option<Vec<i64>> {
    let padded = if text.starts_with('.') {
        format!("0{text}")
    } else {
        text.to_owned()
    };
    let mut rest = padded.as_str();
    if !rest.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let mut out = Vec::new();
    while rest.starts_with(|c: char| c.is_ascii_digit()) {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        out.push(rest[..end].parse().unwrap_or(i64::MAX));
        rest = &rest[end..];
        let end = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let (separator, tail) = rest.split_at(end);
        rest = tail;
        if matches!(separator, "" | ".") {
            continue;
        }
        let lower = separator.to_ascii_lowercase();
        let word = lower
            .strip_prefix(['-', '.', '_', '+', ' '])
            .unwrap_or(&lower);
        out.push(match word {
            "" | "snapshot" | "cvs" | "git" | "bzr" | "svn" | "hg" | "darcs" | "unknown"
                if separator != " " =>
            {
                -4
            }
            "alpha" => -3,
            "beta" => -2,
            "pre" | "rc" => -1,
            _ => match word.as_bytes() {
                [letter @ b'a'..=b'z'] if rest.is_empty() => i64::from(letter - b'a') + 1,
                _ => return None,
            },
        });
    }
    Some(out)
}

/// `version-list-<`, where missing elements count as zero.
pub(crate) fn version_less(a: &[i64], b: &[i64]) -> bool {
    for index in 0..a.len().max(b.len()) {
        let left = a.get(index).copied().unwrap_or(0);
        let right = b.get(index).copied().unwrap_or(0);
        if left != right {
            return left < right;
        }
    }
    false
}

/// The packages that a `Keg`, `Eask` or `Cask` file declares. A file without
/// such a form can also list the dependencies of a user configuration.
pub(crate) fn manifest_packages(text: &str) -> Vec<String> {
    let tree = Tree::parse_str(text);
    let name = |form: &Form| match form {
        Form::Atom {
            kind: Kind::Symbol,
            start,
            end,
        } => symbol_name(&text[*start..*end], &[]).map(|(name, _)| name),
        Form::Atom {
            kind: Kind::String,
            start,
            end,
        } => Some(string_value(&text[*start..*end])),
        _ => None,
    };
    let file_stem = |form: &Form| {
        let file = name(form)?;
        let stem = Path::new(&file).file_stem()?.to_str()?;
        Some(stem.strip_suffix("-pkg").unwrap_or(stem).to_owned())
    };
    let mut out = Vec::new();
    for form in forms(&tree) {
        let Some([head, args @ ..]) = form.items() else {
            continue;
        };
        match name(head).as_deref() {
            // `Keg` lists `(NAME ...)` forms.
            Some("package") if args.first().is_some_and(|arg| arg.items().is_some()) => {
                out.extend(args.iter().filter_map(|arg| name(arg.items()?.first()?)));
            }
            Some("package") => out.extend(args.first().and_then(name)),
            Some("package-file" | "package-descriptor") => {
                out.extend(args.first().and_then(file_stem));
            }
            _ => {}
        }
    }
    out
}

/// The package that a file declares as its main file or descriptor.
pub(crate) fn declared_package(path: &Path, text: &str) -> Option<String> {
    let stem = path.file_name()?.to_str()?.strip_suffix(".el")?;
    if let Some(package) = stem.strip_suffix("-pkg") {
        return text.contains("(define-package").then(|| package.to_owned());
    }
    header(text, &["Package-Requires"])
        .is_some()
        .then(|| stem.to_owned())
}

/// What a workspace says about the package of one file.
#[derive(Debug, Default)]
pub(crate) struct Surroundings {
    /// The packages of the workspace manifests.
    pub manifest: Vec<String>,
    /// The packages declared by other files of the same directory and of its
    /// parents, nearest first.
    pub nearby: Vec<String>,
    /// The other library files of the same directory.
    pub siblings: Vec<String>,
    /// Whether the workspace holds a user init file.
    pub user_config: bool,
    /// The path below the workspace root.
    pub relative: Option<std::path::PathBuf>,
}

/// A library file of a package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Library {
    /// The file name without `.el`. A buffer without a file uses the name in
    /// its first line.
    pub stem: Option<String>,
    /// Whether the name comes from the file and not from the first line.
    pub named: bool,
    /// Whether the file holds the metadata of its package.
    pub main: bool,
    /// Whether `Package-Requires` belongs in another file.
    pub secondary: bool,
    /// The prefixes that global names can start with. The first one names the
    /// package. It is empty when the package is unknown.
    pub prefixes: Vec<String>,
}

fn prefix(name: &str) -> &str {
    ["-mode", "-theme"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .filter(|prefix| !prefix.is_empty())
        .unwrap_or(name)
}

fn starts_with_word(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|rest| !rest.starts_with(char::is_alphabetic))
}

/// Whether the path or file name marks tests, scripts, generated or installed
/// files, or a user configuration.
fn excluded(path: &Path, relative: &Path, name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".el") else {
        return true;
    };
    let directories = relative.parent().into_iter().flat_map(Path::components);
    user_init_file(name)
        || name.starts_with('.')
        || ["-test", "-tests", "-autoloads", "-pkg"]
            .iter()
            .any(|suffix| stem.ends_with(suffix))
        || stem == "test-helper"
        || directories
            .filter_map(|part| part.as_os_str().to_str())
            .any(|part| part.starts_with('.') || DEVELOPMENT_DIRECTORIES.contains(&part))
        || path
            .components()
            .filter_map(|part| part.as_os_str().to_str())
            .any(|part| part.starts_with(".emacs.d"))
}

impl Library {
    /// The package library that `view` is, if it is one. The file itself
    /// declares a package or has a library header, or its workspace declares
    /// the package. Only files on disk count for the workspace, so that an
    /// unsaved edit never changes the diagnostics of another buffer.
    pub fn detect(workspace: Option<&Workspace>, view: View<'_>) -> Option<Self> {
        let path = url::Url::parse(view.uri)
            .ok()
            .and_then(|url| url.to_file_path().ok());
        let line = summary_line(view.text);
        let name = match &path {
            Some(path) => Some(path.file_name()?.to_str()?),
            None => line.map(|line| line.file),
        };
        let around = path
            .as_deref()
            .and_then(|path| workspace?.surroundings(path));
        let indexed = around.is_some();
        let around = around.unwrap_or_default();
        if let (Some(path), Some(name)) = (&path, name) {
            let parent = || {
                let mut parts: Vec<_> = path.iter().rev().take(2).collect();
                parts.reverse();
                parts.into_iter().collect()
            };
            let relative = around.relative.clone().unwrap_or_else(parent);
            if excluded(path, &relative, name) {
                return None;
            }
        }
        let stem = name.and_then(|name| name.strip_suffix(".el"));
        let requires = header(view.text, &["Package-Requires"]);
        let versioned = header(view.text, VERSION_HEADERS).is_some();
        let is_stem = |name: &String| Some(name.as_str()) == stem;
        let elsewhere = around
            .manifest
            .iter()
            .any(|package| around.siblings.contains(package));
        let evidence = !around.manifest.is_empty() || !around.user_config;
        let main = around.manifest.iter().any(is_stem)
            || (evidence && around.nearby.iter().any(is_stem))
            || requires.is_some_and(|(start, end)| {
                // A companion package in the same directory depends on the
                // package of the manifest.
                !elsewhere
                    || view.text[start..end]
                        .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '"'))
                        .any(|word| around.manifest.iter().any(|package| package == word))
            });
        // Emacs keeps packages such as `jsonrpc.el` next to its own files.
        let core =
            around.manifest.is_empty() && view.text.contains("This file is part of GNU Emacs.");
        let mut package = None;
        if !main && evidence {
            package = around
                .manifest
                .iter()
                .chain(&around.nearby)
                .filter(|package| stem.is_some_and(|stem| starts_with_word(stem, prefix(package))))
                .max_by_key(|package| package.len())
                .or(around.manifest.first())
                .or(around.nearby.first().filter(|_| !core));
        }
        if !main && package.is_none() {
            let configures = || {
                view.analysis
                    .heads
                    .iter()
                    .any(|&(start, end)| matches!(&view.text[start..end], "leaf" | "use-package"))
            };
            let library = line.is_some() && !around.user_config && !configures() && !core;
            if !versioned && !library {
                return None;
            }
        }
        let secondary = package.is_some();
        let mut prefixes: Vec<String> = Vec::new();
        let provided = view
            .analysis
            .definitions
            .iter()
            .filter(|definition| definition.space == Space::Feature && !definition.declaration)
            .map(|definition| definition.name.as_str());
        // The main file of `foo-part.el` can be a sibling `foo.el` that has no
        // package headers.
        let siblings = around
            .siblings
            .iter()
            .filter(|name| stem.is_some_and(|stem| starts_with_word(stem, prefix(name))))
            .map(String::as_str);
        // Without an index, only `Package-Requires` shows that the file does
        // not share the prefix of another file.
        let names = (indexed || requires.is_some()).then(|| {
            package
                .map(String::as_str)
                .into_iter()
                .chain(siblings)
                .chain(stem)
                .chain(provided)
        });
        for name in names.into_iter().flatten() {
            let prefix = prefix(name);
            if !prefixes.iter().any(|known| known == prefix) {
                prefixes.push(prefix.to_owned());
            }
        }
        Some(Self {
            stem: stem.map(str::to_owned),
            named: path.is_some(),
            main: main || (versioned && !secondary),
            secondary: secondary && elsewhere,
            prefixes,
        })
    }

    /// Whether the package can define the global `name`, as
    /// `package-lint--valid-definition-name-p` decides. `list-PREFIX` follows
    /// the coding conventions in the manual. An unknown package owns every
    /// name.
    pub fn owns(&self, name: &str) -> bool {
        self.prefixes.is_empty()
            || sane_prefix(name)
            || self.prefixes.iter().any(|prefix| {
                starts_with_word(name, prefix)
                    || ["define-", "defun-", "defvar-", "defface-", "with-", "list-"]
                        .iter()
                        .any(|verb| {
                            name.strip_prefix(verb)
                                .is_some_and(|rest| rest.starts_with(prefix.as_str()))
                        })
                    || name
                        .strip_prefix("global-")
                        .and_then(|rest| rest.strip_prefix(prefix.as_str()))
                        .is_some_and(|rest| rest.starts_with('-') && rest.ends_with("-mode"))
                    || ["ob-", "oc-", "ol-", "ox-"].iter().any(|short| {
                        prefix.starts_with(short)
                            && name
                                .strip_prefix("org-")
                                .is_some_and(|rest| rest.starts_with(&prefix[short.len()..]))
                    })
            })
    }
}

/// `package-lint--sane-prefixes`.
pub(crate) fn sane_prefix(name: &str) -> bool {
    [
        "org-dblock-write:",
        "org-babel-execute:",
        "org-babel-expand-body:",
        "org-babel-header-args:",
        "org-babel-prep-session:",
        "org-babel-variable-assignments:",
        "org-babel-default-header-args:",
        "pcomplete/",
        "eshell/",
        "use-package-normalize/",
        "use-package-handler/",
        "use-package-autoloads/",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_like_version_to_list() {
        for (text, expected) in [
            ("1.0", Some(vec![1, 0])),
            (".5", Some(vec![0, 5])),
            ("1.0.7pre2", Some(vec![1, 0, 7, -1, 2])),
            ("1.0-git", Some(vec![1, 0, -4])),
            ("1.0alpha", Some(vec![1, 0, -3])),
            ("1.0_beta2", Some(vec![1, 0, -2, 2])),
            ("22.3a", Some(vec![22, 3, 1])),
            ("22.8X3", None),
            ("1-2", Some(vec![1, -4, 2])),
            ("1.", Some(vec![1])),
            ("1.0 beta", Some(vec![1, 0, -2])),
            ("1.0rc1", Some(vec![1, 0, -1, 1])),
            ("1_", Some(vec![1, -4])),
            ("1.0.a", Some(vec![1, 0, 1])),
            ("1 ", None),
            ("1..2", None),
            ("v1.0", None),
            ("$Id: x$", None),
            ("1 2", None),
            ("", None),
        ] {
            assert_eq!(version_to_list(text), expected, "{text}");
        }
    }

    #[test]
    fn manifests_name_their_packages() {
        assert_eq!(
            manifest_packages("(source gnu)\n(package\n (a (recipe . (a)))\n (b))\n"),
            ["a", "b"]
        );
        assert_eq!(
            manifest_packages("(package \"a\" \"1.0\" \"A\")\n(package-file \"lisp/b.el\")"),
            ["a", "b"]
        );
        assert_eq!(
            manifest_packages("(package-descriptor \"a-pkg.el\")"),
            ["a"]
        );
        assert!(manifest_packages("(source melpa)\n(depends-on \"a\")").is_empty());
    }

    #[test]
    fn headers_end_at_the_code() {
        let text = ";;; a.el --- A\n;; URL: https://a.b/  \n;; Keywords: x,\n;;   lisp\n;; Version:\n;;; Code:\n;; Homepage: b\n";
        let value = |names: &[&str]| header(text, names).map(|(start, end)| &text[start..end]);
        assert_eq!(value(&["Homepage", "URL"]), Some("https://a.b/"));
        assert_eq!(value(&["Homepage"]), None);
        assert_eq!(value(&["Version"]), Some(""));
        let (start, end) = multiline_header(text, &["Keywords"]).unwrap();
        assert_eq!(&text[start..end], "x,\n;;   lisp");
        assert_eq!(header("(a)\n;; Version: 1\n", &["Version"]), None);
    }

    #[test]
    fn library_prefixes_follow_package_lint() {
        let library = |prefix: &str| Library {
            stem: None,
            named: false,
            main: false,
            secondary: false,
            prefixes: vec![prefix.to_owned()],
        };
        let foo = library("foo");
        for name in [
            "foo",
            "foo-bar",
            "foo--bar",
            "foo/bar",
            "define-foo-thing",
            "with-foo-buffer",
            "global-foo-mode",
            "global-foo-bar-mode",
            "list-foos",
            "org-babel-execute:foo",
        ] {
            assert!(foo.owns(name), "{name}");
        }
        for name in ["foobar", "bar-foo", "global-foo-bar", "org-foo", "fo"] {
            assert!(!foo.owns(name), "{name}");
        }
        assert!(library("ox-foo").owns("org-foo-export"));
        assert!(!library("ox-foo").owns("org-bar"));
    }
}

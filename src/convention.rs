//! The convention diagnostics.
//!
//! They check package library files against "Tips and Conventions" in the GNU
//! Emacs Lisp Reference Manual and against the rules of package-lint.
//! `key-binding-convention` lives in `key_binding.rs`.

use std::collections::HashSet;

use crate::analysis::{Form, OccurrenceIndex, Space, symbol_name};
use crate::elisp_header::{Cookie, lexical_cookie};
use crate::emacs_version::code_marker;
use crate::intel::{View, string_value};
use crate::package::{
    Library, VERSION_HEADERS, first_line, header, multiline_header, sane_prefix, summary_line,
    version_less, version_to_list,
};
use crate::project::DiagnosticFilter;
use crate::syntax::{Kind, Node, Tree};
use crate::workspace::Workspace;

pub(crate) const KEY_BINDING: &str = "key-binding-convention";
const NAMING: &str = "naming-convention";
const HEADER: &str = "package-header-convention";
const LOADING: &str = "loading-convention";
const MODE_AND_CUSTOM: &str = "mode-and-custom-convention";
const PROGRAMMING: &str = "programming-convention";

/// The rules that package-lint also checks. `Report::diagnostics` drops a
/// package-lint finding when a static finding has the same rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Lint {
    Key,
    Prefix,
    Separator,
    PrivateAutoload,
    PackageName,
    Unparsable,
    Summary,
    Version,
    Url,
    Keywords,
    Dependency,
    Commentary,
    MisplacedRequires,
    Provide,
    EvalAfterLoad,
    ClLibrary,
    EmacsDirectory,
    GlobalMode,
    Group,
    LonelyParen,
}

impl Lint {
    /// The rule of a package-lint message.
    fn of(message: &str) -> Option<Self> {
        let starts = |text: &str| message.starts_with(text);
        let has = |text: &str| message.contains(text);
        Some(if starts("This key sequence is reserved") {
            Self::Key
        } else if has("doesn't start with package's prefix")
            || starts("Aliases should start with the package's prefix")
            || starts("Define compatibility functions with a prefix")
        {
            Self::Prefix
        } else if has("contains a non-standard separator") {
            Self::Separator
        } else if starts("Private functions generally should not be autoloaded") {
            Self::PrivateAutoload
        } else if starts("The word \"emacs\" is redundant") {
            Self::PackageName
        } else if starts("package.el cannot parse this buffer") {
            Self::Unparsable
        } else if starts("The package summary ")
            || starts("Package should have a non-empty summary")
            || starts("Including \"Emacs\" in the package summary")
        {
            Self::Summary
        } else if has("is not a valid version. MELPA")
            || starts("\"Version:\" or \"Package-Version:\" header is missing")
        {
            Self::Version
        } else if starts("Package URLs should be") || starts("Package should have a Homepage") {
            Self::Url
        } else if starts("You should include standard keywords") {
            Self::Keywords
        } else if has("is not a valid version string: see")
            || starts("Expected (package-name")
            || starts("More than one expression provided")
            || starts("Couldn't parse \"Package-Requires\"")
            || starts("You can only depend on Emacs version 24")
            || starts("Use a non-snapshot version number")
            || starts("Use a properly versioned dependency")
            || starts("An explicit dependency on cl-lib <= 1.0")
        {
            Self::Dependency
        } else if has(";;; Commentary section") {
            Self::Commentary
        } else if starts("Package-Requires outside the main file") {
            Self::MisplacedRequires
        } else if starts("There is no (provide") || starts("There is no `provide' form") {
            Self::Provide
        } else if has("is for use in configurations, and should rarely be used in packages") {
            Self::EvalAfterLoad
        } else if has("`cl-lib' ELPA compatibility package") || has("`cl-libify' package") {
            Self::ClLibrary
        } else if starts("Use variable `user-emacs-directory'") {
            Self::EmacsDirectory
        } else if starts("Global minor modes should be autoloaded") {
            Self::GlobalMode
        } else if starts("Customization groups should") {
            Self::Group
        } else if starts("Closing parens should not be wrapped") {
            Self::LonelyParen
        } else {
            return None;
        })
    }

    /// Whether the rule looks at the whole file, so that both checks can
    /// report it at different lines.
    fn whole_file(self) -> bool {
        matches!(
            self,
            Self::PackageName
                | Self::Unparsable
                | Self::Summary
                | Self::Version
                | Self::Url
                | Self::Keywords
                | Self::Dependency
                | Self::Commentary
                | Self::MisplacedRequires
                | Self::Provide
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Finding {
    pub start: usize,
    pub end: usize,
    pub code: &'static str,
    pub message: String,
    /// The matching package-lint rule and an offset on the line where
    /// package-lint reports it.
    pub lint: Option<(Lint, usize)>,
}

/// Whether one of `findings` already reports a package-lint finding, whose
/// position is `offset`.
pub(crate) fn replaces(findings: &[Finding], text: &str, message: &str, offset: usize) -> bool {
    let Some(rule) = Lint::of(message) else {
        return false;
    };
    let line = |at: usize| text[..at].rfind('\n').map_or(0, |lf| lf + 1);
    findings.iter().any(|finding| {
        finding.lint.is_some_and(|(lint, at)| {
            lint == rule && (rule.whole_file() || line(at) == line(offset))
        })
    })
}

/// A call whose head names a global function or macro.
pub(crate) struct Call<'f> {
    pub name: String,
    pub head: &'f Form,
    pub args: &'f [Form],
    pub range: (usize, usize),
}

/// Reads forms of a view.
#[derive(Clone, Copy)]
pub(crate) struct Source<'a> {
    pub view: View<'a>,
    pub index: &'a OccurrenceIndex<'a>,
}

impl<'a> Source<'a> {
    pub fn symbol(&self, form: &Form) -> Option<String> {
        match form {
            Form::Atom {
                kind: Kind::Symbol,
                start,
                end,
            } => symbol_name(
                &self.view.text[*start..*end],
                &self.view.analysis.shorthands,
            )
            .map(|(name, _)| name),
            _ => None,
        }
    }

    pub fn string(&self, form: &Form) -> Option<&'a str> {
        match form {
            Form::Atom {
                kind: Kind::String,
                start,
                end,
            } => Some(&self.view.text[*start..*end]),
            _ => None,
        }
    }

    /// The symbol of `'X`, `#'X`, `(quote X)` or `(function X)`.
    fn quoted<'f>(&self, form: &'f Form) -> Option<(String, &'f Form)> {
        let inner = form.quoted().or_else(|| match form.items()? {
            [head, inner] if matches!(self.symbol(head)?.as_str(), "quote" | "function") => {
                Some(inner)
            }
            _ => None,
        })?;
        Some((self.symbol(inner)?, inner))
    }

    /// Whether the form is `nil`, `()` or a quoted form of them.
    pub fn is_nil(&self, form: &Form) -> bool {
        match form {
            Form::List { items, .. } => match &items[..] {
                [] => true,
                [head, inner] => {
                    self.symbol(head).as_deref() == Some("quote") && self.is_nil(inner)
                }
                _ => false,
            },
            Form::Prefixed {
                prefix: Kind::Quote,
                inner: Some(inner),
                ..
            } => self.is_nil(inner),
            _ => self.symbol(form).as_deref() == Some("nil"),
        }
    }

    /// Whether the call head at `range` is evaluated and names a global
    /// function or macro.
    pub fn global_head(&self, range: (usize, usize)) -> bool {
        let analysis = self.view.analysis;
        analysis.heads.contains(&range)
            && !analysis.uncertain_heads.contains(&range.0)
            && self
                .index
                .at(range.0)
                .filter(|site| site.start == range.0)
                .is_none_or(|site| {
                    site.space == Space::Function && site.binder.is_none() && site.certain
                })
    }

    /// The evaluated calls of the functions and macros in `names`.
    pub fn calls<'f>(&self, forms: &'f [Form], names: &[&str]) -> Vec<Call<'f>> {
        let analysis = self.view.analysis;
        let starts: HashSet<_> = analysis
            .heads
            .iter()
            .filter(|&&(start, end)| {
                let surface = &self.view.text[start..end];
                names.contains(&surface)
                    || ((!analysis.shorthands.is_empty() || surface.contains(['\\', '#']))
                        && symbol_name(surface, &analysis.shorthands)
                            .is_some_and(|(name, _)| names.contains(&name.as_str())))
            })
            .filter(|&&range| self.global_head(range))
            .map(|&(start, _)| start)
            .collect();
        let mut out = Vec::new();
        if !starts.is_empty() {
            self.collect(forms, &starts, &mut out);
        }
        out
    }

    fn collect<'f>(&self, forms: &'f [Form], starts: &HashSet<usize>, out: &mut Vec<Call<'f>>) {
        for form in forms {
            match form {
                Form::List { items, .. } => {
                    if let [head, args @ ..] = &items[..]
                        && starts.contains(&head.range().0)
                        && let Some(name) = self.symbol(head)
                    {
                        out.push(Call {
                            name,
                            head,
                            args,
                            range: form.range(),
                        });
                    }
                    self.collect(items, starts, out);
                }
                Form::Vector { items, .. } => self.collect(items, starts, out),
                Form::Prefixed {
                    inner: Some(inner), ..
                } => self.collect(std::slice::from_ref(inner), starts, out),
                _ => {}
            }
        }
    }

    /// The calls that run when the file is loaded, including those in
    /// conditionals and `progn`.
    fn top_level<'f>(&self, forms: &'f [Form], out: &mut Vec<Call<'f>>) {
        for form in forms {
            let Some([head, args @ ..]) = form.items() else {
                continue;
            };
            let Some(name) = self.symbol(head) else {
                continue;
            };
            let body = match name.as_str() {
                "progn" | "eval-and-compile" | "eval-when-compile" | "with-no-warnings" => 0,
                "when"
                | "unless"
                | "if"
                | "static-when"
                | "static-unless"
                | "static-if"
                | "with-suppressed-warnings" => 1,
                _ => {
                    out.push(Call {
                        name,
                        head,
                        args,
                        range: form.range(),
                    });
                    continue;
                }
            };
            self.top_level(args.get(body..).unwrap_or_default(), out);
        }
    }

    /// The value after `keyword` in the arguments from `from` on. The outer
    /// `None` means that the keyword is absent.
    fn keyword<'f>(
        &self,
        args: &'f [Form],
        from: usize,
        keyword: &str,
    ) -> Option<Option<&'f Form>> {
        let args = args.get(from..)?;
        let at = args
            .iter()
            .position(|arg| self.symbol(arg).as_deref() == Some(keyword))?;
        Some(args.get(at + 1))
    }

    /// The start of the line before `offset` when it holds an autoload cookie.
    fn autoload_cookie(&self, offset: usize) -> Option<usize> {
        let text = self.view.text;
        let line = text[..offset].rfind('\n')?;
        let start = text[..line].rfind('\n').map_or(0, |lf| lf + 1);
        text[start..line]
            .starts_with(";;;###autoload")
            .then_some(start)
    }
}

/// The convention findings of a view. `valid` tells whether the syntax tree
/// has no errors, and `footer` whether another diagnostic already reports a
/// `lexical-binding` cookie at the end of the file.
pub(crate) fn check(
    workspace: Option<&Workspace>,
    view: View<'_>,
    index: &OccurrenceIndex<'_>,
    forms: &[Form],
    valid: bool,
    footer: bool,
    filter: &DiagnosticFilter,
) -> Vec<Finding> {
    let enabled = |code: &str| !filter.is_disabled(code);
    let library = Library::detect(workspace, view);
    let source = Source { view, index };
    let mut out = Vec::new();
    if enabled(KEY_BINDING) {
        crate::key_binding::check(source, forms, library.is_some(), &mut out);
    }
    if let Some(library) = library.filter(|_| valid) {
        let mut top = Vec::new();
        source.top_level(forms, &mut top);
        let mut checker = Checker {
            source,
            library: &library,
            forms,
            top: &top,
            out: &mut out,
        };
        if enabled(NAMING) {
            checker.naming();
        }
        if enabled(LOADING) {
            checker.loading();
        }
        if enabled(MODE_AND_CUSTOM) {
            checker.mode_and_custom();
        }
        if enabled(PROGRAMMING) {
            checker.programming();
        }
        if enabled(HEADER) {
            checker.header(footer);
        }
    }
    out
}

const DEFINITIONS: [&str; 24] = [
    "defun",
    "defmacro",
    "defsubst",
    "define-inline",
    "cl-defun",
    "cl-defmacro",
    "cl-defsubst",
    "cl-defgeneric",
    "cl-iter-defun",
    "iter-defun",
    "defvar",
    "defvar-local",
    "defconst",
    "defcustom",
    "defface",
    "defgroup",
    "defvar-keymap",
    "define-minor-mode",
    "define-globalized-minor-mode",
    "define-global-minor-mode",
    "define-derived-mode",
    "cl-defstruct",
    "defalias",
    "defvaralias",
];

/// Commands that Lisp code should not call, with the functions to use.
const INTERACTIVE_ONLY: [(&str, &str); 8] = [
    ("next-line", "`forward-line`"),
    ("previous-line", "`forward-line` with a negative count"),
    ("beginning-of-buffer", "`(goto-char (point-min))`"),
    ("end-of-buffer", "`(goto-char (point-max))`"),
    ("replace-string", "`search-forward` and `replace-match`"),
    ("replace-regexp", "`re-search-forward` and `replace-match`"),
    ("insert-file", "`insert-file-contents`"),
    ("insert-buffer", "`insert-buffer-substring`"),
];

/// The keywords of `finder-known-keywords` in Emacs 31.1.
const KNOWN_KEYWORDS: [&str; 36] = [
    "abbrev",
    "bib",
    "c",
    "calendar",
    "comm",
    "convenience",
    "data",
    "docs",
    "emulations",
    "extensions",
    "faces",
    "files",
    "frames",
    "games",
    "hardware",
    "help",
    "hypermedia",
    "i18n",
    "internal",
    "languages",
    "lisp",
    "local",
    "maint",
    "mail",
    "matching",
    "mouse",
    "multimedia",
    "news",
    "outlines",
    "processes",
    "terminals",
    "tex",
    "text",
    "tools",
    "unix",
    "vc",
];

struct Checker<'a, 'o> {
    source: Source<'a>,
    library: &'a Library,
    forms: &'a [Form],
    top: &'a [Call<'a>],
    out: &'o mut Vec<Finding>,
}

impl Checker<'_, '_> {
    fn report(
        &mut self,
        code: &'static str,
        (start, end): (usize, usize),
        message: impl Into<String>,
        lint: Option<Lint>,
    ) {
        self.out.push(Finding {
            start,
            end,
            code,
            message: message.into(),
            lint: lint.map(|lint| (lint, start)),
        });
    }

    /// Whether the file defines the global function or variable itself.
    fn defines(&self, name: &str) -> bool {
        self.source
            .view
            .analysis
            .definitions
            .iter()
            .any(|definition| {
                !definition.declaration
                    && definition.name == name
                    && matches!(definition.space, Space::Function | Space::Value)
            })
    }

    fn naming(&mut self) {
        let source = self.source;
        for call in self.top {
            let name = call.name.as_str();
            let Some(first) = call.args.first() else {
                continue;
            };
            if !DEFINITIONS.contains(&name) || (name == "defvar" && call.args.len() == 1) {
                continue;
            }
            let defined = match name {
                "defalias" | "defvaralias" => source.quoted(first),
                "cl-defstruct" => {
                    let target = first.items().map_or(Some(first), |items| items.first());
                    target.and_then(|form| Some((source.symbol(form)?, form)))
                }
                _ => source.symbol(first).map(|name| (name, first)),
            };
            if let Some((defined, form)) = defined {
                self.name(call, &defined, form.range());
            }
            if name == "defcustom" {
                self.custom_name(call, first);
            }
        }
        let text = source.view.text;
        if self.library.main
            && let Some(stem) = &self.library.stem
            && stem.contains("emacs")
        {
            let line = line_range(text, first_line(text));
            let range = text[line.0..line.1]
                .find(stem.as_str())
                .map_or(line, |at| (line.0 + at, line.0 + at + stem.len()));
            let message = format!("Package name `{stem}` contains the redundant word `emacs`");
            self.report(NAMING, range, message, Some(Lint::PackageName));
        }
    }

    fn name(&mut self, call: &Call<'_>, name: &str, range: (usize, usize)) {
        if matches!(
            call.name.as_str(),
            "defvar" | "defvar-local" | "defconst" | "defcustom"
        ) && name.len() >= 3
            && name.starts_with('*')
            && name.ends_with('*')
        {
            self.report(
                NAMING,
                range,
                format!("Variable `{name}` starts and ends with `*`, a convention that Emacs Lisp does not use"),
                Some(Lint::Prefix),
            );
        } else if !self.library.owns(name)
            && let Some(prefix) = self.library.prefixes.first()
        {
            let message = format!("`{name}` does not start with the package prefix `{prefix}`");
            self.report(NAMING, range, message, Some(Lint::Prefix));
        }
        let body = name
            .strip_suffix("/=")
            .or(name.strip_suffix('/'))
            .unwrap_or(name);
        if !sane_prefix(name)
            && let Some(separator) = body.chars().find(|c| matches!(c, ':' | '/'))
        {
            self.report(
                NAMING,
                range,
                format!("`{name}` contains the separator `{separator}`; use hyphens"),
                Some(Lint::Separator),
            );
        }
        if name.contains("--")
            && let Some(cookie) = self.source.autoload_cookie(call.range.0)
        {
            self.report(
                NAMING,
                range,
                format!("Private definition `{name}` has an autoload cookie"),
                Some(Lint::PrivateAutoload),
            );
            if let Some(Finding {
                lint: Some(lint), ..
            }) = self.out.last_mut()
            {
                lint.1 = cookie;
            }
        }
    }

    fn custom_name(&mut self, call: &Call<'_>, first: &Form) {
        let source = self.source;
        let kind = source
            .keyword(call.args, 2, ":type")
            .flatten()
            .and_then(|value| source.quoted(value));
        let (Some((kind, _)), Some(name)) = (kind, source.symbol(first)) else {
            return;
        };
        let message = match kind.as_str() {
            "boolean" if name.ends_with("-p") => {
                format!("Boolean option `{name}` ends with `-p`, which is for predicate functions")
            }
            "hook" if !name.ends_with("-hook") && !name.ends_with("-functions") => {
                format!("Hook `{name}` does not end with `-hook` or `-functions`")
            }
            _ => return,
        };
        self.report(NAMING, first.range(), message, None);
    }

    fn loading(&mut self) {
        let source = self.source;
        const ADVICE: [&str; 3] = ["advice-add", "define-advice", "defadvice"];
        let names = [
            "eval-after-load",
            "with-eval-after-load",
            "require",
            ADVICE[0],
            ADVICE[1],
            ADVICE[2],
        ];
        for call in source.calls(self.forms, &names) {
            let name = call.name.as_str();
            let head = call.head.range();
            if name.ends_with("eval-after-load") {
                let message = format!("`{name}` is for user configurations, not for packages");
                self.report(LOADING, head, message, Some(Lint::EvalAfterLoad));
                continue;
            }
            let Some(first) = call.args.first() else {
                continue;
            };
            if name == "require" {
                if let Some((feature, form)) = source.quoted(first)
                    && matches!(feature.as_str(), "cl" | "cl-macs" | "cl-seq")
                {
                    let message = if feature == "cl" {
                        "The `cl` library is deprecated; require `cl-lib`".to_owned()
                    } else {
                        format!("`{feature}` is an internal part of `cl-lib`; require `cl-lib`")
                    };
                    self.report(LOADING, form.range(), message, Some(Lint::ClLibrary));
                }
                continue;
            }
            let target = match name {
                "advice-add" => source.quoted(first),
                _ => source.symbol(first).map(|name| (name, first)),
            };
            if let Some((target, form)) = target
                && !self.library.owns(&target)
                && !self.defines(&target)
            {
                let message =
                    format!("Advice changes `{target}`, which belongs to another library");
                self.report(LOADING, form.range(), message, None);
            }
        }
        for call in self.top {
            if matches!(call.name.as_str(), "global-set-key" | "keymap-global-set")
                && source.global_head(call.head.range())
            {
                let message = format!(
                    "`{}` changes global keys when the file is loaded",
                    call.name
                );
                self.report(LOADING, call.head.range(), message, None);
            }
        }
        let mut found = Vec::new();
        emacs_directories(&source.view.tree.root, 0, source.view.text, &mut found);
        for range in found {
            let message =
                "Literal `.emacs.d` path; use `user-emacs-directory` or `locate-user-emacs-file`";
            self.report(LOADING, range, message, Some(Lint::EmacsDirectory));
        }
    }

    fn mode_and_custom(&mut self) {
        let source = self.source;
        for call in self.top {
            let Some(first) = call.args.first() else {
                continue;
            };
            let Some(name) = source.symbol(first) else {
                continue;
            };
            let lint = |lint: Lint| Some((lint, call.range.0));
            let mut report = |message: String, lint: Option<(Lint, usize)>| {
                let (start, end) = first.range();
                self.out.push(Finding {
                    start,
                    end,
                    code: MODE_AND_CUSTOM,
                    message,
                    lint,
                });
            };
            match call.name.as_str() {
                "defgroup" => {
                    let group = source.keyword(call.args, 2, ":group");
                    if group.is_none() {
                        report(
                            format!("Customization group `{name}` has no parent `:group`"),
                            lint(Lint::Group),
                        );
                    }
                    let parent = group.flatten().and_then(|value| source.quoted(value));
                    if let Some(base) = name.strip_suffix("-mode")
                        && parent.is_none_or(|(parent, _)| parent != base)
                    {
                        report(
                            format!(
                                "Customization group `{name}` ends with `-mode`; name it `{base}`"
                            ),
                            lint(Lint::Group),
                        );
                    }
                }
                "defcustom" if source.keyword(call.args, 2, ":type").is_none() => {
                    report(format!("User option `{name}` has no `:type`"), None);
                }
                "define-minor-mode"
                | "define-globalized-minor-mode"
                | "define-global-minor-mode" => {
                    let global = call.name != "define-minor-mode"
                        || source
                            .keyword(call.args, 1, ":global")
                            .flatten()
                            .is_some_and(|value| !source.is_nil(value));
                    if global
                        && !name.contains("--")
                        && source.autoload_cookie(call.range.0).is_none()
                        && source.keyword(call.args, 1, ":require").is_none()
                    {
                        report(
                            format!(
                                "Global minor mode `{name}` has neither an autoload cookie nor `:require`"
                            ),
                            lint(Lint::GlobalMode),
                        );
                    }
                }
                _ => {}
            }
        }
        for call in source.calls(self.forms, &["make-variable-buffer-local"]) {
            if let Some((name, form)) = call.args.first().and_then(|arg| source.quoted(arg))
                && !self.library.owns(&name)
                && !self.defines(&name)
            {
                let message = format!(
                    "`make-variable-buffer-local` changes `{name}`, which belongs to another library; use `setq-local` or `make-local-variable`"
                );
                self.report(MODE_AND_CUSTOM, form.range(), message, None);
            }
        }
    }

    fn programming(&mut self) {
        let source = self.source;
        let mut names: Vec<_> = INTERACTIVE_ONLY.iter().map(|(name, _)| *name).collect();
        names.extend(["y-or-n-p", "yes-or-no-p", "error", "user-error"]);
        let silenced: Vec<_> = source
            .calls(
                self.forms,
                &["with-no-warnings", "with-suppressed-warnings"],
            )
            .into_iter()
            .map(|call| call.range)
            .collect();
        for call in source.calls(self.forms, &names) {
            let name = call.name.as_str();
            let head = call.head.range();
            if let Some((_, instead)) = INTERACTIVE_ONLY.iter().find(|(only, _)| *only == name) {
                if !self.defines(name)
                    && !silenced
                        .iter()
                        .any(|&(start, end)| start <= head.0 && head.1 <= end)
                {
                    let message = format!("`{name}` is for interactive use; use {instead}");
                    self.report(PROGRAMMING, head, message, None);
                }
                continue;
            }
            let Some((form, literal)) = call
                .args
                .first()
                .and_then(|form| Some((form, string_value(source.string(form)?))))
            else {
                continue;
            };
            if name.ends_with("-p") {
                if !literal.trim_end().ends_with(['?', '\u{ff1f}']) {
                    let message = format!("The prompt of `{name}` does not end with `?`");
                    self.report(PROGRAMMING, form.range(), message, None);
                }
            } else if literal.ends_with('.') && !literal.ends_with("..") {
                let message = format!("The message of `{name}` ends with a period");
                self.report(PROGRAMMING, form.range(), message, None);
            }
        }
        let mut lonely = Vec::new();
        lonely_parens(
            &source.view.tree.root,
            0,
            source.view.text,
            &mut None,
            &mut lonely,
        );
        for at in lonely {
            let message = "Closing parenthesis on its own line";
            self.report(PROGRAMMING, (at, at + 1), message, Some(Lint::LonelyParen));
        }
    }

    fn header(&mut self, footer: bool) {
        let view = self.source.view;
        let text = view.text;
        let top = line_range(text, first_line(text));
        let line = summary_line(text);
        let file = self.library.stem.as_ref().map(|stem| format!("{stem}.el"));
        match line {
            None => self.report(
                HEADER,
                top,
                format!(
                    "The first line is not `;;; {} --- SUMMARY`",
                    file.as_deref().unwrap_or("FILE.el")
                ),
                Some(Lint::Unparsable),
            ),
            Some(line) => {
                if self.library.named
                    && let Some(file) = &file
                    && line.file != file
                {
                    let message = format!(
                        "The first line names `{}`, but the file is `{file}`",
                        line.file
                    );
                    self.report(
                        HEADER,
                        slice_range(text, line.file),
                        message,
                        Some(Lint::Unparsable),
                    );
                }
                if self.library.main {
                    self.summary(line.summary, top);
                }
            }
        }
        if !footer && lexical_cookie(text).cookie != Cookie::Lexical {
            self.report(
                HEADER,
                top,
                "The first line does not set `lexical-binding: t`",
                None,
            );
        }
        if self.library.main {
            self.metadata(top);
        } else if self.library.secondary
            && let Some(range) = header(text, &["Package-Requires"])
        {
            let message = "`Package-Requires` has no effect outside the main file of the package";
            self.report(HEADER, range, message, Some(Lint::MisplacedRequires));
        }
        self.footer(file.as_deref());
    }

    fn summary(&mut self, summary: &str, top: (usize, usize)) {
        if summary.is_empty() {
            self.report(
                HEADER,
                top,
                "The package summary is empty",
                Some(Lint::Summary),
            );
            return;
        }
        let range = slice_range(self.source.view.text, summary);
        let mut messages = Vec::new();
        if !summary.starts_with(|c: char| c.is_ascii_uppercase() || c.is_ascii_digit()) {
            messages.push(
                "The package summary does not start with an uppercase letter or a digit".to_owned(),
            );
        }
        let length = summary.chars().count();
        if length > 60 {
            messages.push(format!(
                "The package summary has {length} characters, more than 60"
            ));
        }
        if summary.ends_with('.') {
            messages.push("The package summary ends with a period".to_owned());
        }
        if mentions_emacs(summary) {
            messages.push("The package summary contains the redundant word `Emacs`".to_owned());
        }
        for message in messages {
            self.report(HEADER, range, message, Some(Lint::Summary));
        }
    }

    fn metadata(&mut self, top: (usize, usize)) {
        let text = self.source.view.text;
        match header(text, VERSION_HEADERS) {
            None => self.report(
                HEADER,
                top,
                "The `Version` header is missing",
                Some(Lint::Version),
            ),
            Some(range) => {
                let value = &text[range.0..range.1];
                if version_to_list(value).is_none() {
                    let message = format!("`{value}` is not a valid version");
                    self.report(HEADER, range, message, Some(Lint::Version));
                }
            }
        }
        match header(text, &["URL", "Homepage"]) {
            None => self.report(HEADER, top, "The `URL` header is missing", Some(Lint::Url)),
            Some(range) => {
                let value = &text[range.0..range.1];
                let url = value
                    .strip_prefix('<')
                    .and_then(|url| url.strip_suffix('>'))
                    .unwrap_or(value);
                let host = url
                    .strip_prefix("https://")
                    .or_else(|| url.strip_prefix("http://"));
                if host.is_none_or(|host| host.is_empty() || host.contains(char::is_whitespace)) {
                    let message = "The `URL` header is not a single HTTP or HTTPS URL";
                    self.report(HEADER, range, message, Some(Lint::Url));
                }
            }
        }
        if let Some(range) = multiline_header(text, &["Keywords"]) {
            let known = text[range.0..range.1]
                .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
                .filter(|word| !word.is_empty())
                .any(|word| KNOWN_KEYWORDS.contains(&word.to_ascii_lowercase().as_str()));
            if !known {
                let message = "The `Keywords` header has no keyword of `finder-known-keywords`";
                self.report(HEADER, range, message, Some(Lint::Keywords));
            }
        }
        if let Some(range) = multiline_header(text, &["Package-Requires"]) {
            self.dependencies(range);
        }
        if let Some(message) = commentary(text) {
            self.report(HEADER, top, message, Some(Lint::Commentary));
        }
        if !text.lines().any(code_marker) {
            self.report(HEADER, top, "The `;;; Code:` section is missing", None);
        }
    }

    fn dependencies(&mut self, range: (usize, usize)) {
        // Blank comment markers keep every offset of the header.
        let mut blanked = String::with_capacity(range.1 - range.0);
        for (number, line) in self.source.view.text[range.0..range.1]
            .split_inclusive('\n')
            .enumerate()
        {
            let body = if number == 0 {
                line
            } else {
                line.trim_start_matches(';')
            };
            blanked.extend(std::iter::repeat_n(' ', line.len() - body.len()));
            blanked.push_str(body);
        }
        let tree = Tree::parse_str(&blanked);
        let forms = crate::analysis::forms(&tree);
        let mut problems = Vec::new();
        let text = |form: &Form| &blanked[form.range().0..form.range().1];
        match &forms[..] {
            [Form::List { items, .. }] if tree.errors() == 0 => {
                let mut versions: Vec<(&str, Vec<i64>, (usize, usize))> = Vec::new();
                for item in items {
                    let symbol = |form: &Form| {
                        matches!(
                            form,
                            Form::Atom {
                                kind: Kind::Symbol,
                                ..
                            }
                        )
                    };
                    let string = |form: &Form| {
                        matches!(
                            form,
                            Form::Atom {
                                kind: Kind::String,
                                ..
                            }
                        )
                    };
                    let (name, version) = match item {
                        Form::List { items, .. } => match &items[..] {
                            [name] if symbol(name) => (name, None),
                            [name, version] if symbol(name) && string(version) => {
                                (name, Some(version))
                            }
                            _ => {
                                problems.push((
                                    item.range(),
                                    format!(
                                        "Expected `(PACKAGE \"VERSION\")`, got `{}`",
                                        text(item)
                                    ),
                                ));
                                continue;
                            }
                        },
                        name if symbol(name) => (name, None),
                        _ => {
                            problems.push((
                                item.range(),
                                format!("Expected `(PACKAGE \"VERSION\")`, got `{}`", text(item)),
                            ));
                            continue;
                        }
                    };
                    let value =
                        version.map_or_else(|| "0".to_owned(), |form| string_value(text(form)));
                    match version_to_list(&value) {
                        Some(list) => versions.push((text(name), list, item.range())),
                        None => problems.push((
                            item.range(),
                            format!("`{value}` is not a valid version for `{}`", text(name)),
                        )),
                    }
                }
                let emacs = versions
                    .iter()
                    .find(|(name, ..)| *name == "emacs")
                    .map(|(_, version, _)| version.clone());
                for (name, version, range) in &versions {
                    let message = if *name == "emacs" {
                        // A major version alone stands for its first release.
                        (version_less(version, &[24]) || (version.len() > 1 && version_less(version, &[24, 1])))
                            .then(|| {
                            "The `emacs` dependency is older than 24.1, the first release with package.el support for it".to_owned()
                        })
                    } else if version[0] >= 19_001_201 {
                        Some(format!(
                            "The dependency on `{name}` names a snapshot version"
                        ))
                    } else if *version == [0] {
                        Some(format!("The dependency on `{name}` has no real version"))
                    } else if *name == "cl-lib"
                        && !version_less(&[1, 0], version)
                        && emacs
                            .as_ref()
                            .is_some_and(|emacs| !version_less(emacs, &[24, 3]))
                    {
                        Some("Emacs 24.3 and later include `cl-lib` 1.0".to_owned())
                    } else {
                        None
                    };
                    problems.extend(message.map(|message| (*range, message)));
                }
            }
            _ => problems.push((
                (0, blanked.len()),
                "`Package-Requires` is not a single list of dependencies".to_owned(),
            )),
        }
        for ((start, end), message) in problems {
            self.report(
                HEADER,
                (range.0 + start, range.0 + end),
                message,
                Some(Lint::Dependency),
            );
        }
    }

    fn footer(&mut self, file: Option<&str>) {
        let view = self.source.view;
        let Some(stem) = &self.library.stem else {
            return;
        };
        let last = view.text.trim_end().lines().next_back().unwrap_or_default();
        let last = line_range(view.text, last);
        let (kind, feature) = match stem.strip_suffix("-theme") {
            Some(theme) => ("provide-theme", theme),
            None => ("provide", stem.as_str()),
        };
        let provided = view.analysis.definitions.iter().any(|definition| {
            definition.space == Space::Feature
                && !definition.declaration
                && (definition.kind == kind || definition.kind == "provide")
                && (definition.name == feature || definition.name == *stem)
        }) || self.top.iter().any(|call| call.name == "provide-me");
        if !provided {
            let message = format!("The file has no `({kind} '{feature})`");
            self.report(HEADER, last, message, Some(Lint::Provide));
        }
        if let Some(file) = file {
            let ends = view.text.lines().any(|line| {
                line.strip_prefix(";;;")
                    .and_then(|rest| rest.trim_start().strip_prefix(file))
                    .is_some_and(|rest| rest.starts_with(" ends here"))
            });
            if !ends {
                let message = format!("The file does not end with `;;; {file} ends here`");
                self.report(HEADER, last, message, Some(Lint::Unparsable));
            }
        }
    }
}

/// The range of `part`, a slice of `text`.
fn slice_range(text: &str, part: &str) -> (usize, usize) {
    let start = part.as_ptr() as usize - text.as_ptr() as usize;
    (start, start + part.len())
}

/// The range of a line of `text`. An empty default is not part of the text.
fn line_range(text: &str, line: &str) -> (usize, usize) {
    if line.is_empty() {
        (0, 0)
    } else {
        slice_range(text, line)
    }
}

/// Whether the summary has the word "Emacs" on its own. "Emacs Lisp" and
/// ".emacs" are different names.
fn mentions_emacs(summary: &str) -> bool {
    let lower = summary.to_ascii_lowercase();
    lower.match_indices("emacs").any(|(at, word)| {
        let before = lower[..at].chars().next_back();
        let after = &lower[at + word.len()..];
        !before.is_some_and(|c| c.is_alphanumeric() || c == '.')
            && !after.starts_with(char::is_alphanumeric)
            && !after.trim_start_matches([' ', '-']).starts_with("lisp")
    })
}

/// The title of a `;;; TITLE` line.
fn heading(line: &str) -> Option<&str> {
    line.strip_prefix(";;;")?
        .trim_start_matches(';')
        .strip_prefix(' ')
}

/// The problem of the `;;; Commentary:` section, if there is one.
fn commentary(text: &str) -> Option<&'static str> {
    let mut lines = text.lines();
    if !lines.any(|line| {
        heading(line).is_some_and(|title| {
            let title = title.trim_end();
            title.eq_ignore_ascii_case("commentary:")
                || title.eq_ignore_ascii_case("documentation:")
        })
    }) {
        return Some("The `;;; Commentary:` section is missing");
    }
    let filled = lines
        .take_while(|line| {
            (line.trim().is_empty() || line.starts_with(';'))
                && !heading(line).is_some_and(|title| title.trim_end().ends_with(':'))
        })
        .any(|line| {
            !line
                .trim_matches(|c: char| c == ';' || c.is_whitespace())
                .is_empty()
        });
    (!filled).then_some("The `;;; Commentary:` section is empty")
}

/// The `.emacs.d` path elements in strings and symbols.
fn emacs_directories(node: &Node, start: usize, text: &str, out: &mut Vec<(usize, usize)>) {
    if matches!(node.kind, Kind::String | Kind::Symbol) {
        const NAME: &str = ".emacs.d";
        let token = &text[start..start + node.len];
        for (at, _) in token.match_indices(NAME) {
            let before = token[..at].chars().next_back();
            let after = token[at + NAME.len()..].chars().next();
            if before.is_none_or(|c| matches!(c, '/' | '"') || c.is_whitespace())
                && !after.is_some_and(|c| c.is_alphanumeric())
            {
                out.push((start + at, start + at + NAME.len()));
            }
        }
        return;
    }
    let mut offset = start;
    for child in &node.children {
        emacs_directories(child, offset, text, out);
        offset += child.len;
    }
}

/// The closing parentheses that start a line, except after a comment line.
/// `previous` is the kind of the last token that is not whitespace.
fn lonely_parens(
    node: &Node,
    start: usize,
    text: &str,
    previous: &mut Option<Kind>,
    out: &mut Vec<usize>,
) {
    if node.is_token() {
        if node.kind == Kind::Close {
            let line = text[..start].rfind('\n').map_or(0, |lf| lf + 1);
            if line > 0 && text[line..start].trim().is_empty() && *previous != Some(Kind::Comment) {
                out.push(start);
            }
        }
        if node.kind != Kind::Whitespace {
            *previous = Some(node.kind);
        }
        return;
    }
    let mut offset = start;
    for child in &node.children {
        lonely_parens(child, offset, text, previous, out);
        offset += child.len;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::project::{Environment, Inputs, UserConfig, resolve};

    const NAME: &str = "file:///work/foo.el";

    /// A main file without findings, with `body` after `;;; Code:`.
    fn package(body: &str) -> String {
        format!(
            ";;; foo.el --- Do things -*- lexical-binding: t; -*-\n\
             ;; Version: 1.0\n;; Keywords: tools\n;; URL: https://example.com/foo\n\
             ;; Package-Requires: ((emacs \"29.1\"))\n\
             ;;; Commentary:\n;; It does things.\n;;; Code:\n{body}\n\
             (provide 'foo)\n;;; foo.el ends here\n"
        )
    }

    fn secondary(stem: &str, body: &str) -> String {
        format!(
            ";;; {stem}.el --- Part -*- lexical-binding: t; -*-\n;;; Code:\n{body}\n\
             (provide '{stem})\n;;; {stem}.el ends here\n"
        )
    }

    fn check_in(environment: Option<Environment>, uri: &str, text: &str) -> Vec<(String, String)> {
        crate::lsp::check_source(
            text.to_owned(),
            uri,
            None,
            environment,
            &DiagnosticFilter::default(),
        )
        .into_iter()
        .filter(|item| {
            item["Code"]
                .as_str()
                .is_some_and(|code| code.ends_with("-convention"))
        })
        .map(|item| {
            let line = item["Line"].as_u64().unwrap() as usize;
            let column = |key: &str| item[key].as_u64().unwrap() as usize;
            let end = if item["EndLine"] == item["Line"] {
                column("EndCharacter")
            } else {
                column("Character")
            };
            let line = text.lines().nth(line).unwrap();
            (
                item["Code"].as_str().unwrap().to_owned(),
                line[column("Character")..end].to_owned(),
            )
        })
        .collect()
    }

    /// The reported source text of one code in the main file of a package.
    fn found(code: &str, body: &str) -> Vec<String> {
        check_in(None, NAME, &package(body))
            .into_iter()
            .map(|(found, text)| {
                assert_eq!(found, code, "{text}");
                text
            })
            .collect()
    }

    /// The header messages of a file.
    fn header_messages(uri: &str, text: &str) -> Vec<String> {
        let filter = DiagnosticFilter::default();
        crate::lsp::check_source(text.to_owned(), uri, None, None, &filter)
            .into_iter()
            .filter(|item| item["Code"] == HEADER)
            .map(|item| item["Message"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn complete_packages_and_plain_snippets_are_quiet() {
        let body = "(defgroup foo nil \"Foo.\" :group 'tools)\n\
                    (defcustom foo-verbose nil \"V.\" :type 'boolean)\n\
                    (defun foo-run () (error \"No foo\"))";
        assert_eq!(check_in(None, NAME, &package(body)), []);
        for text in [
            "(defun bar (x) x)",
            ";; -*- lexical-binding: t; -*-\n(defun bar (x) x)\n(advice-add 'yank :around #'bar)",
            "",
        ] {
            assert_eq!(check_in(None, NAME, text), []);
            assert_eq!(check_in(None, "untitled:check-file", text), []);
        }
    }

    #[test]
    fn only_library_files_are_checked() {
        let body = package("(defun bar () 1)");
        for name in [
            "foo-test.el",
            "foo-tests.el",
            "foo-autoloads.el",
            "foo-pkg.el",
            ".dir-locals.el",
            "init.el",
        ] {
            assert_eq!(
                check_in(None, &format!("file:///work/{name}"), &body),
                [],
                "{name}"
            );
        }
        for dir in [
            "test",
            "tests",
            "bench",
            "scripts",
            ".emacs.d",
            ".emacs.d/lisp",
        ] {
            assert_eq!(
                check_in(None, &format!("file:///work/{dir}/foo.el"), &body),
                [],
                "{dir}"
            );
        }
        let configuration = ";;; foo.el --- Mine -*- lexical-binding: t; -*-\n(leaf bar :ensure t)\n(defun bar () 1)\n";
        assert_eq!(check_in(None, NAME, configuration), []);
        let emacs = ";;; foo.el --- Core -*- lexical-binding: t; -*-\n;; This file is part of GNU Emacs.\n(defun bar () 1)\n";
        assert_eq!(check_in(None, NAME, emacs), []);
        let header = ";;; foo.el --- Mine -*- lexical-binding: t; -*-\n(next-line)\n(provide 'foo)\n;;; foo.el ends here\n";
        assert_eq!(check_in(None, NAME, header).len(), 1);
        assert_eq!(
            check_in(None, NAME, &package("(defun bar () 1")),
            [],
            "invalid syntax"
        );
    }

    #[test]
    fn names_start_with_the_package_prefix() {
        assert_eq!(
            found(
                NAMING,
                "(defun bar-a () 1)\n(defvar bar-b 1)\n(cl-defstruct (bar-c) a)\n(defalias 'bar-d #'ignore)\n\
                 (when t (defmacro bar-e () 1))\n(define-derived-mode bar-mode nil \"B\")"
            ),
            ["bar-a", "bar-b", "bar-c", "bar-d", "bar-e", "bar-mode"]
        );
        assert_eq!(
            found(
                NAMING,
                "(defvar bar-external)\n(cl-defmethod bar-method ((x list)) x)\n(defun foo-a () 1)\n\
                 (defun foo--b () (defvar bar-x) 1)\n(defmacro define-foo-thing () 1)\n(defmacro with-foo-a () 1)\n\
                 (declare-function bar-c \"bar\")\n'(defun bar-d ())"
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            found(
                NAMING,
                "(defun foo/a () 1)\n(defun foo:b () 1)\n(defun foo-/ () 1)\n(defun foo-/= () 1)\n(defun pcomplete/foo () 1)"
            ),
            ["foo/a", "foo:b"]
        );
        assert_eq!(
            found(
                NAMING,
                "(defvar *foo* 1)\n(defvar foo-* 1)\n(defun foo* () 1)"
            ),
            ["*foo*"]
        );
        assert_eq!(
            found(
                NAMING,
                ";;;###autoload\n(defun foo--a () 1)\n;;;###autoload\n(defun foo-b () 1)"
            ),
            ["foo--a"]
        );
        assert_eq!(
            found(
                NAMING,
                "(defcustom foo-a-p nil \"A.\" :type 'boolean)\n(defcustom foo-b nil \"B.\" :type 'hook)\n\
                 (defcustom foo-c-hook nil \"C.\" :type 'hook)\n(defcustom foo-d-functions nil \"D.\" :type 'hook)\n\
                 (defcustom foo-e-p nil \"E.\" :type 'function)"
            ),
            ["foo-a-p", "foo-b"]
        );
        let emacs = package("").replace("foo", "foo-emacs");
        assert_eq!(
            check_in(None, "file:///work/foo-emacs.el", &emacs),
            [(NAMING.to_owned(), "foo-emacs".to_owned())]
        );
    }

    #[test]
    fn loading_rules_report_configuration_code() {
        assert_eq!(
            found(
                LOADING,
                "(with-eval-after-load 'org (ignore))\n(eval-after-load 'org '(ignore))\n\
                 (eval-when-compile (require 'cl))\n(require 'cl-macs)\n(require 'cl-lib)\n\
                 (defun foo-a ()\n(advice-add 'yank :before #'foo-b)\n(advice-add 'foo-b :before #'ignore)\n(global-set-key \"a\" #'foo-b))\n\
                 (define-advice kill-line (:before ()) nil)\n(defadvice kill-word (before foo) nil)\n\
                 (global-set-key [f12] #'foo-a)\n(when t (keymap-global-set \"C-c C-x\" #'foo-a))\n\
                 (defvar foo-dir \"~/.emacs.d/foo\")\n(defvar foo-other \"x.emacs.d\") ; .emacs.d"
            ),
            [
                "with-eval-after-load",
                "eval-after-load",
                "cl",
                "cl-macs",
                "yank",
                "kill-line",
                "kill-word",
                "global-set-key",
                "keymap-global-set",
                ".emacs.d"
            ]
        );
    }

    #[test]
    fn mode_and_custom_rules_report_missing_keywords() {
        assert_eq!(
            found(
                MODE_AND_CUSTOM,
                "(defgroup foo nil \"Foo.\")\n(defgroup foo-a-mode nil \"A.\" :group 'tools)\n\
                 (defgroup foo-b-mode nil \"B.\" :group 'foo-b)\n(defcustom foo-c 1 \"C.\")\n\
                 (define-minor-mode foo-d-mode \"D.\" :global t)\n(define-minor-mode foo-e-mode \"E.\" :global nil)\n\
                 ;;;###autoload\n(define-minor-mode foo-f-mode \"F.\" :global t)\n\
                 (define-minor-mode foo-g-mode \"G.\" :global t :require 'foo)\n\
                 (define-globalized-minor-mode foo-h-mode foo-e-mode foo-e-mode)\n\
                 (define-minor-mode foo--i-mode \"I.\" :global t)\n\
                 (make-variable-buffer-local 'tab-width)\n(make-variable-buffer-local 'foo-c)"
            ),
            [
                "foo",
                "foo-a-mode",
                "foo-c",
                "foo-d-mode",
                "foo-h-mode",
                "tab-width"
            ]
        );
    }

    #[test]
    fn programming_rules_report_style_problems() {
        assert_eq!(
            found(
                PROGRAMMING,
                "(defun foo-a ()\n(next-line)\n(with-no-warnings (previous-line))\n(call-interactively #'next-line)\n\
                 (goto-char (point-min))\n(end-of-buffer)\n(replace-string \"a\" \"b\"))\n\
                 (defun foo-b (x)\n(y-or-n-p \"Go\")\n(y-or-n-p \"Go? \")\n(yes-or-no-p (format \"%s\" x))\n\
                 (error \"Bad.\")\n(user-error \"Wait...\")\n(error \"Bad\"))"
            ),
            [
                "next-line",
                "end-of-buffer",
                "replace-string",
                "\"Go\"",
                "\"Bad.\""
            ]
        );
        assert_eq!(
            found(
                PROGRAMMING,
                "(defun foo-next () (cl-flet ((next-line () 1)) (next-line)))"
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            found(
                PROGRAMMING,
                "(defun foo-a ()\n  1\n  )\n(defun foo-b ()\n  1 ; one\n  )\n(defvar foo-c \"\n)\")"
            ),
            [")"]
        );
    }

    #[test]
    fn main_headers_are_complete() {
        assert_eq!(header_messages(NAME, &package("")), Vec::<String>::new());
        assert_eq!(
            header_messages(
                NAME,
                ";;; bar.el --- foo for Emacs.\n;; Package-Requires: ((emacs \"29.1\"))\n(ignore)\n"
            ),
            [
                "The first line does not set `lexical-binding: t`",
                "The `Version` header is missing",
                "The `URL` header is missing",
                "The `;;; Commentary:` section is missing",
                "The `;;; Code:` section is missing",
                "The first line names `bar.el`, but the file is `foo.el`",
                "The package summary does not start with an uppercase letter or a digit",
                "The package summary ends with a period",
                "The package summary contains the redundant word `Emacs`",
                "The file has no `(provide 'foo)`",
                "The file does not end with `;;; foo.el ends here`",
            ]
        );
        for (from, to, message) in [
            ("Do things", "", "The package summary is empty"),
            (
                "Do things",
                &"A".repeat(61),
                "The package summary has 61 characters, more than 60",
            ),
            ("Version: 1.0", "Version: v1", "`v1` is not a valid version"),
            (
                "https://example.com/foo",
                "ftp://a",
                "The `URL` header is not a single HTTP or HTTPS URL",
            ),
            (
                "https://example.com/foo",
                "https://a https://b",
                "The `URL` header is not a single HTTP or HTTPS URL",
            ),
            (
                "Keywords: tools",
                "Keywords: foo, bar",
                "The `Keywords` header has no keyword of `finder-known-keywords`",
            ),
            (
                ";; It does things.\n",
                ";;\n",
                "The `;;; Commentary:` section is empty",
            ),
            (
                "(emacs \"29.1\")",
                "(emacs \"23.4\")",
                "The `emacs` dependency is older than 24.1, the first release with package.el support for it",
            ),
            (
                "(emacs \"29.1\")",
                "(emacs \"24.0.50\")",
                "The `emacs` dependency is older than 24.1, the first release with package.el support for it",
            ),
            (
                "(emacs \"29.1\")",
                "(emacs 29.1)",
                "Expected `(PACKAGE \"VERSION\")`, got `(emacs 29.1)`",
            ),
            (
                "(emacs \"29.1\")",
                "(emacs \"29.1\") (a \"x\")",
                "`x` is not a valid version for `a`",
            ),
            (
                "(emacs \"29.1\")",
                "(emacs \"29.1\")\n;;   (a \"20240101.1\")",
                "The dependency on `a` names a snapshot version",
            ),
            (
                "(emacs \"29.1\")",
                "(emacs \"29.1\") a",
                "The dependency on `a` has no real version",
            ),
            (
                "(emacs \"29.1\")",
                "(emacs \"24.3\") (cl-lib \"1.0\")",
                "Emacs 24.3 and later include `cl-lib` 1.0",
            ),
            (
                "((emacs \"29.1\"))",
                "((emacs \"29.1\")",
                "`Package-Requires` is not a single list of dependencies",
            ),
        ] {
            assert_eq!(
                header_messages(NAME, &package("").replace(from, to)),
                [message]
            );
        }
        for (from, to) in [
            ("Do things", "Edit Emacs Lisp"),
            ("Do things", "Read .emacs files"),
            (
                "URL: https://example.com/foo",
                "Homepage: <http://example.com>",
            ),
            ("Keywords: tools", "Keywords: foo, lisp"),
            ("(emacs \"29.1\")", "(emacs \"24\") (cl-lib \"0.5\")"),
            (";; Keywords: tools\n", ""),
        ] {
            assert_eq!(
                header_messages(NAME, &package("").replace(from, to)),
                Vec::<String>::new(),
                "{to}"
            );
        }
        let theme = package("")
            .replace("foo", "foo-theme")
            .replace("(provide 'foo-theme)", "(provide-theme 'foo)");
        assert_eq!(
            header_messages("file:///work/foo-theme.el", &theme),
            Vec::<String>::new()
        );
        assert_eq!(
            header_messages(
                "untitled:check-file",
                &package("").replace("(provide 'foo)", "")
            ),
            ["The file has no `(provide 'foo)`"]
        );
    }

    fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    fn check_file(root: &Path, name: &str) -> Vec<(String, String)> {
        let environment = resolve(
            root,
            &Inputs {
                user: &UserConfig::default(),
                emacs_version: None,
                trusted: false,
                emacs_load_path: None,
            },
        );
        let path = environment.root.join(name);
        let uri = url::Url::from_file_path(&path).unwrap();
        check_in(
            Some(environment),
            uri.as_str(),
            &fs::read_to_string(path).unwrap(),
        )
    }

    #[test]
    fn secondary_files_share_the_package_of_their_workspace() {
        let main = package("(defun foo-a () 1)");
        let part = secondary("foo-part", "(defun foo-b () 1)\n(defun bar () 1)");
        let bare = "(keymap-set m \"C-c a\" #'x)\n";
        let bar = [(NAMING.to_owned(), "bar".to_owned())];
        for manifest in [
            ("Keg", "(package (foo (recipe . (foo))))"),
            ("Eask", "(package \"foo\" \"1.0\" \"Foo\")"),
            ("Cask", "(package-file \"foo.el\")"),
            ("notes.txt", ""),
        ] {
            let dir = workspace(&[
                manifest,
                ("foo.el", &main),
                ("foo-part.el", &part),
                ("foo-bare.el", bare),
                ("test/foo-util.el", bare),
            ]);
            assert_eq!(check_file(dir.path(), "foo.el"), []);
            assert_eq!(check_file(dir.path(), "foo-part.el"), bar, "{manifest:?}");
            assert!(
                check_file(dir.path(), "foo-bare.el")
                    .contains(&(KEY_BINDING.to_owned(), "\"C-c a\"".to_owned()))
            );
            assert_eq!(check_file(dir.path(), "test/foo-util.el"), []);
        }
    }

    #[test]
    fn unknown_packages_have_no_prefix_findings() {
        let part = secondary(
            "foo-part",
            "(defun foo-b () 1)\n(defun bar () 1)\n(advice-add 'foo-c :before #'foo-b)",
        );
        // The index is still loading, or the file is outside every workspace.
        assert_eq!(check_in(None, "file:///work/foo-part.el", &part), []);
        let bar = [(NAMING.to_owned(), "bar".to_owned())];
        for main in ["foo.el", "foo-mode.el"] {
            let dir = workspace(&[(main, "(defun foo-a () 1)"), ("foo-part.el", &part)]);
            assert_eq!(check_file(dir.path(), "foo-part.el"), bar, "{main}");
        }
        let dir = workspace(&[("foo-part.el", &part)]);
        assert_eq!(check_file(dir.path(), "foo-part.el").len(), 3);
    }

    #[test]
    fn emacs_files_are_not_part_of_a_neighboring_package() {
        let marker = ";;; Code:\n;; This file is part of GNU Emacs.\n";
        let mark = |text: String| text.replacen(";;; Code:\n", marker, 1);
        let dir = workspace(&[
            ("foo.el", &mark(package(""))),
            (
                "foo-part.el",
                &mark(secondary("foo-part", "(defun bar () 1)")),
            ),
            ("simple.el", &mark(secondary("simple", "(defun bar () 1)"))),
        ]);
        let bar = [(NAMING.to_owned(), "bar".to_owned())];
        assert_eq!(check_file(dir.path(), "foo-part.el"), bar);
        assert_eq!(check_file(dir.path(), "simple.el"), []);
    }

    #[test]
    fn package_requires_belongs_in_the_main_file() {
        let requires = |list: &str| {
            package("")
                .replace("foo", "foo-extra")
                .replace("((emacs \"29.1\"))", list)
        };
        let main = package("");
        for (list, expected) in [
            (
                "((emacs \"29.1\"))",
                vec![(HEADER.to_owned(), "((emacs \"29.1\"))".to_owned())],
            ),
            // A companion package depends on the package of the manifest.
            ("((emacs \"29.1\") (foo \"1.0\"))", vec![]),
        ] {
            let extra = requires(list);
            let dir = workspace(&[
                ("Keg", "(package (foo))"),
                ("foo.el", &main),
                ("foo-extra.el", &extra),
            ]);
            assert_eq!(check_file(dir.path(), "foo-extra.el"), expected);
        }
        // Without a manifest, both files can be packages.
        let extra = requires("((emacs \"29.1\"))");
        let dir = workspace(&[("foo.el", &main), ("foo-extra.el", &extra)]);
        assert_eq!(check_file(dir.path(), "foo-extra.el"), []);
    }

    #[test]
    fn user_configurations_are_not_packages() {
        let keys = secondary(
            "my-keys",
            "(keymap-global-set \"C-c a\" #'x)\n(with-eval-after-load 'org (ignore))",
        );
        let vendored = package("(defun bar () 1)");
        let dir = workspace(&[
            ("init.el", "(keymap-set m \"C-c a\" #'x)"),
            ("Cask", "(source melpa)\n(depends-on \"dash\")"),
            ("lisp/my-keys.el", &keys),
            ("lisp/foo.el", &vendored),
        ]);
        assert_eq!(check_file(dir.path(), "init.el"), []);
        assert_eq!(check_file(dir.path(), "lisp/my-keys.el"), []);
        // A vendored package stays a package.
        assert_eq!(
            check_file(dir.path(), "lisp/foo.el"),
            [(NAMING.to_owned(), "bar".to_owned())]
        );
    }

    #[test]
    fn package_lint_findings_yield_to_static_findings_of_the_same_rule() {
        for (message, rule) in [
            (
                "This key sequence is reserved (see Key Binding Conventions in the Emacs Lisp manual)",
                Lint::Key,
            ),
            (
                "\"bar\" doesn't start with package's prefix \"foo\".",
                Lint::Prefix,
            ),
            (
                "Aliases should start with the package's prefix \"foo\".",
                Lint::Prefix,
            ),
            (
                "`foo/a' contains a non-standard separator `/', use hyphens instead (see Elisp Coding Conventions).",
                Lint::Separator,
            ),
            (
                "Private functions generally should not be autoloaded.",
                Lint::PrivateAutoload,
            ),
            ("package.el cannot parse this buffer: x", Lint::Unparsable),
            (
                "The package summary should not end with a period.",
                Lint::Summary,
            ),
            (
                "\"v1\" is not a valid version. MELPA will handle this, but other archives will not.",
                Lint::Version,
            ),
            (
                "\"x\" is not a valid version string: see `version-to-list'.",
                Lint::Dependency,
            ),
            ("Package should have a Homepage or URL header.", Lint::Url),
            (
                "Package should have a ;;; Commentary section.",
                Lint::Commentary,
            ),
            ("There is no `provide' form.", Lint::Provide),
            (
                "`eval-after-load' is for use in configurations, and should rarely be used in packages.",
                Lint::EvalAfterLoad,
            ),
            (
                "Closing parens should not be wrapped onto new lines.",
                Lint::LonelyParen,
            ),
        ] {
            assert_eq!(Lint::of(message), Some(rule), "{message}");
        }
        assert_eq!(Lint::of("Package dash is not installable."), None);

        let text = package("(defun bar () 1)\n(defun foo-a () 1)");
        let line = |needle: &str| text.find(needle).unwrap();
        let tree = Tree::parse_str(&text);
        let analysis = crate::analysis::analyze(&text, &tree);
        let view = View {
            uri: NAME,
            text: &text,
            tree: &tree,
            analysis: &analysis,
        };
        let index = OccurrenceIndex::new(&analysis);
        let remaining = |filter: &DiagnosticFilter| {
            let findings = check(
                None,
                view,
                &index,
                &crate::analysis::forms(&tree),
                true,
                false,
                filter,
            );
            let at = |start: usize, message: &str| json!({"source": "elsmith-package-lint", "start": start, "end": null, "severity": 1, "message": message});
            let report: crate::oracle::Report = serde_json::from_value(json!({
                "byteCompile": [], "checkdoc": [],
                "packageLint": {"status": "ok", "findings": [
                    at(line("(defun bar"), "\"bar\" doesn't start with package's prefix \"foo\"."),
                    at(line("(defun foo-a"), "\"foo-a\" doesn't start with package's prefix \"x\"."),
                    at(0, "Package should have a Homepage or URL header."),
                ]}
            }))
            .unwrap();
            report
                .diagnostics(&text, crate::position::Encoding::Utf16, filter, &findings)
                .len()
        };
        let mut filter = DiagnosticFilter::default();
        assert_eq!(remaining(&filter), 2);
        filter.disable_strict(&[NAMING.to_owned()]).unwrap();
        assert_eq!(remaining(&filter), 3);
    }
}

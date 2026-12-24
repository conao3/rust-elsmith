use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::analysis::{
    Analysis, Definition, Form, Role, Space, analyze, form_at_range, forms, symbol_name,
};
use crate::catalog::{self, Catalog, Kind, LibraryDefinition, LibrarySummary, Source};
use crate::document::Documents;
use crate::navigation::{self, Lines};
use crate::position::{Encoding, Position};
use crate::semantic;
use crate::signature::{self, Signature};
use crate::syntax::{Kind as Syntax, Node, Tree};
use crate::workspace::{self, FileIndex, IndexedDefinition, Workspace};

const COMPLETION_LIMIT: usize = 500;
const FEATURE_HEADS: &[&str] = &[
    "require",
    "featurep",
    "provide",
    "with-eval-after-load",
    "eval-after-load",
    "unload-feature",
];

pub struct Parsed {
    pub uri: String,
    pub text: String,
    pub tree: Tree,
    pub analysis: Analysis,
}

pub(crate) struct World<'a> {
    pub documents: &'a Documents,
    pub workspace: Option<&'a Workspace>,
    pub catalog: Option<&'a Catalog>,
    pub cache: Option<&'a Path>,
    pub encoding: Encoding,
    pub client: &'a Value,
}

pub(crate) enum LoadedView<'a> {
    Borrowed(View<'a>),
    Owned(Box<Parsed>),
}

impl LoadedView<'_> {
    pub(crate) fn as_view(&self) -> View<'_> {
        match self {
            LoadedView::Borrowed(view) => *view,
            LoadedView::Owned(parsed) => View {
                uri: &parsed.uri,
                text: &parsed.text,
                tree: &parsed.tree,
                analysis: &parsed.analysis,
            },
        }
    }
}

#[derive(Clone, Copy)]
pub struct View<'a> {
    pub uri: &'a str,
    pub text: &'a str,
    pub tree: &'a Tree,
    pub analysis: &'a Analysis,
}

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub usage: Option<String>,
    pub role: String,
    pub origin: Option<String>,
    pub doc: Option<String>,
    pub feature: Option<String>,
    pub source: &'static str,
    pub kind: Option<Kind>,
}

pub(crate) struct DiagnosticSymbol<'a> {
    pub feature: Option<&'a str>,
    pub usage: Option<Cow<'a, str>>,
}

struct Target {
    start: usize,
    end: usize,
    name: String,
    space: Space,
    role: Role,
    binder: Option<usize>,
}

fn symbol_char(c: char) -> bool {
    !(c.is_whitespace()
        || matches!(
            c,
            '(' | ')' | '[' | ']' | '"' | ';' | '\'' | '`' | ',' | '#'
        ))
}

/// The text that completes `prefix` to `name` and the text the client filters by when it differs.
/// The reader of the file turns the completed text back into `name`.
fn completion_surface(
    name: &str,
    prefix: &str,
    shorthands: &[(String, String)],
) -> Option<(String, Option<String>)> {
    if name.is_empty() {
        return None;
    }
    let literal = format!("#_{name}");
    if prefix.starts_with("#_") {
        return literal.starts_with(prefix).then_some((literal, None));
    }
    if shorthands.is_empty() {
        return name.starts_with(prefix).then(|| (name.to_owned(), None));
    }
    let reads_as_name = |surface: &str| {
        symbol_name(surface, shorthands).is_some_and(|(expanded, _)| expanded == name)
    };
    let short = shorthands.iter().find_map(|(short, long)| {
        let surface = format!("{short}{}", name.strip_prefix(long.as_str())?);
        (!surface.is_empty() && surface.starts_with(prefix) && reads_as_name(&surface))
            .then_some(surface)
    });
    if let Some(short) = short {
        return Some((short, None));
    }
    if !name.starts_with(prefix) {
        return None;
    }
    if reads_as_name(name) {
        return Some((name.to_owned(), None));
    }
    reads_as_name(&literal).then(|| (literal, Some(name.to_owned())))
}

pub fn string_value(literal: &str) -> String {
    let body = literal
        .strip_prefix('"')
        .map(|rest| rest.strip_suffix('"').unwrap_or(rest))
        .unwrap_or(literal);
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('\n') | Some(' ') | None => {}
            Some(other) => out.push(other),
        }
    }
    out
}

pub fn doc_text(doc: &str, markdown: bool) -> String {
    let mut out = String::new();
    let chars: Vec<char> = doc.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '\\' && chars.get(index + 1) == Some(&'\\') {
            let next = chars.get(index + 2).copied();
            match next {
                Some('=') => {
                    index += 3;
                    if let Some(&escaped) = chars.get(index) {
                        out.push(escaped);
                        index += 1;
                    }
                    continue;
                }
                Some(open @ ('[' | '<' | '{')) => {
                    let close = match open {
                        '[' => ']',
                        '<' => '>',
                        _ => '}',
                    };
                    if let Some(length) = chars[index + 3..].iter().position(|c| *c == close) {
                        let name: String = chars[index + 3..index + 3 + length].iter().collect();
                        if open == '[' {
                            if markdown {
                                out.push_str(&format!("`M-x {name}`"));
                            } else {
                                out.push_str(&format!("M-x {name}"));
                            }
                        }
                        index += 4 + length;
                        continue;
                    }
                }
                _ => {}
            }
        }
        if c == '`' || c == '‘' {
            let close = if c == '`' { '\'' } else { '’' };
            if let Some(length) = chars[index + 1..]
                .iter()
                .take(80)
                .position(|candidate| *candidate == close || *candidate == '\n')
                && chars[index + 1 + length] == close
                && length > 0
            {
                let inner: String = chars[index + 1..index + 1 + length].iter().collect();
                if markdown {
                    out.push('`');
                    out.push_str(&inner);
                    out.push('`');
                } else {
                    out.push_str(&inner);
                }
                index += length + 2;
                continue;
            }
        }
        if markdown && matches!(c, '*' | '_' | '<' | '>' | '[' | ']' | '\\' | '#' | '|') {
            out.push('\\');
        }
        out.push(c);
        index += 1;
    }
    out
}

fn in_text(node: &Node, offset: usize, target: usize, text: &str) -> bool {
    let mut at = offset;
    for child in &node.children {
        let end = at + child.len;
        if at < target && target <= end {
            match child.kind {
                Syntax::Comment => return true,
                Syntax::String => {
                    let closed = child.len > 1 && text[..end].ends_with('"');
                    return target < end || !closed;
                }
                _ if !child.children.is_empty() => return in_text(child, at, target, text),
                _ => {}
            }
        }
        at = end;
    }
    false
}

fn atom_text<'t>(form: &Form, text: &'t str) -> &'t str {
    let (start, end) = form.range();
    &text[start..end]
}

fn is_string(form: &Form) -> bool {
    matches!(
        form,
        Form::Atom {
            kind: Syntax::String,
            ..
        }
    )
}

fn usage_from_arglist(name: &str, arglist: &Form, text: &str) -> Option<String> {
    let Form::List { items, .. } = arglist else {
        return None;
    };
    let mut parts = vec![name.to_owned()];
    for item in items {
        match item {
            Form::Atom {
                kind: Syntax::Symbol,
                ..
            } => {
                let symbol = atom_text(item, text);
                if symbol.starts_with('&') {
                    parts.push(symbol.to_owned());
                } else {
                    parts.push(symbol.to_uppercase());
                }
            }
            Form::List { items: inner, .. } => {
                let raw = atom_text(item, text);
                match inner.first() {
                    Some(
                        first @ Form::Atom {
                            kind: Syntax::Symbol,
                            ..
                        },
                    ) => {
                        let (start, end) = first.range();
                        let (list_start, _) = item.range();
                        let symbol = &text[start..end];
                        parts.push(format!(
                            "{}{}{}",
                            &raw[..start - list_start],
                            symbol.to_uppercase(),
                            &raw[end - list_start..]
                        ));
                    }
                    _ => parts.push(raw.to_owned()),
                }
            }
            _ => parts.push(atom_text(item, text).to_owned()),
        }
    }
    Some(format!("({})", parts.join(" ")))
}

pub(crate) fn definition_usage_and_doc_span(
    text: &str,
    tree: &Tree,
    definition: &Definition,
) -> (Option<String>, Option<(usize, usize)>) {
    let Some(Form::List { items, .. }) = form_at_range(tree, definition.range) else {
        return (None, None);
    };
    let string_span_at = |index: usize| {
        items
            .get(index)
            .filter(|form| is_string(form))
            .map(Form::range)
    };
    let kind = definition.kind.as_str();
    match (definition.space, kind) {
        (
            Space::Function,
            "defun" | "defmacro" | "defsubst" | "define-inline" | "cl-defun" | "cl-defmacro"
            | "cl-defsubst" | "cl-iter-defun" | "iter-defun" | "cl-defgeneric",
        ) => {
            let usage = items
                .get(2)
                .and_then(|arglist| usage_from_arglist(&definition.name, arglist, text));
            let doc = (items.len() > 4).then(|| string_span_at(3)).flatten();
            (usage, doc)
        }
        (Space::Function, "cl-defmethod") => {
            let at = items
                .iter()
                .skip(2)
                .position(|item| matches!(item, Form::List { .. }))
                .map(|index| index + 2);
            let usage = at.and_then(|at| usage_from_arglist(&definition.name, &items[at], text));
            let doc = at.and_then(|at| {
                (items.len() > at + 2)
                    .then(|| string_span_at(at + 1))
                    .flatten()
            });
            (usage, doc)
        }
        (Space::Function, "defalias" | "fset") => (None, string_span_at(3)),
        (Space::Function | Space::Value, "define-minor-mode" | "define-globalized-minor-mode") => {
            (None, string_span_at(2))
        }
        (_, "define-derived-mode") => (None, string_span_at(4)),
        (
            Space::Value | Space::Face | Space::Group,
            "defvar" | "defconst" | "defcustom" | "defvar-local" | "defface" | "defgroup",
        ) => (None, string_span_at(3)),
        _ => (None, None),
    }
}

fn definition_details(view: View, definition: &Definition) -> (Option<String>, Option<String>) {
    let (usage, doc_span) = definition_usage_and_doc_span(view.text, view.tree, definition);
    let doc = doc_span.map(|(start, end)| string_value(&view.text[start..end]));
    (usage, doc)
}

fn role_text(kind: &str, space: Space) -> String {
    match (kind, space) {
        ("defmacro" | "cl-defmacro", _) => "Macro".into(),
        ("defsubst" | "define-inline" | "cl-defsubst", _) => "Inline function".into(),
        ("cl-defgeneric" | "cl-defmethod", _) => "Generic function".into(),
        ("defcustom", _) => "User option".into(),
        ("defconst", _) => "Constant".into(),
        ("defface", _) => "Face".into(),
        ("defgroup", _) => "Customization group".into(),
        ("provide" | "provide-theme", _) => "Feature".into(),
        ("declare-function", _) => "Declared function".into(),
        ("autoload", _) => "Autoloaded function".into(),
        ("define-minor-mode" | "define-globalized-minor-mode", Space::Value) => {
            "Minor mode variable".into()
        }
        ("define-minor-mode" | "define-globalized-minor-mode", _) => "Minor mode".into(),
        ("define-derived-mode", _) => "Major mode".into(),
        (_, Space::Value) => "Variable".into(),
        (_, Space::Function) => "Function".into(),
        (_, Space::Feature) => "Feature".into(),
        (other, _) => other.to_owned(),
    }
}

fn file_label(uri: &str) -> String {
    url::Url::parse(uri)
        .ok()
        .and_then(|url| url.to_file_path().ok())
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| uri.to_owned())
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count() + 1
}

fn kind_from_kind_name(kind: &str) -> Kind {
    if kind.contains("macro") && kind != "define-compiler-macro" {
        Kind::Macro
    } else {
        Kind::Function
    }
}

fn kind_from_definition(definition: &Definition) -> Kind {
    kind_from_kind_name(&definition.kind)
}

fn provided_feature(view: View<'_>) -> Option<&str> {
    view.analysis
        .definitions
        .iter()
        .find(|definition| definition.space == Space::Feature)
        .map(|definition| definition.name.as_str())
}

enum FoundDefinition<'a> {
    Open(View<'a>, &'a Definition, bool),
    Indexed(&'a FileIndex, &'a IndexedDefinition),
}

fn markup(markdown: bool, value: String) -> Value {
    json!({"kind": if markdown { "markdown" } else { "plaintext" }, "value": value})
}

impl<'a> World<'a> {
    fn supports(&self, pointer: &str, value: &str) -> bool {
        self.client
            .pointer(pointer)
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|item| item.as_str() == Some(value)))
    }

    fn flag(&self, pointer: &str) -> bool {
        self.client
            .pointer(pointer)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn view(&self, uri: &str) -> Option<View<'a>> {
        let (key, document) = self.documents.entry(uri)?;
        Some(View {
            uri: key,
            text: &document.text,
            tree: &document.tree,
            analysis: document.analysis(),
        })
    }

    pub(crate) fn load_view(&self, uri: &str) -> Option<LoadedView<'a>> {
        if let Some(view) = self.view(uri) {
            return Some(LoadedView::Borrowed(view));
        }
        self.workspace?
            .by_uri(uri)?
            .parse_full()
            .map(|parsed| LoadedView::Owned(Box::new(parsed)))
    }

    pub(crate) fn open_paths(&self) -> HashSet<PathBuf> {
        let mut open = HashSet::new();
        for (uri, _) in self.documents.iter() {
            if let Some(path) = url::Url::parse(uri)
                .ok()
                .and_then(|url| url.to_file_path().ok())
            {
                open.insert(fs::canonicalize(&path).unwrap_or(path));
            }
        }
        open
    }

    pub(crate) fn open_views(&self) -> Vec<View<'a>> {
        let mut documents: Vec<_> = self.documents.iter().collect();
        documents.sort_by(|a, b| a.0.cmp(b.0));
        documents
            .into_iter()
            .map(|(uri, document)| View {
                uri,
                text: &document.text,
                tree: &document.tree,
                analysis: document.analysis(),
            })
            .collect()
    }

    pub(crate) fn closed_files(&self) -> Vec<&'a FileIndex> {
        let Some(workspace) = self.workspace else {
            return Vec::new();
        };
        let open = self.open_paths();
        workspace
            .files()
            .filter(|file| !open.contains(&file.path))
            .collect()
    }

    pub(crate) fn closed_files_defining(
        &self,
        name: &str,
        open: &HashSet<PathBuf>,
    ) -> Vec<&'a FileIndex> {
        let Some(workspace) = self.workspace else {
            return Vec::new();
        };
        workspace
            .files_defining(name)
            .filter(|file| !open.contains(&file.path))
            .collect()
    }

    fn find_definition(
        &self,
        here: Option<View<'a>>,
        name: &str,
        space: Space,
        open_views: &[View<'a>],
        open_paths: &HashSet<PathBuf>,
    ) -> Option<FoundDefinition<'a>> {
        let find_open = |view: View<'a>| {
            view.analysis.definitions.iter().find(|definition| {
                definition.name == name && definition.space == space && !definition.declaration
            })
        };
        if let Some(view) = here
            && let Some(definition) = find_open(view)
        {
            return Some(FoundDefinition::Open(view, definition, true));
        }
        for &view in open_views {
            if here.is_some_and(|here| here.uri == view.uri) {
                continue;
            }
            if let Some(definition) = find_open(view) {
                return Some(FoundDefinition::Open(view, definition, false));
            }
        }
        for file in self.closed_files_defining(name, open_paths) {
            if here.is_some_and(|here| here.uri == file.uri) {
                continue;
            }
            if let Some(definition) = file.definitions.iter().find(|definition| {
                definition.name == name && definition.space == space && !definition.declaration
            }) {
                return Some(FoundDefinition::Indexed(file, definition));
            }
        }
        None
    }

    pub(crate) fn has_defined_symbol(
        &self,
        here: View<'a>,
        name: &str,
        space: Space,
        open_views: &[View<'a>],
        open_paths: &HashSet<PathBuf>,
    ) -> bool {
        self.find_definition(Some(here), name, space, open_views, open_paths)
            .is_some()
    }

    fn lines<'t>(&self, text: &'t str) -> Lines<'t> {
        Lines::new(text, self.encoding)
    }

    fn target(view: View, offset: usize) -> Option<Target> {
        if let Some(occurrence) = view.analysis.occurrence_at(offset) {
            return Some(Target {
                start: occurrence.start,
                end: occurrence.end,
                name: occurrence.name.clone(),
                space: occurrence.space,
                role: occurrence.role,
                binder: occurrence.binder,
            });
        }
        view.analysis
            .heads
            .iter()
            .find(|(start, end)| *start <= offset && offset <= *end)
            .and_then(|&(start, end)| {
                let (name, _) = crate::analysis::symbol_name(
                    &view.text[start..end],
                    &view.analysis.shorthands,
                )?;
                Some(Target {
                    start,
                    end,
                    name,
                    space: Space::Function,
                    role: Role::Reference,
                    binder: None,
                })
            })
    }

    fn indexed_definition_info(&self, file: &FileIndex, definition: &IndexedDefinition) -> Info {
        let line = definition.selection_range.start.line as usize + 1;
        let origin = if file.path.extension().and_then(|ext| ext.to_str()) == Some("elc") {
            format!("defined in `{}` (byte-compiled)", file_label(&file.uri))
        } else {
            format!("defined in `{}` (line {line})", file_label(&file.uri))
        };
        let doc = definition
            .doc_inline
            .clone()
            .or_else(|| definition.doc_span.and_then(|span| file.load_doc(span)));
        Info {
            usage: definition.usage.clone(),
            role: role_text(&definition.kind, definition.space),
            origin: Some(origin),
            doc,
            feature: file.provided_feature().map(str::to_owned),
            source: "workspace",
            kind: (definition.space == Space::Function)
                .then(|| kind_from_kind_name(&definition.kind)),
        }
    }

    fn definition_info(&self, view: View, definition: &Definition, here: bool) -> Info {
        let (usage, doc) = definition_details(view, definition);
        let line = line_of(view.text, definition.selection.0);
        let origin = if here {
            format!("defined in this file (line {line})")
        } else {
            format!("defined in `{}` (line {line})", file_label(view.uri))
        };
        let feature = (!here).then(|| provided_feature(view)).flatten();
        Info {
            usage,
            role: role_text(&definition.kind, definition.space),
            origin: Some(origin),
            doc,
            feature: feature.map(str::to_owned),
            source: if here { "document" } else { "workspace" },
            kind: (definition.space == Space::Function).then(|| kind_from_definition(definition)),
        }
    }

    fn emacs_origin(&self, catalog: &Catalog, source: Source) -> Option<String> {
        match source {
            Source::Lisp(path) => {
                let lisp = Path::new(&catalog.data.lisp_directory);
                let shown = path
                    .strip_prefix(lisp)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .trim_end_matches(".gz")
                    .to_owned();
                Some(format!(
                    "defined in `{shown}` (Emacs {})",
                    catalog.data.version
                ))
            }
            Source::C { file, path } => Some(if path.is_some() {
                format!(
                    "defined in C source `{file}` (Emacs {})",
                    catalog.data.version
                )
            } else {
                format!(
                    "defined in C source `{file}` (Emacs {}, source not installed)",
                    catalog.data.version
                )
            }),
            Source::Unknown => Some(format!("Emacs {}", catalog.data.version)),
        }
    }

    fn catalog_info(&self, name: &str, space: Space) -> Option<Info> {
        let catalog = self.catalog?;
        match space {
            Space::Function => {
                let function = catalog.function(name)?;
                let kind = catalog.kind(name);
                let role = match function.kind.as_str() {
                    "special-form" => "Special form",
                    "macro" => "Macro",
                    "subr" => "Built-in function",
                    _ => "Function",
                };
                let role = if function.autoload {
                    format!("Autoloaded {}", role.to_lowercase())
                } else {
                    role.to_owned()
                };
                let mut doc = function.doc.clone();
                if let Some(alias) = &function.alias {
                    let note = format!("Alias for `{alias}'.");
                    doc = Some(match doc {
                        Some(text) if !text.is_empty() => format!("{note}\n\n{text}"),
                        _ => note,
                    });
                }
                Some(Info {
                    usage: function.usage.clone(),
                    role,
                    origin: self.emacs_origin(catalog, catalog.function_source(name)),
                    doc,
                    feature: None,
                    source: "emacs",
                    kind,
                })
            }
            Space::Value => {
                let variable = catalog.variable(name)?;
                let role = if variable.constant {
                    "Constant"
                } else if variable.special {
                    "Special variable"
                } else {
                    "Variable"
                };
                Some(Info {
                    usage: None,
                    role: role.to_owned(),
                    origin: self.emacs_origin(catalog, catalog.variable_source(name)),
                    doc: variable.doc.clone(),
                    feature: None,
                    source: "emacs",
                    kind: None,
                })
            }
            Space::Feature => {
                let path = catalog.library(name)?;
                Some(Info {
                    usage: None,
                    role: "Feature".into(),
                    origin: self.emacs_origin(catalog, Source::Lisp(path.to_owned())),
                    doc: None,
                    feature: None,
                    source: "emacs",
                    kind: None,
                })
            }
            _ => None,
        }
    }

    fn required_libraries(&self, view: View<'_>) -> Vec<Arc<LibrarySummary>> {
        let Some(catalog) = self.catalog else {
            return Vec::new();
        };
        let seeds = view.analysis.referenced_libraries();
        catalog.required_libraries(&seeds)
    }

    fn find_library_definition<'s>(
        libraries: &'s [Arc<LibrarySummary>],
        name: &str,
        space: Space,
        declaration: bool,
    ) -> Option<(&'s LibrarySummary, &'s LibraryDefinition)> {
        for library in libraries {
            if let Some(definition) = library.definitions.iter().find(|definition| {
                definition.name == name
                    && definition.space == space
                    && definition.declaration == declaration
            }) {
                return Some((library.as_ref(), definition));
            }
        }
        None
    }

    /// An `autoload` form in a loaded library binds the function, unlike
    /// `declare-function`.
    fn find_library_autoload<'s>(
        libraries: &'s [Arc<LibrarySummary>],
        name: &str,
        space: Space,
    ) -> Option<(&'s LibrarySummary, &'s LibraryDefinition)> {
        libraries.iter().find_map(|library| {
            library
                .definitions
                .iter()
                .find(|definition| {
                    definition.name == name
                        && definition.space == space
                        && definition.declaration
                        && definition.kind == "autoload"
                })
                .map(|definition| (library.as_ref(), definition))
        })
    }

    fn library_info(
        &self,
        catalog: &Catalog,
        library: &LibrarySummary,
        definition: &LibraryDefinition,
    ) -> Info {
        let origin = self.emacs_origin(catalog, Source::Lisp(library.path.clone()));
        Info {
            usage: definition.usage.clone(),
            role: role_text(&definition.kind, definition.space),
            origin,
            doc: definition.doc.clone(),
            feature: None,
            source: "emacs",
            kind: (definition.space == Space::Function)
                .then(|| kind_from_kind_name(&definition.kind)),
        }
    }

    pub fn info(&self, here: Option<View<'a>>, name: &str, space: Space) -> Option<Info> {
        let open_views = self.open_views();
        let open_paths = self.open_paths();
        match self.find_definition(here, name, space, &open_views, &open_paths) {
            Some(FoundDefinition::Open(view, definition, local)) => {
                Some(self.definition_info(view, definition, local))
            }
            Some(FoundDefinition::Indexed(file, definition)) => {
                Some(self.indexed_definition_info(file, definition))
            }
            None => self.catalog_info(name, space).or_else(|| {
                let catalog = self.catalog?;
                let view = here?;
                let libraries = self.required_libraries(view);
                let (library, definition) =
                    Self::find_library_definition(&libraries, name, space, false)?;
                Some(self.library_info(catalog, library, definition))
            }),
        }
    }

    pub(crate) fn is_special_variable(
        &self,
        here: View<'_>,
        name: &str,
        open_views: &[View<'a>],
        open_paths: &HashSet<PathBuf>,
        libraries: &mut Option<Vec<Arc<LibrarySummary>>>,
    ) -> bool {
        if self
            .catalog
            .and_then(|catalog| catalog.variable(name))
            .is_some_and(|variable| variable.special)
            || open_views.iter().any(|view| {
                view.analysis
                    .definitions
                    .iter()
                    .any(|def| def.space == Space::Value && def.name == name)
            })
            || self
                .closed_files_defining(name, open_paths)
                .iter()
                .any(|file| {
                    file.definitions
                        .iter()
                        .any(|def| def.space == Space::Value && def.name == name)
                })
        {
            return true;
        }
        let Some(catalog) = self.catalog else {
            return false;
        };
        let loaded = libraries.get_or_insert_with(|| {
            catalog.required_libraries(&here.analysis.referenced_libraries())
        });
        loaded.iter().any(|library| {
            library
                .definitions
                .iter()
                .any(|def| def.space == Space::Value && def.name == name)
        })
    }

    pub(crate) fn diagnostic_symbol<'s>(
        &'s self,
        here: View<'a>,
        name: &str,
        space: Space,
        open_views: &[View<'a>],
        open_paths: &HashSet<PathBuf>,
        libraries: &mut Option<Vec<Arc<LibrarySummary>>>,
    ) -> Option<DiagnosticSymbol<'s>>
    where
        'a: 's,
    {
        match self.find_definition(Some(here), name, space, open_views, open_paths) {
            Some(FoundDefinition::Open(view, definition, local)) => {
                let usage = (space == Space::Function
                    && kind_from_definition(definition) == Kind::Function)
                    .then(|| definition_details(view, definition).0)
                    .flatten()
                    .map(Cow::Owned);
                return Some(DiagnosticSymbol {
                    feature: (!local).then(|| provided_feature(view)).flatten(),
                    usage,
                });
            }
            Some(FoundDefinition::Indexed(file, definition)) => {
                let usage = (space == Space::Function
                    && kind_from_kind_name(&definition.kind) == Kind::Function)
                    .then(|| definition.usage.as_deref().map(Cow::Borrowed))
                    .flatten();
                return Some(DiagnosticSymbol {
                    feature: file.provided_feature(),
                    usage,
                });
            }
            None => {}
        }
        let catalog = self.catalog?;
        match space {
            Space::Function => {
                if let Some(function) = catalog.function(name) {
                    let usage = if matches!(catalog.kind(name), Some(Kind::Function | Kind::Subr)) {
                        function.usage.as_deref().map(Cow::Borrowed)
                    } else {
                        None
                    };
                    return Some(DiagnosticSymbol {
                        feature: None,
                        usage,
                    });
                }
            }
            Space::Value => {
                if catalog.variable(name).is_some() {
                    return Some(DiagnosticSymbol {
                        feature: None,
                        usage: None,
                    });
                }
            }
            _ => return None,
        }
        let loaded = libraries.get_or_insert_with(|| {
            catalog.required_libraries(&here.analysis.referenced_libraries())
        });
        let (_, definition) = Self::find_library_definition(loaded, name, space, false)
            .or_else(|| Self::find_library_autoload(loaded, name, space))?;
        let usage = (space == Space::Function
            && kind_from_kind_name(&definition.kind) == Kind::Function)
            .then(|| definition.usage.clone().map(Cow::Owned))
            .flatten();
        Some(DiagnosticSymbol {
            feature: None,
            usage,
        })
    }

    fn render(&self, info: &Info, name: &str, markdown: bool) -> String {
        let mut out = String::new();
        let title = info.usage.clone().unwrap_or_else(|| name.to_owned());
        let summary = match &info.origin {
            Some(origin) => format!("{}, {origin}", info.role),
            None => info.role.clone(),
        };
        if markdown {
            out.push_str(&format!("```elisp\n{title}\n```\n\n"));
            let summary = summary.replace('*', "\\*");
            out.push_str(&format!("*{summary}*"));
        } else {
            out.push_str(&format!("{title}\n{summary}"));
        }
        if let Some(doc) = info.doc.as_deref().filter(|doc| !doc.trim().is_empty()) {
            out.push_str("\n\n");
            let body = doc_text(doc.trim_end(), markdown);
            if markdown {
                out.push_str(&body.replace('\n', "  \n"));
            } else {
                out.push_str(&body);
            }
        }
        out
    }

    pub fn hover(&self, uri: &str, position: Position) -> Value {
        let Some(loaded) = self.load_view(uri) else {
            return Value::Null;
        };
        let view = loaded.as_view();
        let lines = self.lines(view.text);
        let Some(offset) = lines.offset(position) else {
            return Value::Null;
        };
        let Some(target) = Self::target(view, offset) else {
            return Value::Null;
        };
        let markdown = self.supports("/textDocument/hover/contentFormat", "markdown");
        let info = if let Some(binder) = target.binder {
            let binder = &view.analysis.binders[binder];
            Some(Info {
                role: if binder.space == Space::Function {
                    "Local function".into()
                } else if binder.dynamic {
                    "Dynamically bound variable".into()
                } else {
                    "Local variable".into()
                },
                origin: Some(format!(
                    "bound at line {}",
                    line_of(view.text, binder.start)
                )),
                ..Info::default()
            })
        } else if target.role == Role::Quoted {
            self.info(Some(view), &target.name, Space::Function)
                .or_else(|| self.info(Some(view), &target.name, Space::Value))
        } else {
            self.info(Some(view), &target.name, target.space)
        };
        let Some(info) = info else {
            return Value::Null;
        };
        json!({
            "contents": markup(markdown, self.render(&info, &target.name, markdown)),
            "range": lines.range(target.start, target.end),
        })
    }

    fn library_locations(
        &self,
        catalog: &Catalog,
        path: &Path,
        name: &str,
        space: Space,
    ) -> Option<Value> {
        let cache = self.cache?;
        let summary = catalog.library_summary_at(path)?;
        let source = summary.source_path.as_deref()?;
        let openable = catalog.openable(source, cache).ok()?;
        let uri = url::Url::from_file_path(&openable).ok()?.to_string();
        let found: Vec<&LibraryDefinition> = summary
            .definitions
            .iter()
            .filter(|definition| definition.name == name && definition.space == space)
            .collect();
        let best: Vec<&LibraryDefinition> = found
            .iter()
            .copied()
            .filter(|definition| !definition.declaration)
            .collect();
        let chosen = if best.is_empty() { found } else { best };
        if chosen.is_empty() {
            return Some(json!([{
                "uri": uri,
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}
            }]));
        }
        Some(Value::Array(
            chosen
                .into_iter()
                .map(|definition| {
                    json!({
                        "uri": uri,
                        "range": definition.selection_range.to_lsp(self.encoding),
                    })
                })
                .collect(),
        ))
    }

    fn emacs_location(&self, here: Option<View<'_>>, name: &str, space: Space) -> Option<Value> {
        let catalog = self.catalog?;
        let source = match space {
            Space::Function => catalog.function_source(name),
            Space::Value => catalog.variable_source(name),
            Space::Feature => catalog
                .library(name)
                .map_or(Source::Unknown, |path| Source::Lisp(path.to_owned())),
            _ => Source::Unknown,
        };
        match source {
            Source::Lisp(path) => self.library_locations(catalog, &path, name, space),
            Source::C {
                path: Some(path), ..
            } => {
                let text = String::from_utf8_lossy(&fs::read(&path).ok()?).into_owned();
                let (start, end) = catalog::c_definition(&text, name, space == Space::Value)?;
                let lines = self.lines(&text);
                let uri = url::Url::from_file_path(&path).ok()?.to_string();
                Some(json!([{"uri": uri, "range": lines.range(start, end)}]))
            }
            Source::C { path: None, .. } => Some(json!([])),
            Source::Unknown => {
                let view = here?;
                let libraries = self.required_libraries(view);
                let (library, _) = Self::find_library_definition(&libraries, name, space, false)?;
                self.library_locations(catalog, &library.path, name, space)
            }
        }
    }

    pub fn definition(&self, uri: &str, position: Position, declaration: bool) -> Value {
        let Some(loaded) = self.load_view(uri) else {
            return Value::Null;
        };
        let view = loaded.as_view();
        let lines = self.lines(view.text);
        let Some(offset) = lines.offset(position) else {
            return Value::Null;
        };
        let Some(target) = Self::target(view, offset) else {
            return Value::Null;
        };
        if target.binder.is_some() || target.role == Role::Quoted {
            return navigation::definition(uri, &lines, view.analysis, position, declaration);
        }
        let open_views = self.open_views();
        let open_paths = self.open_paths();
        let closed = self.closed_files_defining(&target.name, &open_paths);
        let collect = |wanted: bool, here: bool| -> Vec<Value> {
            let mut out = Vec::new();
            if here {
                for definition in &view.analysis.definitions {
                    if definition.name == target.name
                        && definition.space == target.space
                        && definition.declaration == wanted
                    {
                        out.push(json!({
                            "uri": view.uri,
                            "range": lines.range(definition.selection.0, definition.selection.1),
                        }));
                    }
                }
                return out;
            }
            for other in &open_views {
                if other.uri == view.uri {
                    continue;
                }
                let other_lines = self.lines(other.text);
                for definition in &other.analysis.definitions {
                    if definition.name == target.name
                        && definition.space == target.space
                        && definition.declaration == wanted
                    {
                        out.push(json!({
                            "uri": other.uri,
                            "range": other_lines.range(definition.selection.0, definition.selection.1),
                        }));
                    }
                }
            }
            for file in &closed {
                if file.uri == view.uri
                    || file.path.extension().and_then(|ext| ext.to_str()) == Some("elc")
                {
                    continue;
                }
                for definition in &file.definitions {
                    if definition.name == target.name
                        && definition.space == target.space
                        && definition.declaration == wanted
                    {
                        out.push(json!({
                            "uri": file.uri,
                            "range": definition.selection_range.to_lsp(self.encoding),
                        }));
                    }
                }
            }
            out
        };
        let mut fallback = Value::Null;
        for wanted in [declaration, !declaration] {
            for here in [true, false] {
                let found = collect(wanted, here);
                if !found.is_empty() {
                    return Value::Array(found);
                }
            }
            if !wanted
                && let Some(found) = self.emacs_location(Some(view), &target.name, target.space)
            {
                if found.as_array().is_some_and(|list| !list.is_empty()) {
                    return found;
                }
                fallback = found;
            }
        }
        fallback
    }

    pub fn references(&self, uri: &str, position: Position, include: bool) -> Value {
        let Some(loaded) = self.load_view(uri) else {
            return json!([]);
        };
        let view = loaded.as_view();
        let lines = self.lines(view.text);
        let Some(offset) = lines.offset(position) else {
            return json!([]);
        };
        let Some(target) = Self::target(view, offset) else {
            return json!([]);
        };
        if target.binder.is_some() {
            return navigation::references(uri, &lines, view.analysis, position, include);
        }
        if target.role == Role::Quoted {
            return json!([]);
        }
        let mut out = Vec::new();
        let mut collect_view = |other: View<'_>| {
            let other_lines = self.lines(other.text);
            for occurrence in &other.analysis.occurrences {
                if occurrence.name == target.name
                    && occurrence.space == target.space
                    && occurrence.binder.is_none()
                    && occurrence.role != Role::Quoted
                    && (include
                        || !matches!(
                            occurrence.role,
                            Role::Definition | Role::Declaration | Role::Binding
                        ))
                {
                    out.push(json!({
                        "uri": other.uri,
                        "range": other_lines.range(occurrence.start, occurrence.end),
                    }));
                }
            }
        };
        collect_view(view);
        let mut others: Vec<(String, Option<View<'_>>, Option<&FileIndex>)> = Vec::new();
        for other in self.open_views() {
            if other.uri != view.uri {
                others.push((other.uri.to_owned(), Some(other), None));
            }
        }
        for file in self.closed_files() {
            if file.uri != view.uri {
                others.push((file.uri.clone(), None, Some(file)));
            }
        }
        others.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, open, closed) in others {
            if let Some(other) = open {
                collect_view(other);
            } else if let Some(file) = closed
                && let Ok(text) = fs::read_to_string(&file.path)
                && file.may_mention(&text, &target.name)
            {
                let tree = Tree::parse_str(&text);
                let analysis = analyze(&text, &tree);
                collect_view(View {
                    uri: &file.uri,
                    text: &text,
                    tree: &tree,
                    analysis: &analysis,
                });
            }
        }
        Value::Array(out)
    }

    pub fn workspace_symbols(&self, query: &str) -> Value {
        let query: Vec<char> = query.to_lowercase().chars().collect();
        let matches = |name: &str| {
            let mut wanted = query.iter().peekable();
            for c in name.to_lowercase().chars() {
                if wanted.peek() == Some(&&c) {
                    wanted.next();
                }
            }
            wanted.peek().is_none()
        };
        let mut out = Vec::new();
        for view in self.open_views() {
            let lines = self.lines(view.text);
            let container = file_label(view.uri);
            for definition in &view.analysis.definitions {
                if definition.declaration
                    || definition.name.is_empty()
                    || !matches(&definition.name)
                {
                    continue;
                }
                out.push(json!({
                    "name": definition.name,
                    "kind": navigation::symbol_kind(definition),
                    "location": {
                        "uri": view.uri,
                        "range": lines.range(definition.selection.0, definition.selection.1),
                    },
                    "containerName": container,
                }));
                if out.len() >= COMPLETION_LIMIT {
                    return Value::Array(out);
                }
            }
        }
        for file in self.closed_files() {
            let container = file_label(&file.uri);
            for definition in &file.definitions {
                if definition.declaration
                    || definition.name.is_empty()
                    || !matches(&definition.name)
                {
                    continue;
                }
                out.push(json!({
                    "name": definition.name,
                    "kind": navigation::symbol_kind_of(
                        &definition.name,
                        definition.space,
                        &definition.kind,
                        &definition.origin,
                    ),
                    "location": {
                        "uri": file.uri,
                        "range": definition.selection_range.to_lsp(self.encoding),
                    },
                    "containerName": container,
                }));
                if out.len() >= COMPLETION_LIMIT {
                    return Value::Array(out);
                }
            }
        }
        Value::Array(out)
    }

    fn enclosing_list<'f>(
        items: &'f [Form],
        offset: usize,
        text: &str,
        best: &mut Option<&'f [Form]>,
    ) {
        for form in items {
            let (start, end) = form.range();
            let unclosed = !text[..end].ends_with(')');
            let inside = start < offset && (offset < end || (offset == end && unclosed));
            if !inside {
                continue;
            }
            match form {
                Form::List { items, .. } => {
                    *best = Some(items);
                    Self::enclosing_list(items, offset, text, best);
                }
                Form::Vector { items, .. } => Self::enclosing_list(items, offset, text, best),
                Form::Prefixed {
                    prefix: Syntax::Quote,
                    ..
                } => {}
                Form::Prefixed {
                    inner: Some(inner), ..
                } => Self::enclosing_list(std::slice::from_ref(inner), offset, text, best),
                _ => {}
            }
        }
    }

    fn head_name(view: View, head: &Form) -> Option<String> {
        if !matches!(
            head,
            Form::Atom {
                kind: Syntax::Symbol,
                ..
            }
        ) {
            return None;
        }
        let (start, end) = head.range();
        if let Some(occurrence) = view
            .analysis
            .occurrences
            .iter()
            .find(|occurrence| occurrence.start == start)
        {
            return Some(occurrence.name.clone());
        }
        crate::analysis::symbol_name(&view.text[start..end], &view.analysis.shorthands)
            .map(|(name, _)| name)
    }

    fn keyword(view: View, form: &Form) -> Option<String> {
        match form {
            Form::Atom {
                kind: Syntax::Symbol,
                start,
                end,
            } if view.text[*start..*end].starts_with(':') => {
                Some(view.text[*start..*end].to_owned())
            }
            _ => None,
        }
    }

    fn signature_of(&self, view: View, name: &str) -> Option<(Signature, Info)> {
        let info = self.info(Some(view), name, Space::Function)?;
        let signature = signature::parse_usage(info.usage.as_deref()?)?;
        Some((signature, info))
    }

    fn units(&self, text: &str, byte: usize) -> usize {
        match self.encoding {
            Encoding::Utf8 => byte,
            Encoding::Utf16 => text[..byte].encode_utf16().count(),
            Encoding::Utf32 => text[..byte].chars().count(),
        }
    }

    pub fn signature_help(&self, uri: &str, position: Position) -> Value {
        let Some(loaded) = self.load_view(uri) else {
            return Value::Null;
        };
        let view = loaded.as_view();
        let lines = self.lines(view.text);
        let Some(offset) = lines.offset(position) else {
            return Value::Null;
        };
        let all = forms(view.tree);
        let mut best = None;
        Self::enclosing_list(&all, offset, view.text, &mut best);
        let Some(items) = best else {
            return Value::Null;
        };
        let Some(head) = items.first() else {
            return Value::Null;
        };
        if head.range().1 >= offset {
            return Value::Null;
        }
        let Some(name) = Self::head_name(view, head) else {
            return Value::Null;
        };
        if view
            .analysis
            .occurrences
            .iter()
            .any(|occurrence| occurrence.start == head.range().0 && occurrence.binder.is_some())
        {
            return Value::Null;
        }
        let Some((signature, info)) = self.signature_of(view, &name) else {
            return Value::Null;
        };
        let mut args = Vec::new();
        let mut current = None;
        for item in &items[1..] {
            let (start, end) = item.range();
            if end < offset || (end == offset && !matches!(item, Form::Atom { .. })) {
                args.push(Self::keyword(view, item));
            } else if start < offset {
                current = Self::keyword(view, item);
                break;
            } else {
                break;
            }
        }
        let active = signature::active_parameter(&signature, &args, current);
        let markdown = self.supports(
            "/textDocument/signatureHelp/signatureInformation/documentationFormat",
            "markdown",
        );
        let offsets = self.flag(
            "/textDocument/signatureHelp/signatureInformation/parameterInformation/labelOffsetSupport",
        );
        let parameters: Vec<Value> = signature
            .parameters
            .iter()
            .map(|parameter| {
                if offsets {
                    json!({"label": [
                        self.units(&signature.label, parameter.start),
                        self.units(&signature.label, parameter.end),
                    ]})
                } else {
                    json!({"label": parameter.label})
                }
            })
            .collect();
        let mut information = json!({
            "label": signature.label,
            "parameters": parameters,
        });
        if let Some(doc) = info.doc.as_deref().filter(|doc| !doc.trim().is_empty()) {
            information["documentation"] = markup(markdown, doc_text(doc.trim_end(), markdown));
        }
        let none_supported =
            self.flag("/textDocument/signatureHelp/signatureInformation/noActiveParameterSupport");
        let active_value = match active {
            Some(index) => json!(index),
            None if none_supported => Value::Null,
            None => json!(signature.parameters.len()),
        };
        information["activeParameter"] = active_value.clone();
        json!({
            "signatures": [information],
            "activeSignature": 0,
            "activeParameter": active_value,
        })
    }

    pub(crate) fn calls<'f>(items: &'f [Form], out: &mut Vec<&'f [Form]>) {
        for form in items {
            match form {
                Form::List { items, .. } => {
                    if !items.is_empty() {
                        out.push(items);
                    }
                    Self::calls(items, out);
                }
                Form::Vector { .. }
                | Form::Prefixed {
                    prefix: Syntax::Quote,
                    ..
                } => {}
                Form::Prefixed {
                    inner: Some(inner), ..
                } => Self::calls(std::slice::from_ref(inner), out),
                _ => {}
            }
        }
    }

    pub fn inlay_hints(&self, uri: &str, range: (usize, usize)) -> Value {
        let Some(loaded) = self.load_view(uri) else {
            return json!([]);
        };
        let view = loaded.as_view();
        let lines = self.lines(view.text);
        let all = forms(view.tree);
        let mut calls = Vec::new();
        Self::calls(&all, &mut calls);
        let mut signatures: HashMap<String, Option<Signature>> = HashMap::new();
        let mut out = Vec::new();
        for items in calls {
            let head = &items[0];
            let (head_start, _) = head.range();
            let Some((call_start, _)) = items.last().map(Form::range) else {
                continue;
            };
            if call_start < range.0 || head_start > range.1 {
                continue;
            }
            let is_call = view.analysis.occurrences.iter().any(|occurrence| {
                occurrence.start == head_start
                    && occurrence.space == Space::Function
                    && occurrence.role == Role::Reference
                    && occurrence.binder.is_none()
            });
            if !is_call {
                continue;
            }
            let Some(name) = Self::head_name(view, head) else {
                continue;
            };
            let signature = signatures
                .entry(name.clone())
                .or_insert_with(|| {
                    self.signature_of(view, &name)
                        .filter(|(_, info)| matches!(info.kind, Some(Kind::Function | Kind::Subr)))
                        .map(|(signature, _)| signature)
                })
                .clone();
            let Some(signature) = signature else {
                continue;
            };
            let mut args = Vec::new();
            let mut rest_labelled = false;
            for item in &items[1..] {
                let keyword = Self::keyword(view, item);
                let index = signature::active_parameter(&signature, &args, keyword.clone());
                args.push(keyword);
                let Some(index) = index else { break };
                let parameter = &signature.parameters[index];
                if matches!(parameter.param, signature::Param::Key { .. }) {
                    continue;
                }
                if matches!(parameter.param, signature::Param::Rest) {
                    if rest_labelled {
                        continue;
                    }
                    rest_labelled = true;
                }
                let label = parameter
                    .label
                    .trim_start_matches(['(', '['])
                    .split([' ', ')', ']'])
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches("...")
                    .to_lowercase();
                if label.is_empty() {
                    continue;
                }
                let (start, end) = item.range();
                if start < range.0 || start > range.1 {
                    continue;
                }
                if view.text[start..end].eq_ignore_ascii_case(&label) {
                    continue;
                }
                out.push((
                    start,
                    json!({
                        "position": lines.position(start),
                        "label": format!("{label}:"),
                        "kind": 2,
                        "paddingRight": true,
                        "data": {"uri": view.uri, "function": name, "parameter": index},
                    }),
                ));
            }
        }
        out.sort_by_key(|(start, _)| *start);
        Value::Array(out.into_iter().map(|(_, hint)| hint).collect())
    }

    pub fn resolve_inlay_hint(&self, mut hint: Value) -> Value {
        let tooltip = self.supports(
            "/textDocument/inlayHint/resolveSupport/properties",
            "tooltip",
        );
        if !tooltip {
            return hint;
        }
        let uri = hint
            .pointer("/data/uri")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let function = hint
            .pointer("/data/function")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let (Some(uri), Some(function)) = (uri, function) else {
            return hint;
        };
        let Some(loaded) = self.load_view(&uri) else {
            return hint;
        };
        let view = loaded.as_view();
        if let Some((signature, info)) = self.signature_of(view, &function) {
            let first = info
                .doc
                .as_deref()
                .and_then(|doc| doc.lines().next())
                .map(|line| doc_text(line, false))
                .unwrap_or_default();
            let text = if first.is_empty() {
                signature.label
            } else {
                format!("{}\n{first}", signature.label)
            };
            hint["tooltip"] = json!(text);
        }
        hint
    }

    fn workspace_kinds(&self) -> HashMap<String, Kind> {
        let mut out = HashMap::new();
        for view in self.open_views() {
            for definition in &view.analysis.definitions {
                if definition.space == Space::Function && !definition.declaration {
                    out.entry(definition.name.clone())
                        .or_insert_with(|| kind_from_definition(definition));
                }
            }
        }
        for file in self.closed_files() {
            for definition in &file.definitions {
                if definition.space == Space::Function && !definition.declaration {
                    out.entry(definition.name.clone())
                        .or_insert_with(|| kind_from_kind_name(&definition.kind));
                }
            }
        }
        out
    }

    pub fn semantic_tokens(&self, uri: &str, range: Option<(usize, usize)>) -> Option<Vec<u32>> {
        let loaded = self.load_view(uri)?;
        let view = loaded.as_view();
        let lines = self.lines(view.text);
        let libraries = self.required_libraries(view);
        let mut library_kinds = HashMap::new();
        let mut library_variables = HashSet::new();
        for library in &libraries {
            for definition in &library.definitions {
                if definition.declaration {
                    continue;
                }
                match definition.space {
                    Space::Function => {
                        library_kinds
                            .entry(definition.name.clone())
                            .or_insert_with(|| kind_from_kind_name(&definition.kind));
                    }
                    Space::Value => {
                        library_variables.insert(definition.name.clone());
                    }
                    _ => {}
                }
            }
        }
        let env = SemanticEnv {
            catalog: self.catalog,
            workspace: self.workspace_kinds(),
            library_kinds,
            library_variables,
        };
        let tokens = semantic::roles(view.text, view.analysis, &env);
        let mut data = Vec::new();
        let (mut previous_line, mut previous_start) = (0u64, 0u64);
        for token in tokens {
            if let Some((start, end)) = range
                && (token.end <= start || token.start >= end)
            {
                continue;
            }
            let (line, character) = lines.point(token.start);
            let (end_line, end_character) = lines.point(token.end);
            if line != end_line || end_character <= character {
                continue;
            }
            let line = line as u64;
            let delta_line = line - previous_line;
            let delta_start = if delta_line == 0 {
                character - previous_start
            } else {
                character
            };
            let (kind, modifiers) = semantic::lsp_type(&token, &env);
            data.extend([
                delta_line as u32,
                delta_start as u32,
                (end_character - character) as u32,
                kind,
                modifiers,
            ]);
            previous_line = line;
            previous_start = character;
        }
        Some(data)
    }

    fn visible_binders(view: View, offset: usize) -> Vec<(String, Space)> {
        let mut seen = HashSet::new();
        view.analysis
            .binders
            .iter()
            .filter(|binder| binder.scope.0 <= offset && offset <= binder.scope.1)
            .rev()
            .filter(|binder| seen.insert((binder.name.clone(), binder.space)))
            .map(|binder| (binder.name.clone(), binder.space))
            .collect()
    }

    pub fn completion(&self, uri: &str, position: Position) -> Value {
        let Some(loaded) = self.load_view(uri) else {
            return json!({"isIncomplete": false, "items": []});
        };
        let view = loaded.as_view();
        let lines = self.lines(view.text);
        let Some(offset) = lines.offset(position) else {
            return json!({"isIncomplete": false, "items": []});
        };
        if in_text(&view.tree.root, 0, offset, view.text) {
            return json!({"isIncomplete": false, "items": []});
        }
        let before = &view.text[..offset];
        let prefix_start = before
            .char_indices()
            .rev()
            .take_while(|(_, c)| symbol_char(*c))
            .last()
            .map_or(offset, |(index, _)| index);
        let prefix_start = if before[prefix_start..].starts_with('_') {
            before[..prefix_start]
                .strip_suffix('#')
                .map_or(prefix_start, str::len)
        } else {
            prefix_start
        };
        let prefix = &view.text[prefix_start..offset];
        let preceding = view.text[..prefix_start].chars().next_back();
        let quoted_function = view.text[..prefix_start].ends_with("#'");
        let context = if quoted_function {
            "function"
        } else if preceding == Some('\'') {
            let all = forms(view.tree);
            let mut best = None;
            Self::enclosing_list(&all, prefix_start, view.text, &mut best);
            let feature = best
                .and_then(|items| items.first())
                .and_then(|head| Self::head_name(view, head))
                .is_some_and(|head| FEATURE_HEADS.contains(&head.as_str()));
            if feature { "feature" } else { "quoted" }
        } else if prefix.starts_with(':') {
            "keyword"
        } else if preceding == Some('(') {
            "function"
        } else {
            "variable"
        };
        struct Candidate {
            name: String,
            filter: Option<String>,
            kind: u32,
            rank: u32,
            space: &'static str,
            source: &'static str,
        }
        let shorthands: &[(String, String)] = if context == "keyword" {
            &[]
        } else {
            &view.analysis.shorthands
        };
        let mut items: BTreeMap<String, Candidate> = BTreeMap::new();
        let mut add =
            |name: &str, kind: u32, rank: u32, space: &'static str, source: &'static str| {
                if let Some((label, filter)) = completion_surface(name, prefix, shorthands) {
                    items.entry(label).or_insert_with(|| Candidate {
                        name: name.to_owned(),
                        filter,
                        kind,
                        rank,
                        space,
                        source,
                    });
                }
            };
        let wants_functions = matches!(context, "function" | "quoted");
        let wants_variables = matches!(context, "variable" | "quoted");
        for (name, space) in Self::visible_binders(view, prefix_start) {
            match space {
                Space::Function if wants_functions => add(&name, 3, 0, "function", "local"),
                Space::Value if wants_variables => add(&name, 6, 0, "variable", "local"),
                _ => {}
            }
        }
        for other in self.open_views() {
            let source_rank = if other.uri == view.uri { 1 } else { 2 };
            let source = if other.uri == view.uri {
                "document"
            } else {
                "workspace"
            };
            for definition in &other.analysis.definitions {
                match definition.space {
                    Space::Function if wants_functions => {
                        add(&definition.name, 3, source_rank, "function", source)
                    }
                    Space::Value if wants_variables => {
                        let kind = if definition.kind == "defconst" { 21 } else { 6 };
                        add(&definition.name, kind, source_rank, "variable", source)
                    }
                    Space::Feature if context == "feature" => {
                        add(&definition.name, 9, source_rank, "feature", source)
                    }
                    _ => {}
                }
            }
            if context == "keyword" && other.uri == view.uri {
                for &(start, end) in &other.analysis.constants {
                    add(&other.text[start..end], 14, 1, "keyword", "document");
                }
            }
        }
        if context == "keyword" && self.documents.get(view.uri).is_none() {
            for &(start, end) in &view.analysis.constants {
                add(&view.text[start..end], 14, 1, "keyword", "document");
            }
        }
        for file in self.closed_files() {
            let source_rank = if file.uri == view.uri { 1 } else { 2 };
            let source = if file.uri == view.uri {
                "document"
            } else {
                "workspace"
            };
            for definition in &file.definitions {
                match definition.space {
                    Space::Function if wants_functions => {
                        add(&definition.name, 3, source_rank, "function", source)
                    }
                    Space::Value if wants_variables => {
                        let kind = if definition.kind == "defconst" { 21 } else { 6 };
                        add(&definition.name, kind, source_rank, "variable", source)
                    }
                    Space::Feature if context == "feature" => {
                        add(&definition.name, 9, source_rank, "feature", source)
                    }
                    _ => {}
                }
            }
        }
        if let Some(catalog) = self.catalog {
            for library in self.required_libraries(view) {
                for definition in &library.definitions {
                    if definition.declaration {
                        continue;
                    }
                    match definition.space {
                        Space::Function if wants_functions => {
                            add(&definition.name, 3, 3, "function", "emacs")
                        }
                        Space::Value if wants_variables => {
                            let kind = if definition.kind == "defconst" { 21 } else { 6 };
                            add(&definition.name, kind, 3, "variable", "emacs")
                        }
                        _ => {}
                    }
                }
            }
            if wants_functions {
                for function in &catalog.data.functions {
                    let kind = if function.kind == "special-form" {
                        14
                    } else {
                        3
                    };
                    add(&function.name, kind, 3, "function", "emacs");
                }
            }
            for variable in &catalog.data.variables {
                let keyword = variable.name.starts_with(':');
                if context == "keyword" && keyword {
                    add(&variable.name, 14, 3, "keyword", "emacs");
                } else if wants_variables && !keyword {
                    let kind = if variable.constant { 21 } else { 6 };
                    add(&variable.name, kind, 3, "variable", "emacs");
                }
            }
            if context == "feature" {
                for library in catalog.libraries() {
                    add(library, 9, 3, "feature", "emacs");
                }
                for feature in &catalog.data.features {
                    add(feature, 9, 3, "feature", "emacs");
                }
            }
        }
        let total = items.len();
        let edit_range = lines.range(prefix_start, offset);
        let defaults = self.supports(
            "/textDocument/completion/completionList/itemDefaults",
            "editRange",
        );
        let mut ordered: Vec<_> = items.into_iter().collect();
        ordered.sort_by(|a, b| {
            a.1.rank
                .cmp(&b.1.rank)
                .then(a.0.len().cmp(&b.0.len()))
                .then(a.0.cmp(&b.0))
        });
        let list: Vec<Value> = ordered
            .into_iter()
            .take(COMPLETION_LIMIT)
            .map(|(label, candidate)| {
                let mut item = json!({
                    "label": label,
                    "kind": candidate.kind,
                    "sortText": format!("{}{label}", candidate.rank),
                    "data": {
                        "uri": view.uri,
                        "name": candidate.name,
                        "space": candidate.space,
                        "source": candidate.source,
                    },
                });
                if let Some(filter) = candidate.filter {
                    item["filterText"] = json!(filter);
                }
                if !defaults {
                    item["textEdit"] = json!({"range": edit_range, "newText": label});
                }
                item
            })
            .collect();
        let mut result = json!({
            "isIncomplete": total > COMPLETION_LIMIT || prefix.is_empty(),
            "items": list,
        });
        if defaults {
            result["itemDefaults"] = json!({"editRange": edit_range});
        }
        result
    }

    pub(crate) fn unique_feature(
        &self,
        target: View<'_>,
        name: &str,
        space: Space,
        feature: &str,
        open_views: &[View<'_>],
        open_paths: &HashSet<PathBuf>,
    ) -> bool {
        if feature.is_empty()
            || !feature
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'))
        {
            return false;
        }
        enum Provider<'a> {
            Open(View<'a>),
            Indexed(&'a FileIndex),
        }
        let mut providers = Vec::new();
        for &view in open_views {
            if view.analysis.definitions.iter().any(|definition| {
                definition.name == name && definition.space == space && !definition.declaration
            }) {
                providers.push(Provider::Open(view));
            }
        }
        for file in self.closed_files_defining(name, open_paths) {
            if file.definitions.iter().any(|definition| {
                definition.name == name && definition.space == space && !definition.declaration
            }) {
                providers.push(Provider::Indexed(file));
            }
        }
        if providers.len() != 1 {
            return false;
        }
        let (provider_uri, matching_feature) = match providers.pop().expect("one provider") {
            Provider::Open(view) => {
                let mut features = view.analysis.definitions.iter().filter(|definition| {
                    definition.space == Space::Feature && !definition.declaration
                });
                let ok = features.next().is_some_and(|found| found.name == feature)
                    && features.next().is_none();
                (view.uri, ok)
            }
            Provider::Indexed(file) => {
                let mut features = file.definitions.iter().filter(|definition| {
                    definition.space == Space::Feature && !definition.declaration
                });
                let ok = features.next().is_some_and(|found| found.name == feature)
                    && features.next().is_none();
                (file.uri.as_str(), ok)
            }
        };
        if !matching_feature
            || self
                .catalog
                .is_some_and(|catalog| catalog.library(feature).is_some())
        {
            return false;
        }
        let to_path = |uri: &str| {
            url::Url::parse(uri)
                .ok()?
                .to_file_path()
                .ok()?
                .canonicalize()
                .ok()
        };
        let Some(provider_path) = to_path(provider_uri) else {
            return false;
        };
        let Some(target_path) = to_path(target.uri).or_else(|| {
            let path = url::Url::parse(target.uri).ok()?.to_file_path().ok()?;
            Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?))
        }) else {
            return false;
        };
        self.workspace.is_some_and(|workspace| {
            workspace
                .environments
                .iter()
                .filter(|env| target_path.starts_with(&env.root))
                .max_by_key(|env| env.root.components().count())
                .and_then(|env| {
                    env.load_paths.iter().find_map(|entry| {
                        [".elc", ".el", ".el.gz"].iter().find_map(|suffix| {
                            entry
                                .path
                                .join(format!("{feature}{suffix}"))
                                .canonicalize()
                                .ok()
                        })
                    })
                })
                .as_ref()
                == Some(&provider_path)
        })
    }

    pub(crate) fn require_edit(&self, view: View, feature: &str) -> Option<Value> {
        if feature.is_empty()
            || !feature
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'))
        {
            return None;
        }
        let newline = if view.text.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let lines = self.lines(view.text);
        let top = forms(view.tree);
        let is_require = |form: &Form| {
            form.items()
                .and_then(|items| items.first())
                .is_some_and(|head| atom_text(head, view.text) == "require")
        };
        let (offset, text) = if let Some(last) = top.iter().rev().find(|form| is_require(form)) {
            (last.range().1, format!("{newline}(require '{feature})"))
        } else if let Some(first) = top.first() {
            (
                first.range().0,
                format!("(require '{feature}){newline}{newline}"),
            )
        } else {
            (
                view.text.len(),
                format!("{newline}(require '{feature}){newline}"),
            )
        };
        Some(json!({"range": lines.range(offset, offset), "newText": text}))
    }

    pub fn resolve_completion(&self, mut item: Value, additional_edits: bool) -> Value {
        let Some(data) = item.get("data").cloned() else {
            return item;
        };
        let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_owned);
        let (Some(uri), Some(name), Some(space)) = (text("uri"), text("name"), text("space"))
        else {
            return item;
        };
        let source = text("source").unwrap_or_default();
        let Some(loaded) = self.load_view(&uri) else {
            return item;
        };
        let view = loaded.as_view();
        let space = match space.as_str() {
            "function" => Space::Function,
            "feature" => Space::Feature,
            _ => Space::Value,
        };
        let markdown = self.supports(
            "/textDocument/completion/completionItem/documentationFormat",
            "markdown",
        );
        if source == "local" {
            item["detail"] = json!(if space == Space::Function {
                "Local function"
            } else {
                "Local variable"
            });
            return item;
        }
        let Some(info) = self.info(Some(view), &name, space) else {
            return item;
        };
        item["detail"] = json!(info.usage.clone().unwrap_or_else(|| info.role.clone()));
        item["documentation"] = markup(markdown, self.render(&info, &name, markdown));
        if additional_edits
            && view.tree.errors() == 0
            && info.source == "workspace"
            && let Some(feature) = &info.feature
            && !workspace::requires(view.analysis).any(|required| required == feature)
            && !view
                .analysis
                .definitions
                .iter()
                .any(|definition| definition.space == Space::Feature && &definition.name == feature)
        {
            let open_views = self.open_views();
            let open_paths = self.open_paths();
            if self.unique_feature(view, &name, space, feature, &open_views, &open_paths)
                && let Some(edit) = self.require_edit(view, feature)
            {
                item["additionalTextEdits"] = json!([edit]);
            }
        }
        item
    }
}

struct SemanticEnv<'a> {
    catalog: Option<&'a Catalog>,
    workspace: HashMap<String, Kind>,
    library_kinds: HashMap<String, Kind>,
    library_variables: HashSet<String>,
}

impl semantic::Environment for SemanticEnv<'_> {
    fn kind(&self, name: &str) -> Option<Kind> {
        self.workspace
            .get(name)
            .copied()
            .or_else(|| self.catalog?.kind(name))
            .or_else(|| self.library_kinds.get(name).copied())
    }

    fn special(&self, name: &str) -> bool {
        self.catalog
            .and_then(|catalog| catalog.variable(name))
            .is_some_and(|variable| variable.special)
            || self.library_variables.contains(name)
    }

    fn knows_everything(&self) -> bool {
        self.catalog.is_some()
    }

    fn builtin(&self, name: &str, space: Space) -> bool {
        let Some(catalog) = self.catalog else {
            return false;
        };
        match space {
            Space::Function => {
                !self.workspace.contains_key(name)
                    && (catalog.function(name).is_some() || self.library_kinds.contains_key(name))
            }
            Space::Value => {
                catalog.variable(name).is_some() || self.library_variables.contains(name)
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docstrings_become_markdown() {
        let doc = "Return `car' of LIST.\nSee \\\\[describe-function] and *x*.";
        assert_eq!(
            doc_text(doc, true),
            "Return `car` of LIST.\nSee `M-x describe-function` and \\*x\\*."
        );
        assert_eq!(
            doc_text(doc, false),
            "Return car of LIST.\nSee M-x describe-function and *x*."
        );
    }

    #[test]
    fn detects_comments_and_strings() {
        let text = "(foo \"ab\" bar) ; note\n(baz \"open";
        let tree = Tree::parse_str(text);
        let inside = |needle: &str, delta: usize| {
            in_text(&tree.root, 0, text.find(needle).unwrap() + delta, text)
        };
        assert!(inside("ab", 1));
        assert!(!inside(" bar", 0));
        assert!(!inside("bar", 2));
        assert!(inside("note", 4));
        assert!(inside("open", 4));
        assert!(!inside("baz", 2));
    }

    #[test]
    fn usage_is_rendered_from_arglists() {
        let text = "(cl-defun demo (a &optional b &key (test #'eq)) \"Doc.\" a)";
        let tree = Tree::parse_str(text);
        let all = forms(&tree);
        let Form::List { items, .. } = &all[0] else {
            panic!()
        };
        assert_eq!(
            usage_from_arglist("demo", &items[2], text).unwrap(),
            "(demo A &optional B &key (TEST #'eq))"
        );
    }

    #[test]
    fn visible_binders_respect_closed_let_and_condition_case_protected_body() {
        let text = ";;; -*- lexical-binding: t -*-\n\
                    (defun demo ()\n\
                      (let ((dead-var 1)) dead-var)\n\
                      (condition-case err-var\n\
                          (progn )\n\
                        (error err-var)))\n";
        let tree = Tree::parse_str(text);
        let analysis = crate::analysis::analyze(text, &tree);
        let view = View {
            uri: "file:///demo.el",
            text,
            tree: &tree,
            analysis: &analysis,
        };
        let inside_let = text.find("dead-var)").unwrap();
        let after_let = text.find("(condition-case").unwrap();
        let protected_body = text.find("(progn ").unwrap() + "(progn ".len();
        let handler_body = text.rfind("err-var").unwrap();

        assert!(
            World::visible_binders(view, inside_let)
                .iter()
                .any(|(name, _)| name == "dead-var")
        );
        assert!(
            World::visible_binders(view, after_let)
                .iter()
                .all(|(name, _)| name != "dead-var")
        );
        assert!(
            World::visible_binders(view, protected_body)
                .iter()
                .all(|(name, _)| name != "err-var")
        );
        assert!(
            World::visible_binders(view, handler_body)
                .iter()
                .any(|(name, _)| name == "err-var")
        );
    }

    #[test]
    fn completion_inserts_text_that_the_shorthands_read_back_as_the_symbol() {
        let shorthands = [
            ("d-".to_owned(), "demo-".to_owned()),
            ("de".to_owned(), "other-".to_owned()),
        ];
        let surface = |name: &str, prefix: &str| completion_surface(name, prefix, &shorthands);
        let plain = |text: &str| Some((text.to_owned(), None));
        assert_eq!(surface("demo-run", ""), plain("d-run"));
        assert_eq!(surface("demo-run", "d-r"), plain("d-run"));
        assert_eq!(
            surface("demo-run", "demo-"),
            Some(("#_demo-run".to_owned(), Some("demo-run".to_owned())))
        );
        assert_eq!(
            surface("defun", "def"),
            Some(("#_defun".to_owned(), Some("defun".to_owned())))
        );
        assert_eq!(surface("demo-run", "#_dem"), plain("#_demo-run"));
        assert_eq!(surface("other-x", "de"), plain("dex"));
        assert_eq!(surface("other-x", "oth"), plain("other-x"));
        assert_eq!(surface("car", "c"), plain("car"));
        assert_eq!(surface("car", "d"), None);
        for (name, prefix) in [("demo-run", "demo-"), ("other-x", ""), ("defun", "")] {
            let (text, _) = surface(name, prefix).unwrap();
            assert_eq!(symbol_name(&text, &shorthands).unwrap().0, name);
        }
        assert_eq!(completion_surface("car", "c", &[]), plain("car"));

        let text = "(defun demo-run () 1)\n(defun defx () 2)\n(d-)\n(def)\n(#_de)\n\
                    ;; Local Variables:\n\
                    ;; read-symbol-shorthands: ((\"d-\" . \"demo-\") (\"def\" . \"demo-f\"))\n\
                    ;; End:\n";
        let text = text.replace("defun defx", "defun #_defx");
        let text = text.replace("(defun", "(#_defun");
        let mut documents = Documents::default();
        let uri = "file:///shorthand-completion.el";
        documents.insert(uri.to_owned(), 1, text);
        let world = World {
            documents: &documents,
            workspace: None,
            catalog: None,
            cache: None,
            encoding: Encoding::Utf16,
            client: &Value::Null,
        };
        let complete = |line: u32, character: u32| {
            let position = serde_json::from_value(json!({"line": line, "character": character}));
            world.completion(uri, position.unwrap())["items"].clone()
        };
        let short = complete(2, 3);
        assert_eq!(short[0]["label"], "d-run");
        assert_eq!(short[0]["textEdit"]["newText"], "d-run");
        assert_eq!(short[0]["data"]["name"], "demo-run");
        assert!(short[0].get("filterText").is_none());
        let resolved = world.resolve_completion(short[0].clone(), false);
        assert_eq!(resolved["detail"], "(demo-run)");
        let collision = complete(3, 4);
        assert_eq!(collision.as_array().unwrap().len(), 1);
        assert_eq!(collision[0]["label"], "#_defx");
        assert_eq!(collision[0]["filterText"], "defx");
        assert_eq!(collision[0]["data"]["name"], "defx");
        let literal = complete(4, 5);
        let labels: Vec<_> = literal
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["label"].as_str().unwrap())
            .collect();
        assert_eq!(labels, ["#_defx", "#_demo-run"]);
        assert_eq!(literal[0]["textEdit"]["range"]["start"]["character"], 1);
    }

    #[test]
    fn positional_keyword_literals_receive_inlay_hints_and_shorthand_heads_resolve() {
        let text = ";;; -*- lexical-binding: t -*-\n\
                    (defun my-plist-get (plist prop) (list plist prop))\n\
                    (cl-defun my-key-fn (x &key mode) (list x mode))\n\
                    (defun d-caller (xs)\n\
                      (d-plist-get xs :target)\n\
                      (my-key-fn xs :mode :fast))\n\
                    ;; Local Variables:\n\
                    ;; read-symbol-shorthands: ((\"d-\" . \"my-\"))\n\
                    ;; End:\n";
        let mut docs = crate::document::Documents::default();
        let uri = "file:///demo.el";
        docs.open(json!({
            "textDocument": {"uri": uri, "languageId": "emacs-lisp", "version": 1, "text": text}
        }));
        let world = World {
            documents: &docs,
            workspace: None,
            catalog: None,
            cache: None,
            encoding: Encoding::Utf16,
            client: &Value::Null,
        };
        let hints = world.inlay_hints(uri, (0, text.len()));
        let labels: Vec<&str> = hints
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|hint| hint["label"].as_str())
            .collect();
        assert_eq!(labels, vec!["plist:", "prop:", "x:"]);

        let call_offset = text.find("(d-plist-get").unwrap() + 2;
        let call_pos: Position =
            serde_json::from_value(world.lines(text).position(call_offset)).unwrap();
        let target = World::target(world.view(uri).unwrap(), call_offset).unwrap();
        assert_eq!(target.name, "my-plist-get");
        let hover = world.hover(uri, call_pos);
        assert!(
            hover["contents"]["value"]
                .as_str()
                .unwrap()
                .contains("(my-plist-get PLIST PROP)"),
            "{hover:?}"
        );
        let defs = world.definition(uri, call_pos, false);
        assert_eq!(defs[0]["range"]["start"]["line"], 1);
    }

    #[test]
    fn shorthands_and_inhibit_prefix_resolve_hover_definition_signature_and_semantic_tokens() {
        let text = ";;; -*- lexical-binding: t -*-\n\
                    (defun d-work (item) \"Expanded work.\" item)\n\
                    (defmacro #_d-work (raw) \"Literal macro.\" (list 'quote raw))\n\
                    (defmacro #_when-let (spec &rest body) \"Modeled macro.\" (cons 'progn body))\n\
                    (defun when-let (value) \"Custom shorthand fn.\" value)\n\
                    (defun d-entry (xs)\n\
                      (d-work xs)\n\
                      (#_d-work xs)\n\
                      (wl-let ((a xs)) a)\n\
                      (#_when-let ((b xs)) b)\n\
                      (when-let xs))\n\
                    ;; Local Variables:\n\
                    ;; read-symbol-shorthands: ((\"d-\" . \"my-\") (\"wl-\" . \"when-\") (\"when-\" . \"custom-when-\"))\n\
                    ;; End:\n";
        let mut docs = crate::document::Documents::default();
        let uri = "file:///shorthands.el";
        docs.open(json!({
            "textDocument": {"uri": uri, "languageId": "emacs-lisp", "version": 1, "text": text}
        }));
        let world = World {
            documents: &docs,
            workspace: None,
            catalog: None,
            cache: None,
            encoding: Encoding::Utf16,
            client: &Value::Null,
        };
        let lines = world.lines(text);
        let pos_at =
            |offset: usize| -> Position { serde_json::from_value(lines.position(offset)).unwrap() };

        // Shorthand call `(d-work xs)` -> `my-work` (line 1, function).
        let short_pos = pos_at(text.find("(d-work xs)").unwrap() + 2);
        let short_hover = world.hover(uri, short_pos);
        assert!(
            short_hover["contents"]["value"]
                .as_str()
                .unwrap()
                .contains("(my-work ITEM)"),
            "{short_hover:?}"
        );
        assert_eq!(
            world.definition(uri, short_pos, false)[0]["range"]["start"]["line"],
            1
        );

        // `#_`-inhibited call `(#_d-work xs)` -> literal `d-work` (line 2, macro).
        let raw_pos = pos_at(text.find("(#_d-work xs)").unwrap() + 3);
        let raw_hover = world.hover(uri, raw_pos);
        assert!(
            raw_hover["contents"]["value"]
                .as_str()
                .unwrap()
                .contains("(d-work RAW)"),
            "{raw_hover:?}"
        );
        assert_eq!(
            world.definition(uri, raw_pos, false)[0]["range"]["start"]["line"],
            2
        );

        // Hand-modeled head `(wl-let ((a xs)) a)` resolves via `analysis.heads` -> `when-let` (line 3).
        let wl_call = text.find("(wl-let ((a xs)) a)").unwrap();
        let wl_pos = pos_at(wl_call + 2);
        let wl_hover = world.hover(uri, wl_pos);
        assert!(
            wl_hover["contents"]["value"]
                .as_str()
                .unwrap()
                .contains("(when-let SPEC &rest BODY)"),
            "{wl_hover:?}"
        );
        assert_eq!(
            world.definition(uri, wl_pos, false)[0]["range"]["start"]["line"],
            3
        );
        let wl_sig = world.signature_help(uri, pos_at(wl_call + "(wl-let ".len()));
        assert_eq!(
            wl_sig["signatures"][0]["label"],
            "(when-let SPEC &rest BODY)"
        );

        // `#_`-inhibited hand-modeled head `(#_when-let ((b xs)) b)` -> `when-let` (line 3),
        // whereas uninhibited `(when-let xs)` -> `custom-when-let` (line 4).
        let raw_wl_call = text.find("(#_when-let ((b xs)) b)").unwrap();
        let raw_wl_pos = pos_at(raw_wl_call + 3);
        assert_eq!(
            world.definition(uri, raw_wl_pos, false)[0]["range"]["start"]["line"],
            3
        );
        let raw_wl_sig = world.signature_help(uri, pos_at(raw_wl_call + "(#_when-let ".len()));
        assert_eq!(
            raw_wl_sig["signatures"][0]["label"],
            "(when-let SPEC &rest BODY)"
        );
        let custom_wl_pos = pos_at(text.find("(when-let xs)").unwrap() + 2);
        assert_eq!(
            world.definition(uri, custom_wl_pos, false)[0]["range"]["start"]["line"],
            4
        );

        // Decode LSP semantic tokens and verify token types on all five call heads.
        let data = world.semantic_tokens(uri, None).unwrap();
        let mut line = 0u32;
        let mut col = 0u32;
        let mut by_line_col = HashMap::new();
        for chunk in data.as_chunks::<5>().0 {
            if chunk[0] > 0 {
                line += chunk[0];
                col = chunk[1];
            } else {
                col += chunk[1];
            }
            by_line_col.insert((line, col), semantic::TOKEN_TYPES[chunk[3] as usize]);
        }
        let token_at = |needle: &str| -> Option<&str> {
            let (l, c) = lines.point(text.find(needle).unwrap() + 1);
            by_line_col.get(&(l as u32, c as u32)).copied()
        };
        assert_eq!(token_at("(d-work xs)"), Some("function"));
        assert_eq!(token_at("(#_d-work xs)"), Some("macro"));
        assert_eq!(token_at("(wl-let "), Some("macro"));
        assert_eq!(token_at("(#_when-let "), Some("macro"));
        assert_eq!(token_at("(when-let xs)"), Some("function"));
    }
}

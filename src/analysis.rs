use std::collections::{HashMap, HashSet};

use crate::elisp_header::{self, Cookie};
use crate::scope_rule::{self, Entry, Namespace, Site, SymbolResolution};
use crate::syntax::{Kind, Node, Tree};

const MAX_DEPTH: usize = 400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Form {
    Atom {
        kind: Kind,
        start: usize,
        end: usize,
    },
    List {
        start: usize,
        end: usize,
        items: Vec<Form>,
    },
    Vector {
        start: usize,
        end: usize,
        items: Vec<Form>,
    },
    Prefixed {
        start: usize,
        end: usize,
        prefix: Kind,
        inner: Option<Box<Form>>,
    },
}

impl Form {
    pub fn range(&self) -> (usize, usize) {
        match self {
            Form::Atom { start, end, .. }
            | Form::List { start, end, .. }
            | Form::Vector { start, end, .. }
            | Form::Prefixed { start, end, .. } => (*start, *end),
        }
    }

    pub fn items(&self) -> Option<&[Form]> {
        match self {
            Form::List { items, .. } => Some(items),
            _ => None,
        }
    }

    pub fn quoted(&self) -> Option<&Form> {
        match self {
            Form::Prefixed {
                prefix: Kind::Quote | Kind::Function,
                inner: Some(inner),
                ..
            } => Some(inner),
            _ => None,
        }
    }
}

pub fn forms(tree: &Tree) -> Vec<Form> {
    let mut out = Vec::new();
    let mut offset = 0;
    for child in &tree.root.children {
        if let Some(form) = build(child, offset, 0) {
            out.push(form);
        }
        offset += child.len;
    }
    out
}

pub(crate) fn form_at_range(tree: &Tree, range: (usize, usize)) -> Option<Form> {
    fn find(node: &Node, start: usize, range: (usize, usize), depth: usize) -> Option<Form> {
        if node.kind != Kind::Root && (start, start + node.len) == range {
            return build(node, start, depth);
        }
        if depth > MAX_DEPTH {
            return None;
        }
        let mut offset = start;
        for child in &node.children {
            let end = offset + child.len;
            if offset <= range.0 && range.1 <= end {
                return find(
                    child,
                    offset,
                    range,
                    depth + usize::from(node.kind != Kind::Root),
                );
            }
            offset = end;
        }
        None
    }
    find(&tree.root, 0, range, 0)
}

fn build(node: &Node, start: usize, depth: usize) -> Option<Form> {
    if node.kind.is_trivia() {
        return None;
    }
    let end = start + node.len;
    let children = |skip_tokens: bool| {
        let mut items = Vec::new();
        let mut offset = start;
        for child in &node.children {
            let is_delimiter = matches!(
                child.kind,
                Kind::Open
                    | Kind::HashOpen
                    | Kind::RecordOpen
                    | Kind::Close
                    | Kind::OpenBracket
                    | Kind::HashBracket
                    | Kind::CharTableOpen
                    | Kind::CloseBracket
            );
            if !(skip_tokens && is_delimiter)
                && depth < MAX_DEPTH
                && let Some(form) = build(child, offset, depth + 1)
            {
                items.push(form);
            }
            offset += child.len;
        }
        items
    };
    Some(match node.kind {
        Kind::List
            if node
                .children
                .first()
                .is_some_and(|open| open.kind == Kind::Open) =>
        {
            Form::List {
                start,
                end,
                items: children(true),
            }
        }
        Kind::List | Kind::Vector => Form::Vector {
            start,
            end,
            items: children(true),
        },
        Kind::Prefixed => {
            let prefix = node
                .children
                .first()
                .map_or(Kind::Error, |token| token.kind);
            let inner = children(false).into_iter().nth(1).map(Box::new);
            Form::Prefixed {
                start,
                end,
                prefix,
                inner,
            }
        }
        kind => Form::Atom { kind, start, end },
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Space {
    Value,
    Function,
    Face,
    Feature,
    Test,
    Type,
    Group,
    Property,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Definition,
    Declaration,
    Binding,
    Reference,
    Write,
    Quoted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Direct,
    Defalias,
    DeclareFunction,
    Autoload,
    Generated(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Occurrence {
    pub start: usize,
    pub end: usize,
    pub surface: String,
    pub name: String,
    pub space: Space,
    pub role: Role,
    pub binder: Option<usize>,
    pub dynamic: bool,
    pub certain: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Definition {
    pub name: String,
    pub space: Space,
    pub kind: String,
    pub range: (usize, usize),
    pub selection: (usize, usize),
    pub origin: Origin,
    pub declaration: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binder {
    pub id: usize,
    pub name: String,
    pub space: Space,
    pub start: usize,
    pub end: usize,
    pub scope: (usize, usize),
    pub dynamic: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Import {
    pub feature: Option<String>,
    pub file: String,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LocalFunction {
    pub binder: usize,
    pub range: (usize, usize),
    pub body_start: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Analysis {
    pub lexical: bool,
    pub occurrences: Vec<Occurrence>,
    pub definitions: Vec<Definition>,
    pub binders: Vec<Binder>,
    pub shorthands: Vec<(String, String)>,
    pub heads: Vec<(usize, usize)>,
    pub constants: Vec<(usize, usize)>,
    pub ampersands: Vec<(usize, usize)>,
    pub symbols: Vec<(usize, usize, &'static str)>,
    pub(crate) imports: Vec<Import>,
    /// Literal files passed to `load` or `load-file`.
    pub(crate) loads: Vec<String>,
    pub(crate) library_hints: Vec<String>,
    pub(crate) calls: Vec<usize>,
    pub(crate) unmodeled_calls: Vec<(usize, (usize, usize))>,
    pub(crate) keyword_binders: HashSet<usize>,
    pub(crate) opaque: Vec<(usize, usize)>,
    pub(crate) local_functions: Vec<LocalFunction>,
    pub(crate) uncertain_heads: Vec<usize>,
}

pub fn shorthands(text: &str) -> Vec<(String, String)> {
    let tail_start = text.len().saturating_sub(3000);
    let tail_start = (tail_start..=text.len())
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or(text.len());
    let tail = &text[tail_start..];
    let Some(block) = tail.rfind("Local Variables:") else {
        return Vec::new();
    };
    let block = &tail[block..];
    let Some(at) = block.find("read-symbol-shorthands:") else {
        return Vec::new();
    };
    let value_start = at + "read-symbol-shorthands:".len();
    let line_end = block[value_start..]
        .find('\n')
        .map_or(block.len(), |end| value_start + end);
    let value = &block[value_start..line_end];
    let tree = Tree::parse_str(value);
    let Some(first) = forms(&tree).into_iter().next() else {
        return Vec::new();
    };
    let list = match first {
        Form::Prefixed {
            prefix: Kind::Quote,
            inner: Some(inner),
            ..
        } => *inner,
        other => other,
    };
    let string = |form: &Form| match form {
        Form::Atom {
            kind: Kind::String,
            start,
            end,
        } => Some(unescape_string(&value[start + 1..end - 1])),
        _ => None,
    };
    list.items()
        .unwrap_or_default()
        .iter()
        .filter_map(|pair| {
            let items = pair.items()?;
            match items {
                [
                    short,
                    Form::Atom {
                        kind: Kind::Dot, ..
                    },
                    long,
                ] => Some((string(short)?, string(long)?)),
                _ => None,
            }
        })
        .collect()
}

fn unescape_string(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub(crate) fn symbol_name(
    surface: &str,
    shorthands: &[(String, String)],
) -> Option<(String, bool)> {
    if surface.starts_with("#:") {
        return None;
    }
    let (body, expand) = match surface.strip_prefix("#_") {
        Some(rest) => (rest, false),
        None => (surface, true),
    };
    let mut name = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                name.push(next);
            }
        } else {
            name.push(c);
        }
    }
    if expand
        && let Some((short, long)) = shorthands
            .iter()
            .find(|(short, _)| name.starts_with(short.as_str()))
    {
        name = format!("{long}{}", &name[short.len()..]);
    }
    let constant = name.is_empty() || name == "nil" || name == "t" || name.starts_with(':');
    Some((name, constant))
}

pub(crate) fn macro_definition(kind: &str) -> bool {
    matches!(kind, "defmacro" | "cl-defmacro" | "define-inline")
}

fn lean_namespace(space: Space) -> Option<Namespace> {
    match space {
        Space::Value => Some(Namespace::Value),
        Space::Function => Some(Namespace::Function),
        _ => None,
    }
}

struct Walker<'a> {
    text: &'a str,
    shorthands: Vec<(String, String)>,
    lexical: bool,
    chain: Vec<Entry>,
    specials: HashSet<String>,
    macros: HashSet<String>,
    certain: bool,
    range: (usize, usize),
    scope_range: (usize, usize),
    out: Analysis,
    /// Resolution sites, collected for the names that are already keys.
    sites: HashMap<String, Vec<Site>>,
}

const LAMBDA_KEYWORDS: &[&str] = &[
    "&optional",
    "&rest",
    "&body",
    "&key",
    "&aux",
    "&allow-other-keys",
    "&context",
    "&whole",
    "&environment",
];

impl<'a> Walker<'a> {
    fn new(text: &'a str, lexical: bool, shorthands: Vec<(String, String)>) -> Self {
        Self {
            text,
            shorthands,
            lexical,
            chain: Vec::new(),
            specials: HashSet::new(),
            macros: HashSet::new(),
            certain: true,
            range: (0, 0),
            scope_range: (0, text.len()),
            out: Analysis {
                lexical,
                ..Analysis::default()
            },
            sites: HashMap::new(),
        }
    }

    fn symbol(&self, form: &Form) -> Option<(String, bool, usize, usize)> {
        let Form::Atom {
            kind: Kind::Symbol,
            start,
            end,
        } = form
        else {
            return None;
        };
        let (name, constant) = symbol_name(&self.text[*start..*end], &self.shorthands)?;
        Some((name, constant, *start, *end))
    }

    fn literal_file(&self, form: &Form) -> Option<String> {
        let Form::Atom {
            kind: Kind::String,
            start,
            end,
        } = *form
        else {
            return None;
        };
        let raw = self
            .text
            .get(start..end)?
            .strip_prefix('"')?
            .strip_suffix('"')?;
        Some(unescape_string(raw))
    }

    fn head(&self, form: &Form) -> Option<String> {
        let first = form.items()?.first()?;
        self.symbol(first).map(|(name, ..)| name)
    }

    fn lean_chain(&self) -> Vec<Entry> {
        self.chain.iter().rev().cloned().collect()
    }

    fn globals(&self, name: &str) -> Vec<String> {
        if self.specials.contains(name) {
            vec![name.to_owned()]
        } else {
            Vec::new()
        }
    }

    fn record_site(&mut self, space: Space, name: &str) {
        let Some(ns) = lean_namespace(space) else {
            return;
        };
        if let Some(sites) = self.sites.get_mut(name) {
            sites.push(Site {
                chain: self.chain.iter().rev().cloned().collect(),
                ns,
                name: name.to_owned(),
            });
        }
    }

    fn occurrence(&mut self, form: &Form, space: Space, role: Role) -> Option<String> {
        let (name, constant, start, end) = self.symbol(form)?;
        if constant && matches!(space, Space::Value) {
            if role == Role::Reference && name.starts_with(':') {
                self.out.constants.push((start, end));
            }
            return None;
        }
        let mut binder = None;
        let mut dynamic = false;
        if matches!(role, Role::Reference | Role::Write)
            && let Some(ns) = lean_namespace(space)
        {
            self.record_site(space, &name);
            let resolution = scope_rule::resolve_owned(
                self.lexical,
                self.globals(&name),
                self.lean_chain(),
                ns,
                &name,
            );
            dynamic = matches!(resolution, SymbolResolution::Dynamic { .. });
            binder = scope_rule::binder_id(&resolution);
        }
        self.out.occurrences.push(Occurrence {
            start,
            end,
            surface: self.text[start..end].to_owned(),
            name: name.clone(),
            space,
            role,
            binder,
            dynamic,
            certain: self.certain,
        });
        Some(name)
    }

    fn bind(&mut self, form: &Form, space: Space) {
        let Some((name, constant, start, end)) = self.symbol(form) else {
            return;
        };
        if constant || name == "_" || name.starts_with('&') {
            return;
        }
        let id = self.out.binders.len();
        let ns = lean_namespace(space).expect("binders are values or functions");
        let entry = scope_rule::binder(ns, &name, id);
        self.chain.push(entry);
        let resolution = scope_rule::resolve_owned(
            self.lexical,
            self.globals(&name),
            self.lean_chain(),
            ns,
            &name,
        );
        self.record_site(space, &name);
        let dynamic = matches!(resolution, SymbolResolution::Dynamic { .. });
        let raw_end = self.scope_range.1;
        let closed_end = if raw_end > 0
            && self
                .text
                .get(..raw_end)
                .is_some_and(|slice| slice.ends_with([')', ']']))
        {
            raw_end - 1
        } else {
            raw_end
        };
        let scope_start = self.scope_range.0.max(end);
        let scope_end = closed_end.max(scope_start);
        self.out.binders.push(Binder {
            id,
            name: name.clone(),
            space,
            start,
            end,
            scope: (scope_start, scope_end),
            dynamic,
        });
        self.out.occurrences.push(Occurrence {
            start,
            end,
            surface: self.text[start..end].to_owned(),
            name,
            space,
            role: Role::Binding,
            binder: Some(id),
            dynamic,
            certain: self.certain,
        });
    }

    fn bind_function(&mut self, name: &Form, range: (usize, usize), body_start: usize) {
        let id = self.out.binders.len();
        self.bind(name, Space::Function);
        if self.out.binders.len() > id {
            self.out.local_functions.push(LocalFunction {
                binder: id,
                range,
                body_start,
            });
        }
    }

    fn function_call(&mut self, form: &Form) -> Option<usize> {
        let index = self.out.occurrences.len();
        self.occurrence(form, Space::Function, Role::Reference)?;
        self.out.calls.push(index);
        Some(index)
    }

    fn literal_cell(&mut self, form: &Form, space: Space, role: Role) {
        if let Some((name, false, start, end)) = self.symbol(form) {
            self.out.occurrences.push(Occurrence {
                start,
                end,
                surface: self.text[start..end].to_owned(),
                name,
                space,
                role,
                binder: None,
                dynamic: space == Space::Value,
                certain: self.certain,
            });
        }
    }

    fn define(
        &mut self,
        token: &Form,
        name: Option<String>,
        space: Space,
        kind: &str,
        origin: Origin,
        declaration: bool,
    ) {
        let Some((surface_name, _, start, end)) = self.symbol(token) else {
            return;
        };
        let named_by_token = name.is_none();
        let name = name.unwrap_or(surface_name);
        if named_by_token {
            self.out.occurrences.push(Occurrence {
                start,
                end,
                surface: self.text[start..end].to_owned(),
                name: name.clone(),
                space,
                role: if declaration {
                    Role::Declaration
                } else {
                    Role::Definition
                },
                binder: None,
                dynamic: false,
                certain: self.certain,
            });
        }
        self.out.definitions.push(Definition {
            name,
            space,
            kind: kind.to_owned(),
            range: self.range,
            selection: (start, end),
            origin,
            declaration,
        });
    }

    fn scoped_in(&mut self, scope: (usize, usize), run: impl FnOnce(&mut Self)) {
        let saved = std::mem::replace(&mut self.scope_range, scope);
        let depth = self.chain.len();
        run(self);
        self.chain.truncate(depth);
        self.scope_range = saved;
    }

    fn scoped(&mut self, run: impl FnOnce(&mut Self)) {
        self.scoped_in(self.range, run);
    }

    fn body(&mut self, forms: &[Form]) {
        let depth = self.chain.len();
        for form in forms {
            self.eval(form);
        }
        self.chain.truncate(depth);
    }

    fn quoted(&mut self, form: &Form) {
        match form {
            Form::Atom {
                kind: Kind::Symbol, ..
            } => {
                self.occurrence(form, Space::Value, Role::Quoted);
            }
            Form::List { items, .. } | Form::Vector { items, .. } => {
                for item in items {
                    self.quoted(item);
                }
            }
            Form::Prefixed {
                inner: Some(inner), ..
            } => self.quoted(inner),
            _ => {}
        }
    }

    fn backquote(&mut self, form: &Form) {
        match form {
            Form::Prefixed {
                prefix: Kind::Comma | Kind::CommaAt,
                inner: Some(inner),
                ..
            } => self.eval(inner),
            Form::Prefixed {
                inner: Some(inner), ..
            } => self.backquote(inner),
            Form::List { items, .. } | Form::Vector { items, .. } => {
                for item in items {
                    self.backquote(item);
                }
            }
            Form::Atom {
                kind: Kind::Symbol, ..
            } => {
                self.occurrence(form, Space::Value, Role::Quoted);
            }
            _ => {}
        }
    }

    fn quoted_symbol<'f>(&self, form: &'f Form) -> Option<(&'f Form, bool)> {
        let (target, lexical) = if let Some(inner) = form.quoted() {
            (
                inner,
                matches!(
                    form,
                    Form::Prefixed {
                        prefix: Kind::Function,
                        ..
                    }
                ),
            )
        } else {
            let [head, target] = form.items()? else {
                return None;
            };
            let lexical = match self.symbol(head)?.0.as_str() {
                "function" => true,
                "quote" => false,
                _ => return None,
            };
            (target, lexical)
        };
        self.symbol(target)?;
        Some((target, lexical))
    }

    fn function_value(&mut self, form: &Form) -> Option<usize> {
        let Some((inner, lexical)) = self.quoted_symbol(form) else {
            self.eval(form);
            return None;
        };
        let site = self.out.occurrences.len();
        if lexical {
            self.occurrence(inner, Space::Function, Role::Reference);
        } else {
            self.literal_cell(inner, Space::Function, Role::Reference);
        }
        (site < self.out.occurrences.len()).then_some(site)
    }

    fn variable_value(&mut self, form: &Form) {
        if let Some((inner, _)) = self.quoted_symbol(form) {
            self.literal_cell(inner, Space::Value, Role::Reference);
        } else {
            self.eval(form);
        }
    }

    fn space_value(&mut self, form: &Form, space: Space) {
        if let Some(inner) = form.quoted()
            && self.symbol(inner).is_some()
        {
            self.occurrence(inner, space, Role::Reference);
        } else {
            self.eval(form);
        }
    }

    fn eval(&mut self, form: &Form) {
        match form {
            Form::Atom {
                kind: Kind::Symbol, ..
            } => {
                self.occurrence(form, Space::Value, Role::Reference);
            }
            Form::Prefixed {
                prefix: Kind::Quote,
                inner: Some(inner),
                ..
            } => self.quoted(inner),
            Form::Prefixed {
                prefix: Kind::Function,
                inner: Some(inner),
                ..
            } => {
                if self.symbol(inner).is_some() {
                    self.occurrence(inner, Space::Function, Role::Reference);
                } else if self.head(inner).as_deref() == Some("lambda") {
                    self.lambda(inner.items().unwrap_or_default(), 1);
                } else {
                    self.eval(inner);
                }
            }
            Form::Prefixed {
                prefix: Kind::Backquote,
                inner: Some(inner),
                ..
            } => self.backquote(inner),
            Form::Prefixed {
                inner: Some(inner), ..
            } => self.eval(inner),
            Form::List { items, .. } => self.call(form, items),
            Form::Vector { items, .. } => {
                for item in items {
                    self.quoted(item);
                }
            }
            _ => {}
        }
    }

    fn bind_parameter(&mut self, form: &Form, implicit_keyword: bool) {
        let id = self.out.binders.len();
        self.bind(form, Space::Value);
        if implicit_keyword && self.out.binders.len() > id {
            self.out.keyword_binders.insert(id);
        }
    }

    fn args(&mut self, forms: &[Form], kind: ArgList) {
        let mut section = "";
        for form in forms {
            if let Some((name, _, start, end)) = self.symbol(form)
                && LAMBDA_KEYWORDS.contains(&name.as_str())
            {
                self.out.ampersands.push((start, end));
                section = LAMBDA_KEYWORDS
                    .iter()
                    .find(|keyword| **keyword == name)
                    .copied()
                    .unwrap_or_default();
                continue;
            }
            match (kind, form) {
                (_, Form::Atom { .. }) => self.bind_parameter(form, section == "&key"),
                (ArgList::Plain, _) => {}
                (ArgList::Method, Form::List { items, .. }) if section.is_empty() => {
                    if let Some(first) = items.first() {
                        self.bind(first, Space::Value);
                    }
                }
                (ArgList::Method | ArgList::Cl, Form::List { items, .. })
                    if section == "&context" =>
                {
                    if let Some(first) = items.first() {
                        self.eval(first);
                    }
                }
                (ArgList::Cl | ArgList::Method, Form::List { items, .. }) if section.is_empty() => {
                    self.args(items, ArgList::Cl);
                }
                (ArgList::Cl | ArgList::Method, Form::List { items, .. }) => {
                    let mut items = items.iter();
                    if let Some(first) = items.next() {
                        match first {
                            Form::List { items: inner, .. } if section == "&key" => {
                                if let Some(var) = inner.get(1) {
                                    self.bind(var, Space::Value);
                                }
                            }
                            _ => self.bind_parameter(first, section == "&key"),
                        }
                    }
                    if let Some(default) = items.next() {
                        self.eval(default);
                    }
                    if let Some(supplied) = items.next() {
                        self.bind(supplied, Space::Value);
                    }
                }
                _ => {}
            }
        }
    }

    fn lambda(&mut self, items: &[Form], at: usize) {
        self.lambda_with(items, at, ArgList::Plain);
    }

    fn lambda_with(&mut self, items: &[Form], at: usize, kind: ArgList) {
        self.lambda_in(items, at, kind, self.range);
    }

    fn lambda_in(&mut self, items: &[Form], at: usize, kind: ArgList, scope: (usize, usize)) {
        let body_start = items.get(at).map_or(scope.0, |args| args.range().1);
        self.scoped_in((body_start, scope.1), |walker| {
            if let Some(arg_form @ Form::List { items: args, .. }) = items.get(at) {
                let saved_start = walker.scope_range.0;
                walker.scope_range.0 = arg_form.range().0;
                walker.args(args, kind);
                walker.scope_range.0 = saved_start;
            }
            walker.body(items.get(at + 1..).unwrap_or_default());
        });
    }

    fn bindings(&mut self, list: Option<&Form>, sequential: bool, space: Space) {
        let Some(Form::List { items, .. }) = list else {
            if let Some(form) = list {
                self.eval(form);
            }
            return;
        };
        let mut pending = Vec::new();
        for binding in items {
            match binding {
                Form::Atom { .. } => pending.push(binding),
                Form::List { items: pair, .. } => {
                    for value in pair.iter().skip(1) {
                        self.eval(value);
                    }
                    if let Some(var) = pair.first() {
                        if sequential {
                            let saved = self.scope_range.0;
                            self.scope_range.0 = saved.max(binding.range().1);
                            self.bind(var, space);
                            self.scope_range.0 = saved;
                        } else {
                            pending.push(var);
                        }
                    }
                }
                _ => {}
            }
            if sequential {
                for var in pending.drain(..) {
                    self.bind(var, space);
                }
            }
        }
        for var in pending {
            self.bind(var, space);
        }
    }

    fn if_let_bindings(&mut self, list: Option<&Form>) {
        let Some(Form::List { items, .. }) = list else {
            return;
        };
        let single = items.len() == 2 && self.symbol(&items[0]).is_some();
        if single {
            self.eval(&items[1]);
            self.bind(&items[0], Space::Value);
            return;
        }
        for binding in items {
            match binding {
                Form::List { items: pair, .. } if pair.len() >= 2 => {
                    self.eval(&pair[1]);
                    self.bind(&pair[0], Space::Value);
                }
                Form::List { items: pair, .. } if pair.len() == 1 => self.eval(&pair[0]),
                Form::Atom { .. } => self.eval(binding),
                _ => {}
            }
        }
    }

    fn call(&mut self, form: &Form, items: &[Form]) {
        let Some(first) = items.first() else {
            return;
        };
        let Some((head, ..)) = self.symbol(first) else {
            if self.head(first).as_deref() == Some("lambda") {
                self.lambda(first.items().unwrap_or_default(), 1);
            } else {
                self.eval(first);
            }
            for item in &items[1..] {
                self.eval(item);
            }
            return;
        };
        let saved = std::mem::replace(&mut self.range, form.range());
        let (start, end) = first.range();
        self.out.heads.push((start, end));
        if !self.certain {
            self.out.uncertain_heads.push(start);
        }
        self.dispatch(&head, first, items);
        self.range = saved;
    }

    fn dispatch(&mut self, head: &str, first: &Form, items: &[Form]) {
        let head = head.to_owned();
        let rest = &items[1..];
        let arg = |index: usize| rest.get(index);
        match head.as_str() {
            "quote" => {
                for item in rest {
                    self.quoted(item);
                }
            }
            "function" => {
                if let Some(target) = arg(0) {
                    if self.symbol(target).is_some() {
                        self.occurrence(target, Space::Function, Role::Reference);
                    } else if self.head(target).as_deref() == Some("lambda") {
                        self.lambda(target.items().unwrap_or_default(), 1);
                    }
                }
            }
            "lambda" => self.lambda(items, 1),
            "declare" => {}
            "let" | "let*" => {
                let scope_start = if head == "let*" {
                    self.range.0
                } else {
                    arg(0).map_or(self.range.0, |bindings| bindings.range().1)
                };
                self.scoped_in((scope_start, self.range.1), |walker| {
                    walker.bindings(arg(0), head == "let*", Space::Value);
                    walker.body(rest.get(1..).unwrap_or_default());
                });
            }
            "if-let" | "when-let" | "if-let*" | "when-let*" | "and-let*" | "while-let" => {
                self.scoped(|walker| {
                    walker.if_let_bindings(arg(0));
                    walker.body(rest.get(1..).unwrap_or_default());
                });
            }
            "dolist" | "dotimes" => {
                self.scoped(|walker| {
                    if let Some(Form::List { items: spec, .. }) = arg(0) {
                        if let Some(source) = spec.get(1) {
                            walker.eval(source);
                        }
                        if let Some(var) = spec.first() {
                            walker.bind(var, Space::Value);
                        }
                        for result in spec.iter().skip(2) {
                            walker.eval(result);
                        }
                    }
                    walker.body(rest.get(1..).unwrap_or_default());
                });
            }
            "condition-case" | "condition-case-unless-debug" => {
                if let Some(body) = arg(1) {
                    self.eval(body);
                }
                let handlers_start = rest
                    .get(2)
                    .map(|handler| handler.range().0)
                    .or_else(|| arg(1).map(|body| body.range().1.saturating_add(1)))
                    .unwrap_or(self.range.1)
                    .min(self.range.1);
                self.scoped_in((handlers_start, self.range.1), |walker| {
                    if let Some(var) = arg(0) {
                        walker.bind(var, Space::Value);
                    }
                    for handler in rest.iter().skip(2) {
                        if let Some(handler) = handler.items() {
                            if let Some(condition) = handler.first() {
                                let names = match condition {
                                    Form::List { items, .. } => items.iter().collect(),
                                    other => vec![other],
                                };
                                for name in names {
                                    if let Some((symbol, constant, start, end)) =
                                        walker.symbol(name)
                                        && !constant
                                        && symbol != ":success"
                                    {
                                        walker.out.symbols.push((start, end, "condition"));
                                    }
                                }
                            }
                            walker.body(handler.get(1..).unwrap_or_default());
                        }
                    }
                });
            }
            "cl-flet" | "cl-flet*" | "cl-labels" | "cl-macrolet" => {
                if head == "cl-macrolet" {
                    self.out.opaque.push(self.range);
                }
                self.scoped(|walker| {
                    if let Some(Form::List { items: defs, .. }) = arg(0) {
                        let recursive = head == "cl-labels";
                        let bind = |walker: &mut Self, def: &Form| {
                            if let Some(name) = def.items().and_then(|parts| parts.first()) {
                                let range = def.range();
                                walker.bind_function(name, range, range.0);
                            }
                        };
                        if recursive {
                            for def in defs {
                                bind(walker, def);
                            }
                        }
                        for def in defs {
                            let Some(parts) = def.items() else { continue };
                            if parts.len() == 2 {
                                walker.eval(&parts[1]);
                            } else {
                                walker.lambda_in(parts, 1, ArgList::Cl, def.range());
                            }
                            if head == "cl-flet*" {
                                bind(walker, def);
                            }
                        }
                        if !recursive && head != "cl-flet*" {
                            for def in defs {
                                bind(walker, def);
                            }
                        }
                    }
                    walker.body(rest.get(1..).unwrap_or_default());
                });
            }
            "cl-letf" | "cl-letf*" => {
                if let Some(Form::List { items: places, .. }) = arg(0) {
                    for binding in places {
                        let Some(pair) = binding.items() else {
                            continue;
                        };
                        if let Some(place) = pair.first() {
                            if self.head(place).as_deref() == Some("symbol-function") {
                                if let Some(target) = place.items().and_then(|p| p.get(1)) {
                                    self.function_value(target);
                                }
                            } else {
                                self.eval(place);
                            }
                        }
                        for value in pair.iter().skip(1) {
                            self.eval(value);
                        }
                    }
                }
                self.body(rest.get(1..).unwrap_or_default());
            }
            "cl-destructuring-bind" => {
                if let Some(value) = arg(1) {
                    self.eval(value);
                }
                self.scoped(|walker| {
                    if let Some(Form::List { items: args, .. }) = arg(0) {
                        walker.args(args, ArgList::Cl);
                    }
                    walker.body(rest.get(2..).unwrap_or_default());
                });
            }
            "seq-let" => {
                if let Some(value) = arg(1) {
                    self.eval(value);
                }
                self.scoped(|walker| {
                    if let Some(Form::List { items: args, .. }) = arg(0) {
                        walker.args(args, ArgList::Cl);
                    }
                    walker.body(rest.get(2..).unwrap_or_default());
                });
            }
            "named-let" => {
                let range = self.range;
                self.scoped(|walker| {
                    if let Some(Form::List {
                        items: bindings, ..
                    }) = arg(1)
                    {
                        for binding in bindings {
                            if let Some(pair) = binding.items() {
                                for value in pair.iter().skip(1) {
                                    walker.eval(value);
                                }
                            }
                        }
                    }
                    if let Some(name) = arg(0) {
                        let body_start = arg(2).map_or(range.1, |form| form.range().0);
                        walker.bind_function(name, range, body_start);
                    }
                    if let Some(Form::List {
                        items: bindings, ..
                    }) = arg(1)
                    {
                        for binding in bindings {
                            match binding.items() {
                                Some(pair) => {
                                    if let Some(var) = pair.first() {
                                        walker.bind(var, Space::Value);
                                    }
                                }
                                None => walker.bind(binding, Space::Value),
                            }
                        }
                    }
                    walker.body(rest.get(2..).unwrap_or_default());
                });
            }
            "setq" | "setq-local" | "setq-default" | "setf" | "cl-incf" | "cl-decf" | "push"
            | "pop" | "cl-pushnew" => {
                let writes_first = !matches!(head.as_str(), "push" | "cl-pushnew");
                for (index, item) in rest.iter().enumerate() {
                    let place = if writes_first {
                        index % 2 == 0
                    } else {
                        index == 1
                    };
                    if place && self.symbol(item).is_some() {
                        if matches!(head.as_str(), "setq-local" | "setq-default") {
                            self.literal_cell(item, Space::Value, Role::Write);
                        } else {
                            self.occurrence(item, Space::Value, Role::Write);
                        }
                    } else {
                        self.eval(item);
                    }
                }
            }
            "defun"
            | "defmacro"
            | "defsubst"
            | "define-inline"
            | "cl-defun"
            | "cl-defmacro"
            | "cl-defsubst"
            | "cl-iter-defun"
            | "iter-defun"
            | "define-compiler-macro" => {
                if let Some(name) = arg(0) {
                    if macro_definition(&head)
                        && let Some((macro_name, ..)) = self.symbol(name)
                    {
                        self.macros.insert(macro_name);
                    }
                    if head == "define-compiler-macro" {
                        self.occurrence(name, Space::Function, Role::Reference);
                    } else {
                        self.define(name, None, Space::Function, &head, Origin::Direct, false);
                    }
                }
                let kind = if head.starts_with("cl-") {
                    ArgList::Cl
                } else {
                    ArgList::Plain
                };
                self.lambda_with(rest, 1, kind);
            }
            "cl-defgeneric" => {
                if let Some(name) = arg(0) {
                    self.define(name, None, Space::Function, &head, Origin::Direct, false);
                }
                self.scoped(|walker| {
                    if let Some(Form::List { items: args, .. }) = arg(1) {
                        walker.args(args, ArgList::Cl);
                    }
                });
                for option in rest.iter().skip(2) {
                    if self.head(option).as_deref() == Some(":method") {
                        let parts = option.items().unwrap_or_default();
                        let at = parts
                            .iter()
                            .position(|part| matches!(part, Form::List { .. }))
                            .unwrap_or(parts.len());
                        self.lambda_with(parts, at, ArgList::Method);
                    } else if !matches!(option, Form::List { .. }) {
                        self.eval(option);
                    }
                }
            }
            "cl-defmethod" => {
                if let Some(name) = arg(0) {
                    self.define(name, None, Space::Function, &head, Origin::Direct, false);
                }
                let at = rest
                    .iter()
                    .skip(1)
                    .position(|part| matches!(part, Form::List { .. }))
                    .map_or(rest.len(), |index| index + 1);
                self.lambda_with(rest, at, ArgList::Method);
            }
            "defvar" | "defconst" | "defcustom" | "defvar-local" | "defvar-keymap" => {
                let Some(name) = arg(0) else { return };
                let Some((var, ..)) = self.symbol(name) else {
                    return;
                };
                if head == "defvar" && rest.len() == 1 {
                    if self.chain.is_empty() {
                        self.specials.insert(var.clone());
                        self.define(name, None, Space::Value, &head, Origin::Direct, true);
                    } else {
                        self.chain.push(Entry::Special { name: var.clone() });
                        self.define(name, None, Space::Value, &head, Origin::Direct, true);
                    }
                    return;
                }
                self.specials.insert(var);
                self.define(name, None, Space::Value, &head, Origin::Direct, false);
                if head == "defvar-keymap" {
                    self.keyword_args(rest.get(1..).unwrap_or_default());
                    return;
                }
                if let Some(value) = arg(1) {
                    self.eval(value);
                }
                if head == "defcustom" {
                    self.keyword_args(rest.get(3..).unwrap_or_default());
                }
            }
            "defface" => {
                if let Some(name) = arg(0) {
                    self.define(name, None, Space::Face, &head, Origin::Direct, false);
                }
                if let Some(spec) = arg(1) {
                    self.eval(spec);
                }
                self.keyword_args(rest.get(3..).unwrap_or_default());
            }
            "defgroup" => {
                if let Some(name) = arg(0) {
                    self.define(name, None, Space::Group, &head, Origin::Direct, false);
                }
                if let Some(members) = arg(1) {
                    self.eval(members);
                }
                self.keyword_args(rest.get(3..).unwrap_or_default());
            }
            "defalias" | "defsubst-alias" | "define-obsolete-function-alias" | "fset" => {
                if let Some(target) = arg(0).and_then(Form::quoted) {
                    self.define(
                        target,
                        None,
                        Space::Function,
                        &head,
                        Origin::Defalias,
                        false,
                    );
                } else if let Some(target) = arg(0) {
                    self.eval(target);
                }
                if let Some(value) = arg(1) {
                    self.function_value(value);
                }
                for item in rest.iter().skip(2) {
                    self.eval(item);
                }
            }
            "defvaralias" | "define-obsolete-variable-alias" => {
                if let Some(target) = arg(0).and_then(Form::quoted) {
                    self.define(target, None, Space::Value, &head, Origin::Defalias, false);
                }
                if let Some(value) = arg(1) {
                    self.variable_value(value);
                }
            }
            "declare-function" => {
                if let Some(file) = arg(1).and_then(|form| self.literal_file(form)) {
                    self.out.library_hints.push(file);
                }
                if let Some(name) = arg(0) {
                    self.define(
                        name,
                        None,
                        Space::Function,
                        &head,
                        Origin::DeclareFunction,
                        true,
                    );
                }
            }
            "autoload" => {
                if let Some(file) = arg(1).and_then(|form| self.literal_file(form)) {
                    self.out.imports.push(Import {
                        feature: None,
                        file,
                    });
                }
                if let Some(target) = arg(0).and_then(Form::quoted) {
                    self.define(target, None, Space::Function, &head, Origin::Autoload, true);
                }
                for item in rest.iter().skip(1) {
                    self.eval(item);
                }
            }
            "provide" | "provide-theme" => {
                if let Some(feature) = arg(0).and_then(Form::quoted) {
                    self.define(feature, None, Space::Feature, &head, Origin::Direct, false);
                }
            }
            "require" => {
                let feature = arg(0)
                    .and_then(Form::quoted)
                    .and_then(|form| self.symbol(form))
                    .map(|(name, ..)| name);
                if let Some(file) = arg(1)
                    .and_then(|form| self.literal_file(form))
                    .or_else(|| feature.clone())
                {
                    self.out.imports.push(Import { feature, file });
                }
                if let Some(feature) = arg(0) {
                    self.space_value(feature, Space::Feature);
                }
                self.body(rest.get(1..).unwrap_or_default());
            }
            "load" | "load-file" => {
                if let Some(file) = arg(0).and_then(|form| self.literal_file(form)) {
                    self.out.loads.push(file.clone());
                    self.out.imports.push(Import {
                        feature: None,
                        file,
                    });
                }
                self.function_call(first);
                self.body(rest);
            }
            "featurep" | "with-eval-after-load" | "eval-after-load" | "unload-feature" => {
                if matches!(head.as_str(), "with-eval-after-load" | "eval-after-load")
                    && let Some(file) = arg(0).and_then(|form| self.literal_file(form))
                {
                    self.out.library_hints.push(file);
                }
                if let Some(feature) = arg(0) {
                    self.space_value(feature, Space::Feature);
                }
                for item in rest.iter().skip(1) {
                    self.eval(item);
                }
            }
            "cl-defstruct" => self.defstruct(rest),
            "defclass" => self.defclass(rest),
            "define-minor-mode" => {
                // `easy-mmode.el`: the body may start with the positional
                // INIT-VALUE, LIGHTER and KEYMAP before the keywords.
                let mut start = 2;
                let mut keymap = None;
                for slot in 0..3 {
                    match rest.get(start) {
                        Some(form) if !self.is_keyword(form) => {
                            self.eval(form);
                            if slot == 2 {
                                keymap = Some(form);
                            }
                            start += 1;
                        }
                        _ => break,
                    }
                }
                let keywords = rest.get(start..).unwrap_or_default();
                keymap = self.keyword_value(keywords, ":keymap").or(keymap);
                let variable = self.keyword_value(keywords, ":variable").is_some();
                if let Some(name) = arg(0) {
                    self.minor_mode(name, &head, !variable, keymap);
                }
                let after = self.keyword_args(keywords);
                self.body(&rest[(start + after).min(rest.len())..]);
            }
            "define-globalized-minor-mode" => {
                let keywords = rest.get(3..).unwrap_or_default();
                let keymap = self.keyword_value(keywords, ":keymap");
                if let Some(name) = arg(0) {
                    self.minor_mode(name, &head, true, keymap);
                    if self.keyword_value(keywords, ":predicate").is_some()
                        && let Some((global, ..)) = self.symbol(name)
                    {
                        let stem = global.strip_suffix("-mode").unwrap_or(&global);
                        self.define(
                            name,
                            Some(format!("{stem}-modes")),
                            Space::Value,
                            &head,
                            Origin::Generated(head.clone()),
                            false,
                        );
                    }
                }
                for function in [arg(1), arg(2)].into_iter().flatten() {
                    if self.symbol(function).is_some() {
                        self.occurrence(function, Space::Function, Role::Reference);
                    } else {
                        self.function_value(function);
                    }
                }
                let after = self.keyword_args(keywords);
                self.body(&rest[(3 + after).min(rest.len())..]);
            }
            "define-derived-mode" => {
                if let Some(name) = arg(0) {
                    self.define(name, None, Space::Function, &head, Origin::Direct, false);
                    if let Some((mode, ..)) = self.symbol(name) {
                        for suffix in ["hook", "map", "syntax-table", "abbrev-table"] {
                            let generated = Origin::Generated(head.clone());
                            self.define(
                                name,
                                Some(format!("{mode}-{suffix}")),
                                Space::Value,
                                &head,
                                generated,
                                false,
                            );
                        }
                    }
                }
                if let Some(parent) = arg(1)
                    && self.symbol(parent).is_some()
                {
                    self.occurrence(parent, Space::Function, Role::Reference);
                }
                if let Some(name) = arg(2) {
                    self.eval(name);
                }
                let body_start = if matches!(
                    arg(3),
                    Some(Form::Atom {
                        kind: Kind::String,
                        ..
                    })
                ) {
                    4
                } else {
                    3
                };
                let after = self.keyword_args(rest.get(body_start..).unwrap_or_default());
                self.body(&rest[(body_start + after).min(rest.len())..]);
            }
            "ert-deftest" => {
                if let Some(name) = arg(0) {
                    self.define(name, None, Space::Test, &head, Origin::Direct, false);
                }
                let mut at = 2;
                if matches!(
                    arg(at),
                    Some(Form::Atom {
                        kind: Kind::String,
                        ..
                    })
                ) {
                    at += 1;
                }
                let after = self.keyword_args(rest.get(at..).unwrap_or_default());
                self.body(&rest[(at + after).min(rest.len())..]);
            }
            "cort-deftest" => {
                if let Some(name) = arg(0) {
                    self.define(name, None, Space::Test, &head, Origin::Direct, false);
                }
                self.body(rest.get(1..).unwrap_or_default());
            }
            "pcase" | "pcase-exhaustive" => {
                if let Some(value) = arg(0) {
                    self.eval(value);
                }
                for clause in rest.iter().skip(1) {
                    let Some(parts) = clause.items() else {
                        continue;
                    };
                    self.scoped_in(clause.range(), |walker| {
                        if let Some(pattern) = parts.first() {
                            walker.pattern(pattern);
                        }
                        walker.body(&parts[1.min(parts.len())..]);
                    });
                }
            }
            "pcase-let" | "pcase-let*" | "pcase-dolist" => {
                self.scoped(|walker| {
                    if let Some(Form::List {
                        items: bindings, ..
                    }) = arg(0)
                    {
                        let pairs: Vec<&Form> = if head == "pcase-dolist" {
                            vec![arg(0).expect("a binding exists")]
                        } else {
                            bindings.iter().collect()
                        };
                        let pairs: Vec<_> = pairs.into_iter().filter_map(Form::items).collect();
                        if head == "pcase-let" {
                            for pair in &pairs {
                                if let Some(value) = pair.get(1) {
                                    walker.eval(value);
                                }
                            }
                        }
                        for pair in pairs {
                            if head != "pcase-let"
                                && let Some(value) = pair.get(1)
                            {
                                walker.eval(value);
                            }
                            if let Some(pattern) = pair.first() {
                                walker.pattern(pattern);
                            }
                        }
                    }
                    walker.body(rest.get(1..).unwrap_or_default());
                });
            }
            "rx" | "rx-to-string" => {
                for item in rest {
                    self.rx(item);
                }
            }
            "leaf" | "use-package" => self.package(&head, rest),
            "interactive" => {
                for item in rest {
                    self.eval(item);
                }
            }
            _ => {
                let known_macro = self.macros.contains(&head);
                let role = match head.as_str() {
                    "signal" => Some("condition"),
                    "throw" => Some("throw-tag"),
                    _ => None,
                };
                if let Some(role) = role
                    && !known_macro
                    && let Some(tag) = arg(0).and_then(Form::quoted)
                    && let Some((_, false, start, end)) = self.symbol(tag)
                {
                    self.out.symbols.push((start, end, role));
                }
                if let Some(site) = self.function_call(first)
                    && !matches!(
                        head.as_str(),
                        "if" | "when"
                            | "unless"
                            | "and"
                            | "or"
                            | "while"
                            | "progn"
                            | "prog1"
                            | "prog2"
                            | "catch"
                            | "unwind-protect"
                            | "save-excursion"
                            | "save-restriction"
                            | "save-current-buffer"
                            | "save-match-data"
                            | "with-current-buffer"
                            | "with-temp-buffer"
                            | "ignore-errors"
                    )
                {
                    self.out.unmodeled_calls.push((site, self.range));
                }
                let previous = self.certain;
                if known_macro {
                    self.certain = false;
                }
                self.higher_order(&head, rest);
                self.certain = previous;
            }
        }
    }

    fn higher_order(&mut self, head: &str, rest: &[Form]) {
        let functions: &[usize] = match head {
            "funcall"
            | "apply"
            | "mapcar"
            | "mapc"
            | "mapcan"
            | "mapconcat"
            | "cl-mapcar"
            | "seq-map"
            | "seq-do"
            | "seq-filter"
            | "seq-remove"
            | "seq-find"
            | "cl-remove-if"
            | "cl-remove-if-not"
            | "cl-find-if"
            | "apply-partially"
            | "funcall-interactively"
            | "call-interactively"
            | "command-execute"
            | "symbol-function"
            | "fboundp"
            | "func-arity"
            | "commandp"
            | "advice-remove"
            | "cl-some"
            | "cl-every" => &[0],
            "add-hook" | "remove-hook" | "global-set-key" | "local-set-key" => &[1],
            "advice-add" => &[0, 2],
            "define-key"
            | "keymap-set"
            | "run-at-time"
            | "run-with-timer"
            | "run-with-idle-timer" => &[2],
            _ => &[],
        };
        let variables: &[usize] = match head {
            "boundp"
            | "symbol-value"
            | "set"
            | "add-to-list"
            | "default-value"
            | "set-default"
            | "make-local-variable"
            | "make-variable-buffer-local"
            | "local-variable-p"
            | "default-boundp"
            | "add-hook"
            | "remove-hook"
            | "run-hook-with-args"
            | "run-hook-with-args-until-success"
            | "run-hook-with-args-until-failure"
            | "kill-local-variable"
            | "custom-set-default" => &[0],
            _ => &[],
        };
        let faces: &[usize] = match head {
            "face-attribute" | "set-face-attribute" | "face-foreground" | "face-background"
            | "face-spec-set" | "face-font" => &[0],
            _ => &[],
        };
        let properties: &[usize] = match head {
            "get" | "put" | "function-get" | "function-put" => &[1],
            _ => &[],
        };
        for (index, item) in rest.iter().enumerate() {
            if functions.contains(&index) {
                if let Some(site) = self.function_value(item)
                    && index == 0
                    && matches!(
                        head,
                        "funcall"
                            | "apply"
                            | "funcall-interactively"
                            | "call-interactively"
                            | "command-execute"
                            | "mapcar"
                            | "mapc"
                            | "mapcan"
                            | "mapconcat"
                            | "cl-mapcar"
                            | "seq-map"
                            | "seq-do"
                            | "seq-filter"
                            | "seq-remove"
                            | "seq-find"
                            | "cl-remove-if"
                            | "cl-remove-if-not"
                            | "cl-find-if"
                            | "cl-some"
                            | "cl-every"
                    )
                {
                    self.out.calls.push(site);
                }
            } else if variables.contains(&index) || (head == "run-hooks") {
                self.variable_value(item);
            } else if faces.contains(&index) {
                self.space_value(item, Space::Face);
            } else if properties.contains(&index) {
                self.space_value(item, Space::Property);
            } else if head == "propertize"
                && index >= 2
                && index % 2 == 0
                && rest
                    .get(index - 1)
                    .and_then(Form::quoted)
                    .and_then(|key| self.symbol(key))
                    .is_some_and(|(key, ..)| key == "face" || key == "font-lock-face")
            {
                self.space_value(item, Space::Face);
            } else {
                self.eval(item);
            }
        }
    }

    fn is_keyword(&self, form: &Form) -> bool {
        self.symbol(form)
            .is_some_and(|(name, ..)| name.starts_with(':'))
    }

    fn keyword_value<'f>(&self, forms: &'f [Form], keyword: &str) -> Option<&'f Form> {
        let mut index = 0;
        while let Some(form) = forms.get(index) {
            let (name, ..) = self.symbol(form)?;
            if !name.starts_with(':') {
                return None;
            }
            if name == keyword {
                return forms.get(index + 1);
            }
            index += 2;
        }
        None
    }

    /// Defines what `define-minor-mode` expands to: the mode function, the
    /// mode variable unless `:variable` names another place, `MODE-hook`, and
    /// `MODE-map` when the keymap is a form other than a symbol.
    fn minor_mode(&mut self, name: &Form, head: &str, variable: bool, keymap: Option<&Form>) {
        self.define(name, None, Space::Function, head, Origin::Direct, false);
        let Some((mode, ..)) = self.symbol(name) else {
            return;
        };
        let generated = Origin::Generated(head.to_owned());
        if variable {
            self.define(name, None, Space::Value, head, generated.clone(), false);
            self.specials.insert(mode.clone());
        }
        self.define(
            name,
            Some(format!("{mode}-hook")),
            Space::Value,
            head,
            generated.clone(),
            false,
        );
        let symbol_keymap = keymap.is_none_or(|form| {
            self.symbol(form).is_some()
                || matches!(form, Form::List { items, .. } if items.is_empty())
        });
        if !symbol_keymap {
            self.define(
                name,
                Some(format!("{mode}-map")),
                Space::Value,
                head,
                generated,
                false,
            );
        }
    }

    fn keyword_args(&mut self, forms: &[Form]) -> usize {
        let mut index = 0;
        while index < forms.len() {
            let Some((name, ..)) = self.symbol(&forms[index]) else {
                break;
            };
            if !name.starts_with(':') {
                break;
            }
            if let Some(value) = forms.get(index + 1) {
                match name.as_str() {
                    ":group" => self.space_value(value, Space::Group),
                    ":type" | ":options" | ":lighter" | ":tags" | ":package-version" => {}
                    _ => self.eval(value),
                }
            }
            index += 2;
        }
        index.min(forms.len())
    }

    fn pattern(&mut self, form: &Form) {
        match form {
            Form::Atom {
                kind: Kind::Symbol, ..
            } => self.bind(form, Space::Value),
            Form::Prefixed {
                prefix: Kind::Backquote,
                inner: Some(inner),
                ..
            } => self.qpattern(inner),
            Form::List { items, .. } => {
                let Some(head) = self.head(form) else { return };
                let rest = &items[1..];
                match head.as_str() {
                    "pred" => {
                        if let Some(function) = rest.first() {
                            self.predicate(function);
                        }
                    }
                    "guard" => {
                        if let Some(expr) = rest.first() {
                            self.eval(expr);
                        }
                    }
                    "and" | "or" => {
                        if head == "or" {
                            self.out.opaque.push(form.range());
                        }
                        for item in rest {
                            self.pattern(item);
                        }
                    }
                    "app" => {
                        if let Some(function) = rest.first() {
                            self.predicate(function);
                        }
                        if let Some(pattern) = rest.get(1) {
                            self.pattern(pattern);
                        }
                    }
                    "seq" => {
                        for item in rest {
                            if self
                                .symbol(item)
                                .is_some_and(|(name, ..)| name.starts_with('&'))
                            {
                                continue;
                            }
                            self.pattern(item);
                        }
                    }
                    "map" => {
                        for item in rest {
                            match item {
                                Form::List { items: entry, .. } => {
                                    if let Some(pattern) = entry.get(1) {
                                        self.pattern(pattern);
                                    }
                                    if let Some(default) = entry.get(2) {
                                        self.eval(default);
                                    }
                                }
                                _ => self.pattern(item),
                            }
                        }
                    }
                    "let" => {
                        if let Some(expr) = rest.get(1) {
                            self.eval(expr);
                        }
                        if let Some(pattern) = rest.first() {
                            self.pattern(pattern);
                        }
                    }
                    "quote" | "cl-type" | "rx" => {}
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn predicate(&mut self, form: &Form) {
        if self.symbol(form).is_some() {
            self.occurrence(form, Space::Function, Role::Reference);
        } else if let Some(items) = form.items() {
            if self.head(form).as_deref() == Some("not") {
                if let Some(inner) = items.get(1) {
                    self.predicate(inner);
                }
            } else if let Some(first) = items.first() {
                if self.symbol(first).is_some() {
                    self.function_call(first);
                } else {
                    self.eval(first);
                }
                for item in &items[1..] {
                    if self.symbol(item).is_some_and(|(name, ..)| name == "_") {
                        continue;
                    }
                    self.eval(item);
                }
            }
        } else {
            self.eval(form);
        }
    }

    fn qpattern(&mut self, form: &Form) {
        match form {
            Form::Prefixed {
                prefix: Kind::Comma,
                inner: Some(inner),
                ..
            } => self.pattern(inner),
            Form::List { items, .. } | Form::Vector { items, .. } => {
                for item in items {
                    self.qpattern(item);
                }
            }
            _ => {}
        }
    }

    fn rx(&mut self, form: &Form) {
        let Some(items) = form.items() else { return };
        match self.head(form).as_deref() {
            Some("literal" | "regexp" | "regex" | "eval") => {
                for item in &items[1..] {
                    self.eval(item);
                }
            }
            _ => {
                for item in items.iter().skip(1) {
                    self.rx(item);
                }
            }
        }
    }

    fn sections<'f>(&self, forms: &'f [Form]) -> Vec<(String, &'f [Form])> {
        let mut out = Vec::new();
        let mut index = 0;
        while index < forms.len() {
            let keyword = self
                .symbol(&forms[index])
                .filter(|(name, ..)| name.starts_with(':'));
            let Some((keyword, ..)) = keyword else {
                index += 1;
                continue;
            };
            let start = index + 1;
            let mut end = start;
            while end < forms.len()
                && !self
                    .symbol(&forms[end])
                    .is_some_and(|(name, ..)| name.starts_with(':'))
            {
                end += 1;
            }
            out.push((keyword, &forms[start..end]));
            index = end;
        }
        out
    }

    fn bind_pairs(&mut self, form: &Form) {
        match form {
            Form::List { items, .. } => {
                if let [
                    car,
                    Form::Atom {
                        kind: Kind::Dot, ..
                    },
                    cdr,
                ] = items.as_slice()
                {
                    if self.symbol(cdr).is_some() {
                        self.occurrence(cdr, Space::Function, Role::Reference);
                    } else {
                        self.function_value(cdr);
                    }
                    if !matches!(
                        car,
                        Form::Atom {
                            kind: Kind::String,
                            ..
                        }
                    ) {
                        self.bind_pairs(car);
                    }
                } else {
                    for item in items {
                        self.bind_pairs(item);
                    }
                }
            }
            Form::Prefixed {
                prefix: Kind::Function,
                ..
            } => self.eval(form),
            _ => {}
        }
    }

    fn setting(&mut self, form: &Form, space: Space) {
        let Some(items) = form.items() else { return };
        let mut items = items.iter().filter(|item| {
            !matches!(
                item,
                Form::Atom {
                    kind: Kind::Dot,
                    ..
                }
            )
        });
        if let Some(target) = items.next() {
            match target {
                Form::List { items: targets, .. } => {
                    for target in targets {
                        self.occurrence(target, space, Role::Write);
                    }
                }
                _ => {
                    self.occurrence(target, space, Role::Write);
                }
            }
        }
        if let Some(value) = items.next() {
            self.eval(value);
        }
    }

    fn package(&mut self, head: &str, rest: &[Form]) {
        if let Some(name) = rest.first() {
            self.occurrence(name, Space::Feature, Role::Reference);
        }
        for (keyword, values) in self.sections(rest.get(1..).unwrap_or_default()) {
            match keyword.as_str() {
                ":init" | ":config" | ":preface" | ":defer-config" | ":when" | ":unless"
                | ":if" | ":leaf-defer" => self.body(values),
                ":custom" | ":custom*" | ":setq" | ":setq-default" | ":pre-setq" | ":setopt" => {
                    for value in values {
                        let Some(items) = value.items() else { continue };
                        let nested = items.first().is_some_and(|first| {
                            matches!(first, Form::List { .. })
                                && (head == "use-package"
                                    || !items.iter().any(|item| {
                                        matches!(
                                            item,
                                            Form::Atom {
                                                kind: Kind::Dot,
                                                ..
                                            }
                                        )
                                    }))
                        });
                        if nested {
                            for item in items {
                                self.setting(item, Space::Value);
                            }
                        } else {
                            self.setting(value, Space::Value);
                        }
                    }
                }
                ":custom-face" => {
                    for value in values {
                        let Some(items) = value.items() else { continue };
                        if items
                            .first()
                            .is_some_and(|first| matches!(first, Form::List { .. }))
                        {
                            for item in items {
                                self.setting(item, Space::Face);
                            }
                        } else {
                            self.setting(value, Space::Face);
                        }
                    }
                }
                ":bind" | ":bind*" | ":bind-keymap" | ":bind-keymap*" | ":hook" | ":mode"
                | ":interpreter" | ":advice" => {
                    for value in values {
                        self.bind_pairs(value);
                    }
                }
                ":commands" | ":functions" | ":defun" => {
                    for value in values {
                        self.package_symbols(value, Space::Function);
                    }
                }
                ":defines" | ":defvar" => {
                    for value in values {
                        self.package_symbols(value, Space::Value);
                    }
                }
                ":after" | ":require" | ":requires" => {
                    for value in values {
                        self.package_symbols(value, Space::Feature);
                    }
                }
                _ => {}
            }
        }
    }

    fn package_symbols(&mut self, form: &Form, space: Space) {
        match form {
            Form::Atom {
                kind: Kind::Symbol, ..
            } => {
                self.occurrence(form, space, Role::Reference);
            }
            Form::List { items, .. } => {
                for item in items {
                    self.package_symbols(item, space);
                }
            }
            _ => {}
        }
    }

    fn defstruct(&mut self, rest: &[Form]) {
        let Some(spec) = rest.first() else { return };
        let (name_form, options) = match spec {
            Form::List { items, .. } => (items.first(), items.get(1..).unwrap_or_default()),
            other => (Some(other), &[][..]),
        };
        let Some(name_form) = name_form else { return };
        let Some((name, ..)) = self.symbol(name_form) else {
            return;
        };
        self.define(
            name_form,
            None,
            Space::Type,
            "cl-defstruct",
            Origin::Direct,
            false,
        );
        let generated = Origin::Generated("cl-defstruct".to_owned());
        let mut conc = format!("{name}-");
        let mut constructors: Vec<(Form, String)> = Vec::new();
        let mut default_constructor = true;
        let mut predicate = Some(format!("{name}-p"));
        let mut copier = Some(format!("copy-{name}"));
        for option in options {
            let Some(items) = option.items() else {
                continue;
            };
            let Some(key) = self.head(option) else {
                continue;
            };
            let value = items.get(1);
            let value_name = value.and_then(|value| match value {
                Form::Atom {
                    kind: Kind::String,
                    start,
                    end,
                } => Some(unescape_string(&self.text[start + 1..end - 1])),
                _ => self.symbol(value).map(|(name, ..)| name),
            });
            match key.as_str() {
                ":conc-name" => {
                    conc = match value_name.as_deref() {
                        None | Some("nil") => String::new(),
                        Some(prefix) => prefix.to_owned(),
                    };
                }
                ":constructor" => match value_name.as_deref() {
                    Some("nil") => default_constructor = false,
                    Some(constructor) => {
                        if items.len() <= 2 {
                            default_constructor = false;
                        }
                        constructors.push((
                            value.expect("a value exists").clone(),
                            constructor.to_owned(),
                        ));
                        if let Some(Form::List { items: args, .. }) = items.get(2) {
                            self.scoped(|walker| walker.args(args, ArgList::Cl));
                        }
                    }
                    None => {}
                },
                ":predicate" => predicate = value_name.filter(|name| name != "nil"),
                ":copier" => copier = value_name.filter(|name| name != "nil"),
                ":include" => {
                    if let Some(parent) = value {
                        self.occurrence(parent, Space::Type, Role::Reference);
                    }
                }
                _ => {}
            }
        }
        if default_constructor {
            self.define(
                name_form,
                Some(format!("make-{name}")),
                Space::Function,
                "cl-defstruct",
                generated.clone(),
                false,
            );
        }
        for (form, constructor) in constructors {
            self.define(
                &form,
                Some(constructor),
                Space::Function,
                "cl-defstruct",
                Origin::Direct,
                false,
            );
        }
        if let Some(predicate) = predicate {
            self.define(
                name_form,
                Some(predicate),
                Space::Function,
                "cl-defstruct",
                generated.clone(),
                false,
            );
        }
        if let Some(copier) = copier {
            self.define(
                name_form,
                Some(copier),
                Space::Function,
                "cl-defstruct",
                generated.clone(),
                false,
            );
        }
        let slots = rest.get(1..).unwrap_or_default().iter().filter(|slot| {
            !matches!(
                slot,
                Form::Atom {
                    kind: Kind::String,
                    ..
                }
            )
        });
        for slot in slots {
            let (slot_name, default) = match slot {
                Form::List { items, .. } => (items.first(), items.get(1)),
                other => (Some(other), None),
            };
            if let Some(slot_name) = slot_name
                && let Some((slot, ..)) = self.symbol(slot_name)
            {
                self.define(
                    slot_name,
                    Some(format!("{conc}{slot}")),
                    Space::Function,
                    "cl-defstruct",
                    generated.clone(),
                    false,
                );
            }
            if let Some(default) = default {
                self.eval(default);
            }
        }
    }

    fn defclass(&mut self, rest: &[Form]) {
        let Some(name) = rest.first() else { return };
        self.define(name, None, Space::Type, "defclass", Origin::Direct, false);
        if let Some(Form::List { items, .. }) = rest.get(1) {
            for parent in items {
                self.occurrence(parent, Space::Type, Role::Reference);
            }
        }
        let generated = Origin::Generated("defclass".to_owned());
        if let Some(Form::List { items: slots, .. }) = rest.get(2) {
            for slot in slots {
                let Some(parts) = slot.items() else { continue };
                let mut index = 1;
                while index + 1 < parts.len() {
                    let key = self.symbol(&parts[index]).map(|(key, ..)| key);
                    let value = &parts[index + 1];
                    match key.as_deref() {
                        Some(":accessor" | ":reader" | ":writer") => {
                            self.define(
                                value,
                                None,
                                Space::Function,
                                "defclass",
                                generated.clone(),
                                false,
                            );
                        }
                        Some(":initform") => self.eval(value),
                        _ => {}
                    }
                    index += 2;
                }
            }
        }
        self.keyword_args(rest.get(3..).unwrap_or_default());
    }

    fn register_top_level_macros(&mut self, forms: &[Form]) {
        for form in forms {
            let Some(head) = self.head(form) else {
                continue;
            };
            let rest = form
                .items()
                .and_then(|items| items.get(1..))
                .unwrap_or_default();
            if macro_definition(&head) {
                if let Some(name) = rest.first()
                    && let Some((macro_name, ..)) = self.symbol(name)
                {
                    self.macros.insert(macro_name);
                }
            } else if matches!(
                head.as_str(),
                "progn" | "eval-when-compile" | "eval-and-compile" | "with-no-warnings"
            ) {
                self.register_top_level_macros(rest);
            } else if head == "cl-eval-when" {
                self.register_top_level_macros(rest.get(1..).unwrap_or_default());
            }
        }
    }

    fn top_level(&mut self, form: &Form) {
        self.chain.clear();
        self.certain = true;
        self.scope_range = form.range();
        self.eval(form);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArgList {
    Plain,
    Cl,
    Method,
}

pub fn analyze(text: &str, tree: &Tree) -> Analysis {
    let lexical = elisp_header::lexical_cookie(text).cookie == Cookie::Lexical;
    let mut walker = Walker::new(text, lexical, shorthands(text));
    let top = forms(tree);
    walker.register_top_level_macros(&top);
    for form in &top {
        walker.top_level(form);
    }
    walker.out.shorthands = walker.shorthands;
    walker.out
}

impl Analysis {
    pub(crate) fn referenced_libraries(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut push = |raw: &str| {
            let trimmed = raw
                .strip_suffix(".el.gz")
                .or_else(|| raw.strip_suffix(".elc.gz"))
                .or_else(|| raw.strip_suffix(".elc"))
                .or_else(|| raw.strip_suffix(".el"))
                .unwrap_or(raw);
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                out.push(trimmed.to_owned());
            }
            if let Some((_, tail)) = trimmed.rsplit_once('/')
                && !tail.is_empty()
                && seen.insert(tail.to_owned())
            {
                out.push(tail.to_owned());
            }
        };
        for import in &self.imports {
            if let Some(feature) = &import.feature {
                push(feature);
            }
            push(&import.file);
        }
        for occurrence in &self.occurrences {
            if occurrence.space == Space::Feature && occurrence.role == Role::Reference {
                push(&occurrence.name);
            }
        }
        for hint in &self.library_hints {
            push(hint);
        }
        out
    }

    pub fn occurrence_at(&self, offset: usize) -> Option<&Occurrence> {
        self.occurrences
            .iter()
            .filter(|occurrence| occurrence.start <= offset && offset <= occurrence.end)
            .min_by_key(|occurrence| occurrence.end - occurrence.start)
    }

    pub fn same_identity(&self, a: &Occurrence, b: &Occurrence) -> bool {
        match (a.binder, b.binder) {
            (Some(x), Some(y)) => x == y,
            (None, None) => {
                a.name == b.name
                    && a.space == b.space
                    && b.role != Role::Quoted
                    && a.role != Role::Quoted
            }
            _ => false,
        }
    }

    pub fn related<'a>(&'a self, target: &'a Occurrence) -> impl Iterator<Item = &'a Occurrence> {
        self.occurrences
            .iter()
            .filter(move |occurrence| self.same_identity(target, occurrence))
    }
}

/// Answers `Analysis::occurrence_at` without a scan of the whole file.
pub(crate) struct OccurrenceIndex<'a> {
    /// Occurrences in start order, each with its position in the file and the
    /// largest end up to and including it.
    entries: Vec<(&'a Occurrence, usize, usize)>,
}

impl<'a> OccurrenceIndex<'a> {
    pub(crate) fn new(analysis: &'a Analysis) -> Self {
        let mut entries: Vec<_> = analysis
            .occurrences
            .iter()
            .enumerate()
            .map(|(order, occurrence)| (occurrence, order, 0))
            .collect();
        entries.sort_by_key(|(occurrence, ..)| occurrence.start);
        let mut furthest = 0;
        for (occurrence, _, end) in &mut entries {
            furthest = furthest.max(occurrence.end);
            *end = furthest;
        }
        Self { entries }
    }

    pub(crate) fn at(&self, offset: usize) -> Option<&'a Occurrence> {
        let after = self
            .entries
            .partition_point(|(occurrence, ..)| occurrence.start <= offset);
        self.entries[..after]
            .iter()
            .rev()
            .take_while(|(_, _, furthest)| offset <= *furthest)
            .filter(|(occurrence, ..)| offset <= occurrence.end)
            .min_by_key(|(occurrence, order, _)| (occurrence.end - occurrence.start, *order))
            .map(|(occurrence, ..)| *occurrence)
    }
}

pub fn can_rename_local(text: &str, tree: &Tree, offset: usize, new_name: &str) -> bool {
    let analysis = analyze(text, tree);
    let Some(target) = analysis.occurrence_at(offset) else {
        return false;
    };
    can_rename_local_at(text, tree, &analysis, target, new_name)
}

pub(crate) fn can_rename_local_at(
    text: &str,
    tree: &Tree,
    analysis: &Analysis,
    target: &Occurrence,
    new_name: &str,
) -> bool {
    can_rename_locals(text, tree, analysis, &[(target, new_name)])[0]
}

/// Checks each rename on its own, but walks the file only once.
pub(crate) fn can_rename_locals(
    text: &str,
    tree: &Tree,
    analysis: &Analysis,
    renames: &[(&Occurrence, &str)],
) -> Vec<bool> {
    let uncertain: HashSet<usize> = analysis
        .occurrences
        .iter()
        .filter(|occurrence| !occurrence.certain)
        .filter_map(|occurrence| occurrence.binder)
        .collect();
    let binders: Vec<Option<&Binder>> = renames
        .iter()
        .map(|(target, _)| {
            let binder = &analysis.binders[target.binder?];
            (!binder.dynamic && !uncertain.contains(&binder.id)).then_some(binder)
        })
        .collect();
    let lexical = analysis.lexical;
    let mut walker = Walker::new(text, lexical, analysis.shorthands.clone());
    for (binder, (_, new_name)) in binders.iter().zip(renames) {
        if let Some(binder) = binder {
            for name in [binder.name.as_str(), new_name] {
                walker.sites.entry(name.to_owned()).or_default();
            }
        }
    }
    if walker.sites.is_empty() {
        return vec![false; renames.len()];
    }
    let top = forms(tree);
    walker.register_top_level_macros(&top);
    for form in &top {
        walker.top_level(form);
    }
    binders
        .into_iter()
        .zip(renames)
        .map(|(binder, &(_, new_name))| {
            let Some(binder) = binder else {
                return false;
            };
            let mut names = vec![new_name, binder.name.as_str()];
            names.dedup();
            let sites = names
                .iter()
                .flat_map(|name| walker.sites[*name].iter().cloned())
                .collect();
            let globals: Vec<String> = names
                .into_iter()
                .filter(|name| walker.specials.contains(*name))
                .map(str::to_owned)
                .collect();
            scope_rule::can_local_rename(lexical, &globals, binder.id, new_name, sites)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analysis(text: &str) -> Analysis {
        analyze(text, &Tree::parse_str(text))
    }

    fn at(text: &str, needle: &str, nth: usize) -> usize {
        text.match_indices(needle)
            .nth(nth)
            .expect("the needle exists")
            .0
    }

    #[test]
    fn occurrence_index_agrees_with_the_scan_at_every_offset() {
        let mut texts: Vec<String> = ["tests/fixtures/sample.el", "tests/fixtures/scope"]
            .iter()
            .flat_map(|path| match std::fs::read_dir(path) {
                Ok(entries) => entries.map(|entry| entry.unwrap().path()).collect(),
                Err(_) => vec![std::path::PathBuf::from(path)],
            })
            .filter(|path| path.extension().is_some_and(|extension| extension == "el"))
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        assert!(texts.len() > 1);
        texts.push("(let ((a 1)) `(,a,a) (a)a'a)".into());
        for text in texts {
            let analysis = analysis(&text);
            let index = OccurrenceIndex::new(&analysis);
            for offset in 0..=text.len() + 1 {
                let same = match (index.at(offset), analysis.occurrence_at(offset)) {
                    (Some(a), Some(b)) => std::ptr::eq(a, b),
                    (a, b) => a.is_none() && b.is_none(),
                };
                assert!(same, "offset {offset}");
            }
        }
        // Nested and equal ranges: the smallest wins, then the first in file order.
        let site = |start, end| Occurrence {
            start,
            end,
            surface: String::new(),
            name: String::new(),
            space: Space::Value,
            role: Role::Reference,
            binder: None,
            dynamic: false,
            certain: true,
        };
        let nested = Analysis {
            occurrences: [(4, 6), (0, 20), (4, 6), (2, 4), (12, 14), (0, 3)]
                .map(|(start, end)| site(start, end))
                .into(),
            ..Analysis::default()
        };
        let index = OccurrenceIndex::new(&nested);
        for offset in 0..=21 {
            assert_eq!(
                index.at(offset).map(std::ptr::from_ref),
                nested.occurrence_at(offset).map(std::ptr::from_ref),
                "offset {offset}"
            );
        }
    }

    #[test]
    fn batched_renames_agree_with_single_renames() {
        let text = ";; -*- lexical-binding: t -*-\n(defvar special 1)\n\
                    (let ((a 1) (b 2)) (let ((_a 3) (special 4)) (list a b)))\n\
                    (let ((a 1)) (let ((_b 2)) a))\n(lambda (b) (lambda (_b) b))\n";
        let tree = Tree::parse_str(text);
        let analysis = analyze(text, &tree);
        let targets: Vec<(&Occurrence, String)> = analysis
            .occurrences
            .iter()
            .flat_map(|site| {
                let new = [format!("_{}", site.name), "special".into(), "z".into()];
                new.map(|name| (site, name))
            })
            .collect();
        let renames: Vec<_> = targets.iter().map(|(t, n)| (*t, n.as_str())).collect();
        let batch = can_rename_locals(text, &tree, &analysis, &renames);
        for (&(target, name), accepted) in renames.iter().zip(&batch) {
            let single = can_rename_local_at(text, &tree, &analysis, target, name);
            assert_eq!(*accepted, single, "{} to {name}", target.name);
        }
        assert!(batch.contains(&true) && batch.contains(&false));
        assert!(can_rename_locals(text, &tree, &analysis, &[]).is_empty());
    }

    #[test]
    fn lisp2_namespaces_are_kept_apart() {
        let text =
            ";; -*- lexical-binding: t -*-\n(defun f () nil)\n(let ((f 1)) (list f (f) #'f 'f))\n";
        let analysis = analysis(text);
        let binder = analysis.occurrence_at(at(text, "f 1", 0)).unwrap();
        assert_eq!(binder.role, Role::Binding);
        let value = analysis.occurrence_at(at(text, "f (f)", 0)).unwrap();
        assert_eq!(value.binder, binder.binder);
        let call = analysis.occurrence_at(at(text, "f)", 0)).unwrap();
        assert_eq!(call.space, Space::Function);
        assert_eq!(call.binder, None);
        let sharp = analysis.occurrence_at(at(text, "#'f", 0) + 2).unwrap();
        assert_eq!(sharp.space, Space::Function);
        let quoted = analysis.occurrence_at(at(text, "'f)", 0) + 1).unwrap();
        assert_eq!(quoted.role, Role::Quoted);
        let related: Vec<_> = analysis.related(binder).map(|o| o.start).collect();
        assert_eq!(related.len(), 2);
        let function: Vec<_> = analysis.related(call).map(|o| o.role).collect();
        assert_eq!(
            function,
            vec![Role::Definition, Role::Reference, Role::Reference]
        );
    }

    #[test]
    fn dynamic_files_and_special_declarations_make_bindings_dynamic() {
        let dynamic = analysis("(let ((x 1)) x)");
        assert!(dynamic.binders[0].dynamic);
        let text = ";; -*- lexical-binding: t -*-\n(defvar y 1)\n(let ((x 1) (y 2)) (defvar z) (let ((z 3)) (list x y z)))\n";
        let lexical = analysis(text);
        let flags: Vec<_> = lexical
            .binders
            .iter()
            .map(|b| (b.name.as_str(), b.dynamic))
            .collect();
        assert_eq!(flags, vec![("x", false), ("y", true), ("z", true)]);
    }

    #[test]
    fn macros_generate_definitions() {
        let text = r#";; -*- lexical-binding: t -*-
(cl-defstruct (point (:constructor point-create) (:conc-name pt-)) x (y 0))
(define-minor-mode demo-mode "Doc." :lighter " D" (message "%s" demo-mode))
(define-minor-mode keyed-mode "Doc." :keymap `(([remap vc-diff] . ignore)))
(define-minor-mode shared-mode "Doc." :keymap demo-shared-map)
(define-minor-mode legacy-mode "Doc." nil " L" (make-sparse-keymap))
(define-minor-mode placed-mode "Doc." :variable (point) :keymap nil)
(define-globalized-minor-mode global-keyed-mode keyed-mode keyed-turn-on :predicate t)
(define-derived-mode child-mode prog-mode "Child")
(defclass shape () ((area :initarg :area :accessor shape-area)))
(defalias 'demo-alias #'point-create)
(declare-function external-fn "ext")
(ert-deftest demo-test () (should (pt-x (point-create :x 1))))
(cl-defmethod describe ((s shape) &optional verbose) (list s verbose))
"#;
        let analysis = analysis(text);
        let mut names: Vec<_> = analysis
            .definitions
            .iter()
            .map(|d| (d.name.as_str(), d.space))
            .collect();
        names.sort_by_key(|(name, _)| *name);
        for expected in [
            ("point", Space::Type),
            ("point-create", Space::Function),
            ("point-p", Space::Function),
            ("pt-x", Space::Function),
            ("pt-y", Space::Function),
            ("copy-point", Space::Function),
            ("demo-mode", Space::Function),
            ("demo-mode", Space::Value),
            ("demo-mode-hook", Space::Value),
            ("keyed-mode-map", Space::Value),
            ("legacy-mode-map", Space::Value),
            ("placed-mode", Space::Function),
            ("placed-mode-hook", Space::Value),
            ("global-keyed-mode", Space::Function),
            ("global-keyed-mode", Space::Value),
            ("global-keyed-mode-hook", Space::Value),
            ("global-keyed-modes", Space::Value),
            ("child-mode", Space::Function),
            ("child-mode-map", Space::Value),
            ("shape", Space::Type),
            ("shape-area", Space::Function),
            ("demo-alias", Space::Function),
            ("external-fn", Space::Function),
            ("demo-test", Space::Test),
            ("describe", Space::Function),
        ] {
            assert!(
                names.contains(&expected),
                "{expected:?} missing from {names:?}"
            );
        }
        assert!(!names.contains(&("make-point", Space::Function)));
        for absent in [
            "demo-mode-map",
            "shared-mode-map",
            "placed-mode-map",
            "global-keyed-mode-map",
            "demo-mode-on-hook",
        ] {
            assert!(
                !names.contains(&(absent, Space::Value)),
                "{absent} should not be defined"
            );
        }
        assert!(!names.contains(&("placed-mode", Space::Value)));
        let turn_on = analysis
            .occurrence_at(at(text, "keyed-turn-on", 0))
            .unwrap();
        assert_eq!(turn_on.space, Space::Function);
        let local_mode = analysis
            .occurrence_at(at(text, "keyed-mode keyed-turn-on", 0))
            .unwrap();
        assert_eq!(local_mode.space, Space::Function);
        let parent = analysis.occurrence_at(at(text, "prog-mode", 0)).unwrap();
        assert_eq!(parent.space, Space::Function);
        let verbose = analysis.occurrence_at(at(text, "verbose)", 0)).unwrap();
        assert_eq!(
            verbose.binder,
            analysis
                .occurrence_at(at(text, "verbose", 0))
                .unwrap()
                .binder
        );
    }

    #[test]
    fn pattern_and_literal_positions_are_not_evaluated() {
        let text = r#";; -*- lexical-binding: t -*-
(pcase value (`(,head . ,tail) (list head tail)) ((pred stringp) 'str) (_ nil))
(rx (or "a" digit) (literal suffix))
(leaf foo :custom ((foo-var . 1)) :bind (("C-c x" . foo-command)) :config (foo-setup))
"#;
        let analysis = analysis(text);
        let head = analysis.occurrence_at(at(text, "head tail", 0)).unwrap();
        assert!(head.binder.is_some());
        let digit = analysis.occurrence_at(at(text, "digit", 0));
        assert!(digit.is_none());
        let suffix = analysis.occurrence_at(at(text, "suffix", 0)).unwrap();
        assert_eq!(suffix.space, Space::Value);
        let pred = analysis.occurrence_at(at(text, "stringp", 0)).unwrap();
        assert_eq!(pred.space, Space::Function);
        let command = analysis.occurrence_at(at(text, "foo-command", 0)).unwrap();
        assert_eq!(command.space, Space::Function);
        let var = analysis.occurrence_at(at(text, "foo-var", 0)).unwrap();
        assert_eq!((var.space, var.role), (Space::Value, Role::Write));
    }

    #[test]
    fn shorthands_expand_symbol_names() {
        let text = ";; -*- lexical-binding: t -*-\n(defun s-foo () (s-bar) (#_s-baz))\n;; Local Variables:\n;; read-symbol-shorthands: ((\"s-\" . \"long-\"))\n;; End:\n";
        let analysis = analysis(text);
        let names: Vec<_> = analysis
            .occurrences
            .iter()
            .map(|o| o.name.as_str())
            .collect();
        assert_eq!(names, vec!["long-foo", "long-bar", "s-baz"]);
        assert_eq!(analysis.occurrences[0].surface, "s-foo");
    }

    #[test]
    fn local_rename_rejects_capture() {
        let text = ";; -*- lexical-binding: t -*-\n(defvar special 1)\n(let ((x 1)) (let ((y 2)) (list x y)))\n";
        let tree = Tree::parse_str(text);
        let x = at(text, "x 1", 0);
        assert!(can_rename_local(text, &tree, x, "z"));
        assert!(!can_rename_local(text, &tree, x, "y"));
        assert!(!can_rename_local(text, &tree, x, "special"));
        let dynamic = "(let ((x 1)) x)";
        assert!(!can_rename_local(
            dynamic,
            &Tree::parse_str(dynamic),
            7,
            "z"
        ));
    }
}

use std::collections::BTreeMap;

use crate::analysis::{Analysis, Role, Space};
use crate::catalog::Kind;

pub const TOKEN_TYPES: &[&str] = &[
    "function",
    "macro",
    "keyword",
    "variable",
    "parameter",
    "namespace",
    "type",
    "enumMember",
    "decorator",
];

pub const TOKEN_MODIFIERS: &[&str] = &[
    "declaration",
    "definition",
    "readonly",
    "modification",
    "defaultLibrary",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub start: usize,
    pub end: usize,
    pub role: &'static str,
    pub binder: Option<usize>,
    pub name: String,
    pub write: bool,
}

pub trait Environment {
    fn kind(&self, name: &str) -> Option<Kind>;
    fn special(&self, name: &str) -> bool;
    fn knows_everything(&self) -> bool;
    fn builtin(&self, name: &str, space: Space) -> bool;
}

const NON_LOCAL_EXITS: &[&str] = &[
    "throw",
    "signal",
    "kill-emacs",
    "abort-recursive-edit",
    "top-level",
    "exit-recursive-edit",
    "tty-frame-restack",
    "error",
    "user-error",
    "minibuffer-quit-recursive-edit",
    "exit-minibuffer",
];

fn head_role(name: &str, kind: Option<Kind>, complete: bool) -> &'static str {
    match kind {
        Some(Kind::Function | Kind::Subr) if NON_LOCAL_EXITS.contains(&name) => "non-local-exit",
        Some(Kind::SpecialForm) => "special-form",
        Some(Kind::Macro) => "macro",
        Some(Kind::Function | Kind::Subr) => "function",
        None if complete => "unknown",
        None => "function",
    }
}

fn local_kind(analysis: &Analysis, name: &str) -> Option<Kind> {
    analysis
        .definitions
        .iter()
        .filter(|definition| definition.space == Space::Function && definition.name == name)
        .map(|definition| {
            if definition.kind.contains("macro") && definition.kind != "define-compiler-macro" {
                Kind::Macro
            } else {
                Kind::Function
            }
        })
        .next()
}

pub fn kind_of(analysis: &Analysis, env: &dyn Environment, name: &str) -> Option<Kind> {
    local_kind(analysis, name).or_else(|| env.kind(name))
}

pub fn roles(text: &str, analysis: &Analysis, env: &dyn Environment) -> Vec<Token> {
    let mut tokens: BTreeMap<usize, Token> = BTreeMap::new();
    let shadowing = |binder: usize| {
        let binder = &analysis.binders[binder];
        binder.space == Space::Value
            && ((binder.dynamic && analysis.lexical)
                || env.special(&binder.name)
                || analysis.definitions.iter().any(|definition| {
                    definition.space == Space::Value
                        && !definition.declaration
                        && definition.name == binder.name
                }))
    };
    for occurrence in &analysis.occurrences {
        let role = match (occurrence.space, occurrence.role) {
            (_, Role::Quoted) => continue,
            (Space::Function, Role::Definition) => {
                let kind = analysis
                    .definitions
                    .iter()
                    .find(|definition| {
                        definition.selection == (occurrence.start, occurrence.end)
                            && definition.space == Space::Function
                    })
                    .map(|definition| definition.kind.as_str())
                    .unwrap_or_default();
                if kind.contains("macro") {
                    "defmacro"
                } else {
                    "defun"
                }
            }
            (Space::Function, Role::Binding) => "function",
            (Space::Function, _) if occurrence.binder.is_some() => "function",
            (Space::Function, _) => match kind_of(analysis, env, &occurrence.name) {
                Some(Kind::Macro) => "macro",
                Some(Kind::SpecialForm) => "special-form",
                _ => "function",
            },
            (Space::Value, Role::Definition) => "defvar",
            (Space::Value, Role::Declaration) => "special-variable-declaration",
            (Space::Value, Role::Binding) => match occurrence.binder {
                Some(binder) if shadowing(binder) => "shadowing-variable",
                _ => "binding-variable",
            },
            (Space::Value, _) => match occurrence.binder {
                Some(binder) if shadowing(binder) => "shadowed-variable",
                Some(_) => "bound-variable",
                None => "free-variable",
            },
            (Space::Feature, Role::Definition) => "deffeature",
            (Space::Feature, _) => "feature",
            (Space::Face, Role::Definition) => "defface",
            (Space::Face, _) => "face",
            (Space::Type, Role::Definition) => "deftype",
            (Space::Type, _) => "type",
            (Space::Group, Role::Definition) => "defgroup",
            (Space::Group, _) => "group",
            (Space::Test, _) => "ert-test",
            (Space::Property, _) => continue,
        };
        let binder = occurrence
            .binder
            .map(|binder| analysis.binders[binder].start);
        tokens.insert(
            occurrence.start,
            Token {
                start: occurrence.start,
                end: occurrence.end,
                role,
                binder,
                name: occurrence.name.clone(),
                write: occurrence.role == Role::Write,
            },
        );
    }
    let complete = env.knows_everything();
    for &(start, end) in &analysis.heads {
        let Some((resolved, _)) =
            crate::analysis::symbol_name(&text[start..end], &analysis.shorthands)
        else {
            continue;
        };
        let role = match tokens.get(&start) {
            Some(token) if token.binder.is_some() => continue,
            Some(token) => head_role(&token.name, kind_of(analysis, env, &token.name), complete),
            None => head_role(&resolved, kind_of(analysis, env, &resolved), complete),
        };
        let name = tokens
            .get(&start)
            .map_or(resolved, |token| token.name.clone());
        tokens.insert(
            start,
            Token {
                start,
                end,
                role,
                binder: None,
                name,
                write: false,
            },
        );
    }
    let extra = analysis
        .constants
        .iter()
        .map(|&(start, end)| (start, end, "constant"))
        .chain(
            analysis
                .ampersands
                .iter()
                .map(|&(start, end)| (start, end, "ampersand")),
        )
        .chain(analysis.symbols.iter().copied());
    for (start, end, role) in extra {
        tokens.entry(start).or_insert_with(|| Token {
            start,
            end,
            role,
            binder: None,
            name: text[start..end].to_owned(),
            write: false,
        });
    }
    tokens.into_values().collect()
}

pub fn lsp_type(token: &Token, env: &dyn Environment) -> (u32, u32) {
    let index = |name: &str| {
        TOKEN_TYPES
            .iter()
            .position(|candidate| *candidate == name)
            .expect("the token type is in the legend") as u32
    };
    let bit = |name: &str| {
        1u32 << TOKEN_MODIFIERS
            .iter()
            .position(|candidate| *candidate == name)
            .expect("the modifier is in the legend")
    };
    let (kind, mut modifiers) = match token.role {
        "defun" => (index("function"), bit("definition") | bit("declaration")),
        "function" | "unknown" | "non-local-exit" | "ert-test" => (index("function"), 0),
        "defmacro" => (index("macro"), bit("definition") | bit("declaration")),
        "macro" => (index("macro"), 0),
        "special-form" | "ampersand" => (index("keyword"), 0),
        "defvar" => (index("variable"), bit("definition") | bit("declaration")),
        "special-variable-declaration" => (index("variable"), bit("declaration")),
        "free-variable" | "shadowed-variable" => (index("variable"), 0),
        "shadowing-variable" => (index("variable"), bit("declaration")),
        "binding-variable" => (index("parameter"), bit("declaration")),
        "bound-variable" => (index("parameter"), 0),
        "deffeature" | "defgroup" => (index("namespace"), bit("definition")),
        "feature" | "group" => (index("namespace"), 0),
        "deftype" => (index("type"), bit("definition")),
        "type" | "condition" | "throw-tag" => (index("type"), 0),
        "defface" => (index("decorator"), bit("definition")),
        "face" => (index("decorator"), 0),
        _ => (index("enumMember"), bit("readonly")),
    };
    if token.write {
        modifiers |= bit("modification");
    }
    let space = match token.role {
        "function" | "macro" | "special-form" | "non-local-exit" => Some(Space::Function),
        "free-variable" | "shadowed-variable" | "shadowing-variable" => Some(Space::Value),
        _ => None,
    };
    if let Some(space) = space
        && env.builtin(&token.name, space)
    {
        modifiers |= bit("defaultLibrary");
    }
    (kind, modifiers)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::Value;

    use super::*;
    use crate::analysis::analyze;
    use crate::syntax::Tree;

    struct Heads(HashMap<String, Kind>);

    impl Environment for Heads {
        fn kind(&self, name: &str) -> Option<Kind> {
            self.0.get(name).copied()
        }

        fn special(&self, name: &str) -> bool {
            matches!(name, "case-fold-search" | "load-path")
        }

        fn knows_everything(&self) -> bool {
            true
        }

        fn builtin(&self, name: &str, _space: Space) -> bool {
            self.0.contains_key(name)
        }
    }

    fn char_pos(text: &str, offset: usize) -> u64 {
        text[..offset].chars().count() as u64 + 1
    }

    #[test]
    fn roles_agree_with_emacs_elisp_scope() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scope");
        let expected: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("expected.json")).unwrap())
                .unwrap();
        let heads = Heads(
            expected["heads"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(name, kind)| {
                    let kind = match kind.as_str().unwrap() {
                        "special-form" => Kind::SpecialForm,
                        "macro" => Kind::Macro,
                        _ => Kind::Function,
                    };
                    (name.clone(), kind)
                })
                .collect(),
        );
        let mut compared = 0;
        let mut extras = Vec::new();
        for (file, reports) in expected["files"].as_object().unwrap() {
            let text = std::fs::read_to_string(dir.join(file)).unwrap();
            let tree = Tree::parse_str(&text);
            let analysis = analyze(&text, &tree);
            let tokens = roles(&text, &analysis, &heads);
            let ours: HashMap<u64, (&str, Option<u64>, &str)> = tokens
                .iter()
                .map(|token| {
                    (
                        char_pos(&text, token.start),
                        (
                            token.role,
                            token.binder.map(|binder| char_pos(&text, binder)),
                            &text[token.start..token.end],
                        ),
                    )
                })
                .collect();
            let mut theirs = std::collections::HashSet::new();
            for report in reports.as_array().unwrap() {
                let pos = report["pos"].as_u64().unwrap();
                theirs.insert(pos);
                let role = report["role"].as_str().unwrap();
                let def = report["def"].as_u64();
                let name = report["name"].as_str().unwrap();
                assert_eq!(
                    ours.get(&pos).map(|(role, def, name)| (*role, *def, *name)),
                    Some((role, def, name)),
                    "{file} at {pos}"
                );
                compared += 1;
            }
            for token in &tokens {
                let pos = char_pos(&text, token.start);
                if !theirs.contains(&pos) {
                    extras.push(format!("{file}:{pos}:{}:{}", token.role, token.name));
                }
            }
        }
        assert!(compared > 50, "only {compared} positions were compared");
        let pinned: Vec<&str> = include_str!("../tests/fixtures/scope/extras.txt")
            .lines()
            .collect();
        assert_eq!(extras, pinned);
    }

    #[test]
    fn roles_resolve_shorthands_and_inhibit_prefix_for_calls_and_modeled_heads() {
        let text = ";;; -*- lexical-binding: t -*-\n\
                    (defun d-run (x)\n\
                      (d-fn x)\n\
                      (#_d-fn x)\n\
                      (wl-let ((a x)) a)\n\
                      (#_when-let ((b x)) b)\n\
                      (when-let x))\n\
                    ;; Local Variables:\n\
                    ;; read-symbol-shorthands: ((\"d-\" . \"my-\") (\"wl-\" . \"when-\") (\"when-\" . \"custom-when-\"))\n\
                    ;; End:\n";
        let tree = Tree::parse_str(text);
        let analysis = analyze(text, &tree);
        let heads = Heads(HashMap::from([
            ("my-fn".to_owned(), Kind::Function),
            ("d-fn".to_owned(), Kind::Macro),
            ("when-let".to_owned(), Kind::Macro),
            ("custom-when-let".to_owned(), Kind::Function),
        ]));
        let tokens = roles(text, &analysis, &heads);
        let lookup = |needle: &str| -> (&str, &str) {
            let start = text.find(needle).unwrap() + 1;
            let tok = tokens.iter().find(|token| token.start == start).unwrap();
            (tok.role, tok.name.as_str())
        };
        assert_eq!(lookup("(d-fn x)"), ("function", "my-fn"));
        assert_eq!(lookup("(#_d-fn x)"), ("macro", "d-fn"));
        assert_eq!(lookup("(wl-let "), ("macro", "when-let"));
        assert_eq!(lookup("(#_when-let "), ("macro", "when-let"));
        assert_eq!(lookup("(when-let x)"), ("function", "custom-when-let"));
    }
}

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

fn main() {
    leanfran_build::Builder::new().compile().unwrap();
    package_lint_tables();
}

enum Sexp {
    Symbol(String),
    List(Vec<Sexp>),
}

impl Sexp {
    fn list(&self) -> &[Sexp] {
        match self {
            Sexp::List(items) => items,
            Sexp::Symbol(name) => panic!("expected a list, found `{name}`"),
        }
    }

    fn symbol(&self) -> &str {
        match self {
            Sexp::Symbol(name) => name,
            Sexp::List(_) => panic!("expected a symbol, found a list"),
        }
    }
}

/// Reads the subset of the Emacs Lisp reader used by the package-lint data:
/// lists, symbols with backslash escapes and line comments.
fn read(text: &str) -> Sexp {
    fn skip(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
        while let Some(&c) = chars.peek() {
            if c == ';' {
                while chars.next().is_some_and(|c| c != '\n') {}
            } else if c.is_whitespace() {
                chars.next();
            } else {
                break;
            }
        }
    }
    fn form(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Sexp {
        skip(chars);
        match chars.next().expect("unexpected end of data") {
            '(' => {
                let mut items = Vec::new();
                loop {
                    skip(chars);
                    if chars.peek() == Some(&')') {
                        chars.next();
                        return Sexp::List(items);
                    }
                    items.push(form(chars));
                }
            }
            ')' => panic!("unexpected `)`"),
            first => {
                let mut name = String::new();
                let mut next = Some(first);
                while let Some(c) = next {
                    if c == '\\' {
                        name.push(chars.next().expect("escape at end of data"));
                    } else {
                        assert!(
                            !matches!(c, '"' | '\'' | '`' | ',' | '#' | '?' | '[')
                                || !name.is_empty(),
                            "unsupported syntax `{c}`"
                        );
                        name.push(c);
                    }
                    next = chars.next_if(|&c| !(c.is_whitespace() || matches!(c, '(' | ')' | ';')));
                }
                Sexp::Symbol(name)
            }
        }
    }
    let mut chars = text.chars().peekable();
    let out = form(&mut chars);
    skip(&mut chars);
    assert!(chars.next().is_none(), "trailing data");
    out
}

fn table(out: &mut String, name: &str, entries: &BTreeMap<String, u8>) {
    let mut names = String::new();
    let mut offsets = String::from("0");
    let mut versions = String::new();
    for (symbol, version) in entries {
        names.push_str(symbol);
        write!(offsets, ",{}", names.len()).unwrap();
        write!(versions, "{version},").unwrap();
    }
    writeln!(
        out,
        "pub(super) static {name}: Table = Table {{ names: {names:?}, offsets: &[{offsets}], versions: &[{versions}] }};"
    )
    .unwrap();
}

fn package_lint_tables() {
    let dir = Path::new("data/package-lint");
    let changes = dir.join("stdlib-changes");
    let compat = dir.join("compat-symbols");
    println!("cargo:rerun-if-changed={}", changes.display());
    println!("cargo:rerun-if-changed={}", compat.display());

    let mut releases: Vec<(u16, u16)> = Vec::new();
    let mut added: [BTreeMap<String, u8>; 3] = Default::default();
    for release in read(&fs::read_to_string(&changes).unwrap()).list() {
        let [version, sections @ ..] = release.list() else {
            panic!("empty release entry");
        };
        let parts: Vec<u16> = version
            .list()
            .iter()
            .map(|part| part.symbol().parse().unwrap())
            .collect();
        let [major, minor] = parts[..] else {
            panic!("unexpected version {parts:?}");
        };
        assert!(
            releases.last().is_none_or(|&last| last < (major, minor)),
            "releases must be in ascending order"
        );
        let index = u8::try_from(releases.len()).unwrap();
        releases.push((major, minor));
        for section in sections {
            let [kind, changes @ ..] = section.list() else {
                panic!("empty section");
            };
            let slot = match kind.symbol() {
                "functions" => 0,
                "variables" => 1,
                "features" => 2,
                other => panic!("unknown section `{other}`"),
            };
            for change in changes {
                let [action, symbols @ ..] = change.list() else {
                    panic!("empty change list");
                };
                if action.symbol() != "added" {
                    continue;
                }
                // A later addition follows a removal, so the newest addition
                // starts the range of releases that still provide the symbol.
                for symbol in symbols {
                    added[slot].insert(symbol.symbol().to_owned(), index);
                }
            }
        }
    }

    let compat_data = read(&fs::read_to_string(&compat).unwrap());
    let [variables, functions @ ..] = compat_data.list() else {
        panic!("empty compat data");
    };
    let members = |symbols: &[Sexp]| -> BTreeMap<String, u8> {
        symbols
            .iter()
            .map(|symbol| (symbol.symbol().to_owned(), 0))
            .collect()
    };

    let mut out = String::from("// Generated by build.rs from data/package-lint.\n");
    let list: Vec<String> = releases
        .iter()
        .map(|(major, minor)| format!("({major},{minor})"))
        .collect();
    writeln!(
        out,
        "pub(super) static RELEASES: &[(u16, u16)] = &[{}];",
        list.join(",")
    )
    .unwrap();
    table(&mut out, "FUNCTIONS", &added[0]);
    table(&mut out, "VARIABLES", &added[1]);
    table(&mut out, "FEATURES", &added[2]);
    table(&mut out, "COMPAT_VARIABLES", &members(variables.list()));
    table(&mut out, "COMPAT_FUNCTIONS", &members(functions));
    let target = Path::new(&env::var("OUT_DIR").unwrap()).join("package_lint.rs");
    fs::write(target, out).unwrap();
}

//! The `emacs-version-requirement` diagnostic.
//!
//! A file that declares `(emacs "VERSION")` in its own `Package-Requires`
//! header must not need a newer Emacs. The tables come from package-lint's
//! `data/stdlib-changes` and `data/compat-symbols`, which `build.rs` compiles
//! into sorted name tables.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::OnceLock;

use crate::analysis::{Form, Role, Space, forms, symbol_name};
use crate::intel::{View, string_value};
use crate::syntax::{Kind, Tree};

pub(crate) struct Table {
    names: &'static str,
    offsets: &'static [u32],
    versions: &'static [u8],
}

mod tables {
    use super::Table;
    include!(concat!(env!("OUT_DIR"), "/package_lint.rs"));
}

impl Table {
    fn len(&self) -> usize {
        self.offsets.len() - 1
    }

    fn name(&self, index: usize) -> &'static str {
        &self.names[self.offsets[index] as usize..self.offsets[index + 1] as usize]
    }

    fn find(&self, name: &str) -> Option<usize> {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            match self.name(middle).cmp(name) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return Some(middle),
            }
        }
        None
    }

    fn contains(&self, name: &str) -> bool {
        self.find(name).is_some()
    }
}

/// A multiplicative hash for the short symbol names of the release index.
#[derive(Default)]
struct NameHasher(u64);

impl Hasher for NameHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(word))
                .wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
        }
    }

    fn write_u8(&mut self, byte: u8) {
        self.write(&[byte]);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

const ABSENT: u8 = u8::MAX;

type Index = HashMap<&'static str, [u8; 3], BuildHasherDefault<NameHasher>>;

/// The release indices of every name for the function, variable and
/// feature spaces. It is built on the first check of a file with a
/// `Package-Requires` header.
fn index() -> &'static Index {
    static INDEX: OnceLock<Index> = OnceLock::new();
    INDEX.get_or_init(|| {
        let tables = [&tables::FUNCTIONS, &tables::VARIABLES, &tables::FEATURES];
        let mut index = Index::with_capacity_and_hasher(
            tables::FUNCTIONS.len() + tables::VARIABLES.len(),
            BuildHasherDefault::default(),
        );
        for (slot, table) in tables.into_iter().enumerate() {
            for entry in 0..table.len() {
                index.entry(table.name(entry)).or_insert([ABSENT; 3])[slot] = table.versions[entry];
            }
        }
        index
    })
}

/// The release from which Emacs provides `name` in `space`, according to
/// package-lint. A name that was removed and added again reports the
/// latest addition.
pub(crate) fn added(space: Space, name: &str) -> Option<(u16, u16)> {
    let slot = match space {
        Space::Function => 0,
        Space::Value => 1,
        Space::Feature => 2,
        _ => return None,
    };
    let release = index().get(name)?[slot];
    (release != ABSENT).then(|| tables::RELEASES[usize::from(release)])
}

/// `symbol_name` without an allocation for plain symbols.
fn fast_name<'t>(surface: &'t str, shorthands: &[(String, String)]) -> Option<Cow<'t, str>> {
    if shorthands.is_empty() && !surface.starts_with('#') && !surface.contains('\\') {
        return Some(Cow::Borrowed(surface));
    }
    symbol_name(surface, shorthands).map(|(name, _)| Cow::Owned(name))
}

/// Whether the `compat` package provides `name` in `space`.
fn compat(space: Space, name: &str) -> bool {
    match space {
        Space::Function => tables::COMPAT_FUNCTIONS.contains(name),
        Space::Value => tables::COMPAT_VARIABLES.contains(name),
        _ => false,
    }
}

/// An Emacs version as `version-to-list` returns it for dotted numbers.
pub(crate) type Version = Vec<u32>;

fn version(text: &str) -> Option<Version> {
    text.split('.').map(|part| part.parse().ok()).collect()
}

/// `version-list-<` against a release from the tables. A declared major
/// version alone, such as `"25"`, stands for its first release, `25.1`,
/// because no `N.0` release exists.
fn older(declared: &[u32], release: (u16, u16)) -> bool {
    let first;
    let declared = if let [major] = declared {
        first = [*major, 1];
        &first[..]
    } else {
        declared
    };
    let release = [u32::from(release.0), u32::from(release.1)];
    for index in 0..declared.len().max(2) {
        let a = declared.get(index).copied().unwrap_or(0);
        let b = release.get(index).copied().unwrap_or(0);
        if a != b {
            return a < b;
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Requires {
    /// The `emacs` version string as written.
    pub emacs_text: String,
    pub emacs: Version,
    /// Other dependencies with their parsed version when it is a dotted
    /// number string.
    pub packages: Vec<(String, Option<Version>)>,
}

fn strip_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// `^;;;;* \(Code\):[ \t]*$` from `lm-get-header-re` with `case-fold-search`.
pub(crate) fn code_marker(line: &str) -> bool {
    let Some(rest) = line.strip_prefix(";;;") else {
        return false;
    };
    let rest = rest.trim_start_matches(';');
    rest.strip_prefix(' ')
        .and_then(|rest| {
            rest.get(..5)
                .filter(|word| word.eq_ignore_ascii_case("code:"))
        })
        .is_some_and(|_| rest[6..].trim_start_matches([' ', '\t']).is_empty())
}

/// The value of the header line `name` as `lm-header` reads it, in any case.
/// `Some(None)` marks a header line whose value is empty, which ends the
/// search without a value.
pub(crate) fn header_value<'t>(line: &'t str, name: &str) -> Option<Option<&'t str>> {
    let rest = line.trim_start_matches(';');
    if rest.len() == line.len() {
        return None;
    }
    let after = rest.trim_start_matches([' ', '\t']);
    if after.len() == rest.len() {
        return None;
    }
    let after = after.strip_prefix("@(#)").unwrap_or(after);
    let after = after.trim_start_matches([' ', '\t']);
    let (dollar, after) = match after.strip_prefix('$') {
        Some(after) => (true, after),
        None => (false, after),
    };
    if !after
        .get(..name.len())
        .is_some_and(|found| found.eq_ignore_ascii_case(name))
    {
        return None;
    }
    let value = after[name.len()..]
        .trim_start_matches([' ', '\t'])
        .strip_prefix(':')?
        .trim_start_matches([' ', '\t']);
    let value = if dollar {
        value.split('$').next().unwrap_or_default()
    } else {
        value
    };
    Some((!value.is_empty()).then_some(value))
}

/// A continuation line of `lm-header-multiline`:
/// `^;+\(\t\|[\t\s]\{2,\}\)\(.+\)`.
pub(crate) fn continuation(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(';');
    if rest.len() == line.len() {
        return None;
    }
    let blank = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    let matches = (rest.starts_with('\t') && rest.len() >= 2) || (blank >= 2 && rest.len() >= 3);
    matches.then_some(rest)
}

/// The lines of `(lm-header-multiline "package-requires")`. The search
/// stops at the `;;; Code:` marker as `lm-header` bounds it with
/// `lm-code-start`.
fn header_lines(text: &str) -> Option<Vec<&str>> {
    let mut lines = text.split('\n').map(strip_cr);
    while let Some(line) = lines.next() {
        if !line.starts_with(';') {
            continue;
        }
        if code_marker(line) {
            return None;
        }
        if let Some(value) = header_value(line, "package-requires") {
            let mut out = vec![value?];
            out.extend(lines.map_while(continuation));
            return Some(out);
        }
    }
    None
}

/// Reads `Package-Requires` like `lm-package-requires`: the header lines
/// are joined with spaces and the first expression is read. The result is
/// `None` without a header, when the first expression is not a valid list,
/// or without an `emacs` entry whose version is a dotted number string.
pub(crate) fn package_requires(text: &str) -> Option<Requires> {
    let joined = header_lines(text)?.join(" ");
    let tree = Tree::parse_str(&joined);
    let node = tree.root.significant().next()?;
    if node.kind != Kind::List || node.errors() > 0 {
        return None;
    }
    let form = forms(&tree).into_iter().next()?;
    let Form::List { items, .. } = &form else {
        return None;
    };
    let symbol = |form: &Form| match form {
        Form::Atom {
            kind: Kind::Symbol,
            start,
            end,
        } => symbol_name(&joined[*start..*end], &[]).map(|(name, _)| name),
        _ => None,
    };
    let mut emacs = None;
    let mut packages = Vec::new();
    for item in items {
        let (name, text) = match item {
            Form::Atom {
                kind: Kind::String, ..
            } => return None,
            Form::Atom { .. } => (symbol(item), Some("0".to_owned())),
            Form::List { items, .. } => {
                let text = match items.get(1) {
                    None => Some("0".to_owned()),
                    Some(Form::Atom {
                        kind: Kind::String,
                        start,
                        end,
                    }) => Some(string_value(&joined[*start..*end])),
                    Some(_) => None,
                };
                (items.first().and_then(symbol), text)
            }
            _ => continue,
        };
        let Some(name) = name else { continue };
        if name == "emacs" {
            if emacs.is_none() {
                emacs = Some(text);
            }
        } else {
            let parsed = text.as_deref().and_then(version);
            packages.push((name, parsed));
        }
    }
    let emacs_text = emacs??;
    Some(Requires {
        emacs: version(&emacs_text)?,
        emacs_text,
        packages,
    })
}

/// The backport libraries of `package-lint-backport-libraries`: a feature,
/// the name prefix it provides, the package that ships it and the package
/// version that first contains it.
const BACKPORTS: &[(&str, &str, &str, Option<&[u32]>)] = &[
    ("cl-lib", "cl-", "cl-lib", None),
    ("cl-generic", "cl-generic", "cl-generic", None),
    ("cl-generic", "cl-defgeneric", "cl-generic", None),
    ("cl-print", "cl-print", "cl-print", None),
    ("compat", "compat-", "compat", None),
    ("jsonrpc", "jsonrpc-", "jsonrpc", None),
    ("map", "map-", "map", None),
    ("nadvice", "advice-", "nadvice", None),
    ("ol", "org-link-", "org", Some(&[9, 3])),
    ("seq", "seq-", "seq", None),
    ("transient", "transient-", "transient", None),
    ("hierarchy", "hierarchy-", "hierarchy", None),
    ("let-alist", "let-alist", "let-alist", None),
];

fn at_least(version: &[u32], minimum: &[u32]) -> bool {
    for index in 0..version.len().max(minimum.len()) {
        let a = version.get(index).copied().unwrap_or(0);
        let b = minimum.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    true
}

/// Whether a declared dependency other than `emacs` provides `name`. A
/// dependency provides its own feature and the names under its prefix, as
/// core packages that are also released on ELPA do, and the backport
/// libraries provide the names that package-lint lists for them.
fn provided_by_dependency(requires: &Requires, space: Space, name: &str) -> bool {
    let declared = |package: &str| {
        requires
            .packages
            .iter()
            .find(|(name, _)| name == package)
            .map(|(_, version)| version.as_deref())
    };
    let own = requires.packages.iter().any(|(package, _)| {
        name == package
            || name
                .strip_prefix(package.as_str())
                .is_some_and(|rest| rest.starts_with('-'))
    });
    own || BACKPORTS
        .iter()
        .any(|&(feature, prefix, package, minimum)| {
            let matched = if space == Space::Feature {
                name == feature
            } else {
                name.starts_with(prefix)
            };
            matched
                && declared(package).is_some_and(|version| {
                    minimum.is_none_or(|minimum| version.is_some_and(|v| at_least(v, minimum)))
                })
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Cover {
    Name(String),
    All,
}

/// The tests that protect parts of the code. A positive name holds when
/// the test is true and a negative name when it is false. A version test
/// compares the running Emacs version and protects every branch.
#[derive(Debug, Default)]
struct Test {
    positive: Vec<String>,
    negative: Vec<String>,
    version: bool,
}

const VERSION_VARIABLES: &[&str] = &[
    "emacs-version",
    "emacs-major-version",
    "emacs-minor-version",
];

const COMPARISONS: &[&str] = &[
    "version<",
    "version<=",
    "version=",
    "version-list-<",
    "version-list-<=",
    "version-list-=",
    "string<",
    "string>",
    "string=",
    "string-version-lessp",
    "<",
    "<=",
    ">",
    ">=",
    "=",
    "/=",
    "eq",
    "eql",
    "equal",
];

struct Guards<'t> {
    text: &'t str,
    shorthands: &'t [(String, String)],
    regions: Vec<(usize, usize, Cover)>,
    strict_requires: HashSet<usize>,
    void_tolerant: HashSet<usize>,
}

/// Functions that accept the name of a void variable and create or ignore
/// it, so a quoted variable argument is not a read of the variable.
const VOID_TOLERANT: &[&str] = &[
    "add-hook",
    "remove-hook",
    "run-hooks",
    "run-hook-with-args",
    "run-hook-with-args-until-success",
    "run-hook-with-args-until-failure",
    "set",
    "set-default",
    "make-local-variable",
    "make-variable-buffer-local",
    "local-variable-p",
    "kill-local-variable",
    "custom-set-default",
    "default-boundp",
];

impl<'t> Guards<'t> {
    /// Collects the guards of the top-level `forms` that contain one of
    /// the sorted `offsets`.
    fn new(view: View<'t>, forms: &[Form], offsets: &[usize]) -> Self {
        let mut guards = Self {
            text: view.text,
            shorthands: &view.analysis.shorthands,
            regions: Vec::new(),
            strict_requires: HashSet::new(),
            void_tolerant: HashSet::new(),
        };
        let mut next = 0;
        for form in forms {
            let (start, end) = form.range();
            while offsets.get(next).is_some_and(|&offset| offset < start) {
                next += 1;
            }
            if offsets.get(next).is_some_and(|&offset| offset < end) {
                guards.walk(form, 0);
            }
        }
        guards
    }

    fn name(&self, form: &Form) -> Option<Cow<'t, str>> {
        let Form::Atom {
            kind: Kind::Symbol,
            start,
            end,
        } = form
        else {
            return None;
        };
        fast_name(&self.text[*start..*end], self.shorthands)
    }

    fn call<'f>(&self, form: &'f Form) -> Option<(Cow<'t, str>, &'f [Form])> {
        let items = form.items()?;
        Some((self.name(items.first()?)?, &items[1..]))
    }

    /// `'X`, `#'X`, `(quote X)` or `(function X)`.
    fn quoted_symbol<'f>(&self, form: &'f Form) -> Option<&'f Form> {
        let inner = form.quoted().or_else(|| match self.call(form)? {
            (head, [inner]) if head == "quote" || head == "function" => Some(inner),
            _ => None,
        })?;
        self.name(inner).is_some().then_some(inner)
    }

    fn quoted_name(&self, form: &Form) -> Option<String> {
        self.quoted_symbol(form)
            .and_then(|inner| self.name(inner))
            .map(Cow::into_owned)
    }

    fn noerror(&self, args: &[Form]) -> bool {
        args.get(2)
            .is_some_and(|flag| self.name(flag).as_deref() != Some("nil"))
    }

    /// The symbol that a probe call tests: `(boundp 'X)`, `(fboundp 'X)`,
    /// `(functionp 'X)`, `(macrop 'X)`, `(featurep 'X)`,
    /// `(require 'X nil t)` or `(bound-and-true-p X)`.
    fn probe(&self, form: &Form) -> Option<String> {
        let (head, args) = self.call(form)?;
        let first = args.first()?;
        match head.as_ref() {
            "boundp" | "fboundp" | "functionp" | "macrop" | "featurep" => self.quoted_name(first),
            "require" if self.noerror(args) => self.quoted_name(first),
            "bound-and-true-p" => self.name(first).map(Cow::into_owned),
            _ => None,
        }
    }

    fn mentions_version(&self, form: &Form) -> bool {
        self.name(form)
            .is_some_and(|name| VERSION_VARIABLES.contains(&name.as_ref()))
            || form.items().is_some_and(|items| {
                items.iter().any(|item| {
                    self.name(item)
                        .is_some_and(|name| VERSION_VARIABLES.contains(&name.as_ref()))
                })
            })
    }

    fn test(&self, form: &Form) -> Test {
        if let Some(name) = self.probe(form) {
            return Test {
                positive: vec![name],
                ..Test::default()
            };
        }
        let Some((head, args)) = self.call(form) else {
            return Test::default();
        };
        match head.as_ref() {
            "not" | "null" if args.len() == 1 => {
                let inner = self.test(&args[0]);
                Test {
                    positive: inner.negative,
                    negative: inner.positive,
                    version: inner.version,
                }
            }
            "and" => {
                let mut out = Test::default();
                for arg in args {
                    let inner = self.test(arg);
                    out.positive.extend(inner.positive);
                    out.version |= inner.version;
                }
                out
            }
            "or" => {
                let mut out = Test::default();
                for arg in args {
                    let inner = self.test(arg);
                    out.negative.extend(inner.negative);
                    out.version |= inner.version;
                }
                out
            }
            _ if COMPARISONS.contains(&head.as_ref()) => Test {
                version: args.iter().any(|arg| self.mentions_version(arg)),
                ..Test::default()
            },
            _ => Test::default(),
        }
    }

    fn cover(&mut self, forms: &[Form], names: &[String], all: bool) {
        let (Some(first), Some(last)) = (forms.first(), forms.last()) else {
            return;
        };
        let (start, end) = (first.range().0, last.range().1);
        if all {
            self.regions.push((start, end, Cover::All));
        }
        for name in names {
            self.regions.push((start, end, Cover::Name(name.clone())));
        }
    }

    fn walk(&mut self, form: &Form, depth: usize) {
        if depth > 400 {
            return;
        }
        let items = match form {
            Form::List { items, .. } => {
                self.guard(form);
                items
            }
            Form::Vector { items, .. } => items,
            Form::Prefixed {
                inner: Some(inner), ..
            } => return self.walk(inner, depth + 1),
            _ => return,
        };
        for item in items {
            self.walk(item, depth + 1);
        }
    }

    fn guard(&mut self, form: &Form) {
        if let Some(name) = self.probe(form) {
            let (start, end) = form.range();
            self.regions.push((start, end, Cover::Name(name)));
            return;
        }
        let Some((head, args)) = self.call(form) else {
            return;
        };
        if VOID_TOLERANT.contains(&head.as_ref()) {
            let count = if head == "run-hooks" { args.len() } else { 1 };
            for arg in args.iter().take(count) {
                if let Some(variable) = self.quoted_symbol(arg) {
                    self.void_tolerant.insert(variable.range().0);
                }
            }
            return;
        }
        match head.as_ref() {
            "require" => {
                if let Some(feature) = args.first().and_then(|arg| self.quoted_symbol(arg)) {
                    self.strict_requires.insert(feature.range().0);
                }
            }
            "if" => {
                let Some(test) = args.first().map(|test| self.test(test)) else {
                    return;
                };
                let then = args.get(1..2).unwrap_or_default();
                let otherwise = args.get(2..).unwrap_or_default();
                self.cover(then, &test.positive, test.version);
                self.cover(otherwise, &test.negative, test.version);
            }
            "when" | "unless" => {
                let Some(test) = args.first().map(|test| self.test(test)) else {
                    return;
                };
                let names = if head == "when" {
                    &test.positive
                } else {
                    &test.negative
                };
                self.cover(&args[1..], names, test.version);
            }
            "and" => {
                for (index, arg) in args.iter().enumerate() {
                    let test = self.test(arg);
                    self.cover(&args[index + 1..], &test.positive, test.version);
                }
            }
            "cond" => {
                for (index, clause) in args.iter().enumerate() {
                    let Some([test, body @ ..]) = clause.items() else {
                        continue;
                    };
                    let test = self.test(test);
                    self.cover(body, &test.positive, test.version);
                    self.cover(&args[index + 1..], &test.negative, test.version);
                }
            }
            _ => {}
        }
    }

    fn covers(&self, start: usize, end: usize, name: &str) -> bool {
        self.regions.iter().any(|(from, to, cover)| {
            *from <= start
                && end <= *to
                && match cover {
                    Cover::All => true,
                    Cover::Name(covered) => covered == name,
                }
        })
    }
}

/// A finding of the `emacs-version-requirement` check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Finding {
    pub start: usize,
    pub end: usize,
    pub message: String,
}

struct Candidate<'a> {
    start: usize,
    end: usize,
    name: Cow<'a, str>,
    space: Space,
    release: (u16, u16),
}

/// The names that `view` uses although Emacs adds them after the version
/// in the file's own `Package-Requires` header. `has_local` checks whether
/// a symbol is defined in the file or workspace.
pub(crate) fn check_with(
    view: View<'_>,
    forms: &[Form],
    has_local: impl Fn(&str, Space) -> bool,
) -> Vec<Finding> {
    let Some(requires) = package_requires(view.text) else {
        return Vec::new();
    };
    let newest = *tables::RELEASES.last().expect("releases");
    if !older(&requires.emacs, newest) {
        return Vec::new();
    }
    let analysis = view.analysis;
    let own_prefix = analysis
        .definitions
        .iter()
        .find(|definition| definition.space == Space::Feature && !definition.declaration)
        .map(|definition| {
            let name = definition.name.as_str();
            name.strip_suffix("-mode").unwrap_or(name)
        });
    let compat_declared = requires.packages.iter().any(|(name, _)| name == "compat");
    // Reports `name` unless Emacs provides it by the declared version or the
    // package, its dependencies or `compat` provide it.
    let required = |name: &str, space: Space| {
        let release = added(space, name).filter(|&release| older(&requires.emacs, release))?;
        let provided = own_prefix.is_some_and(|prefix| {
            name.strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('-'))
        }) || (compat_declared && compat(space, name))
            || provided_by_dependency(&requires, space, name);
        (!provided).then_some(release)
    };
    let mut candidates = Vec::new();
    for occurrence in &analysis.occurrences {
        if occurrence.role != Role::Reference || !occurrence.certain || occurrence.binder.is_some()
        {
            continue;
        }
        if let Some(release) = required(&occurrence.name, occurrence.space) {
            candidates.push(Candidate {
                start: occurrence.start,
                end: occurrence.end,
                name: Cow::Borrowed(occurrence.name.as_str()),
                space: occurrence.space,
                release,
            });
        }
    }
    // Special forms and macros that the analysis models by hand, such as
    // `if-let*` or `setq-local`, have no occurrence for their head.
    let mut function_starts = None;
    for &(start, end) in &analysis.heads {
        if analysis.uncertain_heads.contains(&start) {
            continue;
        }
        let Some(name) = fast_name(&view.text[start..end], &analysis.shorthands) else {
            continue;
        };
        let Some(release) = required(&name, Space::Function) else {
            continue;
        };
        let starts = function_starts.get_or_insert_with(|| {
            analysis
                .occurrences
                .iter()
                .filter(|occurrence| occurrence.space == Space::Function)
                .map(|occurrence| occurrence.start)
                .collect::<HashSet<_>>()
        });
        if !starts.contains(&start) {
            candidates.push(Candidate {
                start,
                end,
                name,
                space: Space::Function,
                release,
            });
        }
    }
    let mut local: HashMap<(String, Space), bool> = HashMap::new();
    candidates.retain(|candidate| {
        !*local
            .entry((candidate.name.to_string(), candidate.space))
            .or_insert_with(|| has_local(&candidate.name, candidate.space))
    });
    if candidates.is_empty() {
        return Vec::new();
    }
    candidates.sort_by_key(|candidate| candidate.start);
    let offsets: Vec<_> = candidates.iter().map(|candidate| candidate.start).collect();
    let guards = Guards::new(view, forms, &offsets);
    candidates
        .into_iter()
        .filter(|candidate| match candidate.space {
            Space::Feature => guards.strict_requires.contains(&candidate.start),
            Space::Value => !guards.void_tolerant.contains(&candidate.start),
            _ => true,
        })
        .filter(|candidate| !guards.covers(candidate.start, candidate.end, &candidate.name))
        .map(|candidate| Finding {
            start: candidate.start,
            end: candidate.end,
            message: format!(
                "`{}` needs Emacs {}.{}, but Package-Requires declares {}",
                candidate.name, candidate.release.0, candidate.release.1, requires.emacs_text
            ),
        })
        .collect()
}

/// Whether a package-lint message reports a function or feature that needs
/// a newer Emacs, the finding that `check` replaces.
pub(crate) fn package_lint_version_message(message: &str) -> bool {
    message.starts_with("You should depend on (emacs \"")
        && message.contains(" if you need `")
        && message.ends_with("'.")
}

#[cfg(test)]
fn check(view: View<'_>, views: &[View<'_>], forms: &[Form]) -> Vec<Finding> {
    check_with(view, forms, |name, space| {
        std::iter::once(&view).chain(views).any(|view| {
            view.analysis.definitions.iter().any(|definition| {
                definition.name == name && definition.space == space && !definition.declaration
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::analyze;

    fn requires(text: &str) -> Option<(String, Vec<String>)> {
        package_requires(text).map(|requires| {
            (
                requires.emacs_text,
                requires
                    .packages
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect(),
            )
        })
    }

    fn header(value: &str) -> String {
        format!(
            ";;; x.el --- X -*- lexical-binding: t -*-\n;; Package-Requires: {value}\n;;; Code:\n"
        )
    }

    /// The names reported for `body` in a file that requires Emacs 26.1
    /// and the given extra dependencies.
    fn report_with(dependencies: &str, body: &str) -> Vec<String> {
        let text = format!(
            "{}{body}",
            header(&format!("((emacs \"26.1\"){dependencies})"))
        );
        let tree = Tree::parse_str(&text);
        let analysis = analyze(&text, &tree);
        let view = View {
            uri: "file:///tmp/x.el",
            text: &text,
            tree: &tree,
            analysis: &analysis,
        };
        check(view, &[], &forms(&tree))
            .into_iter()
            .map(|finding| text[finding.start..finding.end].to_owned())
            .collect()
    }

    fn report(body: &str) -> Vec<String> {
        report_with("", body)
    }

    #[test]
    fn header_is_read_like_lm_package_requires() {
        let simple = header(r#"((emacs "26.1") (seq "2.23") cl-lib (map))"#);
        assert_eq!(
            requires(&simple),
            Some((
                "26.1".into(),
                vec!["seq".into(), "cl-lib".into(), "map".into()]
            ))
        );
        let lower = ";; package-requires:((emacs \"27.1\"))\n";
        assert_eq!(requires(lower).unwrap().0, "27.1");
        let multiline =
            ";; Package-Requires: ((emacs \"25.1\")\n;;                   (seq \"2.0\"))\n";
        assert_eq!(
            requires(multiline),
            Some(("25.1".into(), vec!["seq".into()]))
        );
        let tab = ";; Package-Requires: ((seq \"2.0\")\n;;\t(emacs \"25.1\"))\n";
        assert_eq!(requires(tab).unwrap().0, "25.1");
        let one_space = ";; Package-Requires: ((seq \"2.0\")\n;; (emacs \"25.1\"))\n";
        assert_eq!(requires(one_space), None);
        let rcs = ";; @(#) $Package-Requires: ((emacs \"24.4\"))$ trailing\n";
        assert_eq!(requires(rcs).unwrap().0, "24.4");
        let crlf = ";; Package-Requires: ((emacs \"26.1\")\r\n;;   (seq \"2.0\"))\r\n";
        assert_eq!(requires(crlf), Some(("26.1".into(), vec!["seq".into()])));
        let trailing = ";; Package-Requires: ((emacs \"26.1\")) (ignored\n";
        assert_eq!(requires(trailing).unwrap().0, "26.1");
    }

    #[test]
    fn header_without_a_usable_emacs_entry_is_ignored() {
        assert_eq!(requires(";;; x.el --- X\n(defun x ())\n"), None);
        assert_eq!(requires(&header(r#"((seq "2.23"))"#)), None);
        assert_eq!(requires(&header(r#"((emacs "26.1")"#)), None);
        assert_eq!(requires(&header(r#"((emacs "26.1") "seq")"#)), None);
        assert_eq!(requires(&header(r#"((emacs 26.1))"#)), None);
        assert_eq!(requires(&header(r#"((emacs "26.1snapshot"))"#)), None);
        assert_eq!(
            requires(";; Package-Requires:\n;;   ((emacs \"26.1\"))\n"),
            None
        );
        assert_eq!(requires(";;Package-Requires: ((emacs \"26.1\"))\n"), None);
        let after_code = ";;; Code:\n;; Package-Requires: ((emacs \"26.1\"))\n";
        assert_eq!(requires(after_code), None);
        let before_code = ";; Package-Requires: ((emacs \"26.1\"))\n;;;; code: \n";
        assert_eq!(requires(before_code).unwrap().0, "26.1");
        let first = header(r#"((emacs "26.1") (emacs "29.1"))"#);
        assert_eq!(requires(&first).unwrap().0, "26.1");
        assert_eq!(
            package_requires(&header(r#"((emacs "24"))"#))
                .unwrap()
                .emacs,
            vec![24]
        );
    }

    #[test]
    fn tables_hold_the_latest_addition() {
        assert_eq!(added(Space::Function, "file-name-concat"), Some((28, 1)));
        assert_eq!(
            added(Space::Value, "connection-local-default-application"),
            Some((29, 1))
        );
        assert_eq!(added(Space::Feature, "jsonrpc"), Some((27, 1)));
        assert_eq!(added(Space::Function, "pcase"), Some((24, 1)));
        assert_eq!(added(Space::Feature, "ob-C"), Some((24, 4)));
        assert_eq!(added(Space::Function, "car"), None);
        assert_eq!(added(Space::Face, "file-name-concat"), None);
        assert_eq!(added(Space::Function, "(setf seq-elt)"), Some((25, 1)));
        assert!(compat(Space::Function, "file-name-concat"));
        assert!(compat(Space::Value, "lisp-directory"));
        assert!(!compat(Space::Value, "file-name-concat"));
        for table in [
            &tables::FUNCTIONS,
            &tables::VARIABLES,
            &tables::FEATURES,
            &tables::COMPAT_FUNCTIONS,
            &tables::COMPAT_VARIABLES,
        ] {
            assert!((1..table.len()).all(|index| table.name(index - 1) < table.name(index)));
        }
    }

    #[test]
    fn versions_compare_like_version_list() {
        assert!(older(&[26, 1], (28, 1)));
        assert!(!older(&[28], (28, 1)));
        assert!(older(&[28], (28, 2)));
        assert!(older(&[24], (24, 3)));
        assert!(older(&[28, 0], (28, 1)));
        assert!(!older(&[28, 1], (28, 1)));
        assert!(!older(&[28, 1, 50], (28, 1)));
        assert!(!older(&[29], (28, 2)));
        assert!(at_least(&[9, 3], &[9, 3]));
        assert!(!at_least(&[9], &[9, 3]));
    }

    #[test]
    fn only_free_certain_references_are_reported() {
        assert_eq!(
            report(
                "(defun x-a () connection-local-default-application (file-name-concat \"a\" \"b\") #'file-name-concat (funcall 'string-pad \"a\" 2))"
            ),
            [
                "connection-local-default-application",
                "file-name-concat",
                "file-name-concat",
                "string-pad"
            ]
        );
        assert!(report("(let ((connection-local-default-application 'x)) connection-local-default-application)").is_empty());
        assert!(report("(setq connection-local-default-application 'x)").is_empty());
        assert!(report("(defun x-a (file-name-concat) file-name-concat)").is_empty());
        assert!(report("(cl-flet ((file-name-concat (a) a)) (file-name-concat 1))").is_empty());
        assert!(report("(list 'file-name-concat '(file-name-concat))").is_empty());
        assert!(report("(add-hook 'after-set-visited-file-name-hook #'ignore)").is_empty());
        assert!(report("(bound-and-true-p connection-local-default-application)").is_empty());
        assert!(
            report("(defmacro x-m (&rest body) `(progn ,@body)) (x-m (file-name-concat 1))")
                .is_empty()
        );
    }

    #[test]
    fn special_heads_without_occurrences_are_reported() {
        assert_eq!(report("(if-let* ((a 1)) a)"), Vec::<String>::new());
        let messages = |body: &str| {
            let text = format!("{}{body}", header(r#"((emacs "25.1"))"#));
            let tree = Tree::parse_str(&text);
            let analysis = analyze(&text, &tree);
            let view = View {
                uri: "file:///tmp/x.el",
                text: &text,
                tree: &tree,
                analysis: &analysis,
            };
            check(view, &[], &forms(&tree))
                .into_iter()
                .map(|finding| finding.message)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            messages("(if-let* ((a 1)) a)"),
            ["`if-let*` needs Emacs 26.1, but Package-Requires declares 25.1"]
        );
        assert!(
            messages("(defmacro x-m (&rest body) `(progn ,@body)) (x-m (if-let* ((a 1)) a))")
                .is_empty()
        );
    }

    #[test]
    fn features_are_reported_only_for_unconditional_require() {
        assert_eq!(report("(require 'jsonrpc)"), ["jsonrpc"]);
        assert_eq!(report("(require 'jsonrpc \"jsonrpc\")"), ["jsonrpc"]);
        assert_eq!(report("(require 'jsonrpc nil nil)"), ["jsonrpc"]);
        assert!(report("(require 'jsonrpc nil t)").is_empty());
        assert!(report("(featurep 'jsonrpc)").is_empty());
        assert!(report("(with-eval-after-load 'jsonrpc (ignore))").is_empty());
    }

    #[test]
    fn local_definitions_and_dependencies_provide_names() {
        assert!(
            report(
                "(unless (fboundp 'string-pad) (defun string-pad (s n) s)) (string-pad \"a\" 2)"
            )
            .is_empty()
        );
        assert!(report("(defalias 'string-pad #'ignore) (string-pad \"a\" 2)").is_empty());
        assert_eq!(
            report("(declare-function string-pad \"subr-x\") (string-pad \"a\" 2)"),
            ["string-pad"]
        );
        assert_eq!(
            report(
                "(defvar connection-local-default-application) connection-local-default-application"
            ),
            ["connection-local-default-application"]
        );
        assert!(report("(provide 'jsonrpc) (require 'jsonrpc)").is_empty());
        assert!(report("(provide 'string) (string-pad \"a\" 2)").is_empty());
        assert!(
            report_with(" (compat \"29.1\")", "(string-pad \"a\" 2) lisp-directory").is_empty()
        );
        assert_eq!(report("(string-pad \"a\" 2)"), ["string-pad"]);
        assert!(report_with(" (seq \"2.23\")", "(seq-first '(1)) (require 'seq)").is_empty());
        assert!(
            report_with(" (jsonrpc \"1.0\")", "(require 'jsonrpc) (jsonrpc-error 1)").is_empty()
        );
        assert!(report_with(" (nadvice \"0.3\")", "(advice-add 'a :around #'b)").is_empty());
        assert_eq!(
            report("(org-link-make-string \"a\")"),
            ["org-link-make-string"]
        );
        assert!(report_with(" (org \"9.3\")", "(org-link-make-string \"a\")").is_empty());
        assert!(provided_by_dependency(
            &package_requires(&header(r#"((emacs "26.1") (org "9.3"))"#)).unwrap(),
            Space::Feature,
            "ol"
        ));
        assert!(!provided_by_dependency(
            &package_requires(&header(r#"((emacs "26.1") (org "9.2"))"#)).unwrap(),
            Space::Feature,
            "ol"
        ));

        let other = "(defun string-pad (s n) s)";
        let tree = Tree::parse_str(other);
        let analysis = analyze(other, &tree);
        let provider = View {
            uri: "file:///tmp/y.el",
            text: other,
            tree: &tree,
            analysis: &analysis,
        };
        let text = format!("{}(string-pad \"a\" 2)", header(r#"((emacs "26.1"))"#));
        let tree = Tree::parse_str(&text);
        let analysis = analyze(&text, &tree);
        let view = View {
            uri: "file:///tmp/x.el",
            text: &text,
            tree: &tree,
            analysis: &analysis,
        };
        assert_eq!(check(view, &[], &forms(&tree)).len(), 1);
        assert!(check(view, &[provider], &forms(&tree)).is_empty());
    }

    #[test]
    fn declared_versions_at_or_above_the_addition_are_quiet() {
        for version in ["28", "28.1", "28.2", "29", "31.1", "32.1"] {
            let text = format!(
                "{}(file-name-concat \"a\")",
                header(&format!("((emacs \"{version}\"))"))
            );
            let tree = Tree::parse_str(&text);
            let analysis = analyze(&text, &tree);
            let view = View {
                uri: "file:///tmp/x.el",
                text: &text,
                tree: &tree,
                analysis: &analysis,
            };
            assert!(check(view, &[], &forms(&tree)).is_empty(), "{version}");
        }
        assert!(report(";; (file-name-concat \"a\")\n\"(file-name-concat)\"").is_empty());
    }

    #[test]
    fn symbol_guards_cover_the_tested_symbol_only() {
        let guarded = [
            "(when (fboundp 'string-pad) (string-pad \"a\" 2))",
            "(when (fboundp #'string-pad) (string-pad \"a\" 2))",
            "(when (functionp 'string-pad) (string-pad \"a\" 2))",
            "(if (fboundp 'string-pad) (string-pad \"a\" 2) \"a\")",
            "(if (not (fboundp 'string-pad)) \"a\" (string-pad \"a\" 2))",
            "(if (null (fboundp 'string-pad)) \"a\" \"b\" (string-pad \"a\" 2))",
            "(unless (not (fboundp 'string-pad)) (string-pad \"a\" 2))",
            "(and (fboundp 'string-pad) (string-pad \"a\" 2))",
            "(and (boundp 'connection-local-default-application) (fboundp 'string-pad) (string-pad connection-local-default-application 2))",
            "(when (and (fboundp 'string-pad) (boundp 'connection-local-default-application)) (string-pad connection-local-default-application 2))",
            "(cond ((fboundp 'string-pad) (string-pad \"a\" 2)) (t \"a\"))",
            "(cond ((not (fboundp 'string-pad)) \"a\") (t (string-pad \"a\" 2)))",
            "(if (or (not (fboundp 'string-pad)) (not (boundp 'connection-local-default-application))) nil (string-pad connection-local-default-application 2))",
            "(when (boundp 'connection-local-default-application) connection-local-default-application)",
            "(when (bound-and-true-p connection-local-default-application) connection-local-default-application)",
            "(when (featurep 'jsonrpc) (require 'jsonrpc))",
            "(when (require 'jsonrpc nil t) (require 'jsonrpc))",
            "(fboundp 'string-pad) (boundp 'connection-local-default-application)",
        ];
        for body in guarded {
            assert!(report(body).is_empty(), "{body}");
        }
        let exposed = [
            "(when (fboundp 'string-reverse) (string-pad \"a\" 2))",
            "(when (boundp 'connection-local-default-application) (string-pad \"a\" 2))",
            "(if (fboundp 'string-pad) \"a\" (string-pad \"a\" 2))",
            "(if (not (fboundp 'string-pad)) (string-pad \"a\" 2))",
            "(unless (fboundp 'string-pad) (string-pad \"a\" 2))",
            "(and (string-pad \"a\" 2) (fboundp 'string-pad))",
            "(or (fboundp 'string-pad) (string-pad \"a\" 2))",
            "(when (or (fboundp 'string-pad) (fboundp 'x)) (string-pad \"a\" 2))",
            "(cond ((fboundp 'string-pad) \"a\") (t (string-pad \"a\" 2)))",
            "(when (fboundp 'string-pad) nil) (string-pad \"a\" 2)",
            "(when (functionp string-pad) (string-pad \"a\" 2))",
        ];
        for body in exposed {
            assert_eq!(report(body), ["string-pad"], "{body}");
        }
    }

    #[test]
    fn version_guards_cover_every_branch() {
        let guarded = [
            "(if (version< emacs-version \"28.1\") \"a\" (string-pad \"a\" 2))",
            "(if (version<= \"28.1\" emacs-version) (string-pad \"a\" 2) \"a\")",
            "(when (>= emacs-major-version 28) (string-pad \"a\" 2))",
            "(unless (< emacs-major-version 28) (string-pad \"a\" 2))",
            "(and (> emacs-major-version 27) (string-pad \"a\" 2))",
            "(cond ((< emacs-major-version 28) \"a\") (t (string-pad \"a\" 2)))",
            "(when (or (> emacs-major-version 28) (and (= emacs-major-version 28) (>= emacs-minor-version 1))) (string-pad \"a\" 2))",
            "(when (version-list-<= '(28 1) (version-to-list emacs-version)) (string-pad \"a\" 2))",
            "(when (not (version< emacs-version \"28.1\")) (string-pad \"a\" 2))",
        ];
        for body in guarded {
            assert!(report(body).is_empty(), "{body}");
        }
        let exposed = [
            "(when (>= x 28) (string-pad \"a\" 2))",
            "(when (version< \"28.1\" some-version) (string-pad \"a\" 2))",
            "(progn (version< emacs-version \"28.1\") (string-pad \"a\" 2))",
        ];
        for body in exposed {
            assert_eq!(report(body), ["string-pad"], "{body}");
        }
    }

    fn fixture(name: &str) -> Vec<(u64, String)> {
        let path = format!(
            "{}/tests/fixtures/emacs-version/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let filter = crate::project::DiagnosticFilter::default();
        crate::lsp::check_source(text, "untitled:check-file", None, None, &filter)
            .into_iter()
            .filter(|item| item["Code"] == "emacs-version-requirement")
            .map(|item| {
                (
                    item["Line"].as_u64().unwrap(),
                    item["Message"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn fixtures_report_known_answers() {
        assert_eq!(
            fixture("foo.el"),
            [
                (
                    15,
                    "`connection-local-default-application` needs Emacs 29.1, but Package-Requires declares 26.1".to_owned()
                ),
                (
                    19,
                    "`file-name-concat` needs Emacs 28.1, but Package-Requires declares 26.1".to_owned()
                ),
            ]
        );
        assert_eq!(
            fixture("guarded.el"),
            [(
                27,
                "`connection-local-criteria-for-default-directory` needs Emacs 27.1, but Package-Requires declares 26.3".to_owned()
            )]
        );
    }

    #[test]
    fn package_lint_version_findings_yield_to_the_static_check() {
        assert!(package_lint_version_message(
            "You should depend on (emacs \"28.1\") if you need `file-name-concat'."
        ));
        assert!(package_lint_version_message(
            "You should depend on (emacs \"25.1\") or the seq package if you need `seq-first'."
        ));
        assert!(!package_lint_version_message(
            "You should depend on (emacs \"24.1\") if you need lexical-binding."
        ));
        assert!(!package_lint_version_message(
            "You should depend on (emacs \"26.1\") if you need format field numbers."
        ));
        let report = |text: &str| {
            let report: crate::oracle::Report = serde_json::from_value(serde_json::json!({
                "byteCompile": [],
                "checkdoc": [],
                "packageLint": {"status": "ok", "findings": [
                    {"source": "elsmith-package-lint", "start": 0, "end": null, "severity": 1,
                     "message": "You should depend on (emacs \"28.1\") if you need `file-name-concat'."},
                    {"source": "elsmith-package-lint", "start": 0, "end": null, "severity": 2,
                     "message": "You should depend on (emacs \"24.1\") if you need lexical-binding."}
                ]}
            }))
            .unwrap();
            report
                .diagnostics(
                    text,
                    crate::position::Encoding::Utf16,
                    &crate::project::DiagnosticFilter::default(),
                    &[],
                )
                .len()
        };
        assert_eq!(report(&header(r#"((emacs "26.1"))"#)), 1);
        assert_eq!(report(&header(r#"((seq "2.23"))"#)), 2);
        assert_eq!(report(";;; x.el --- X\n"), 2);
    }
}

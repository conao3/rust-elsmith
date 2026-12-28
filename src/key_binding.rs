//! The `key-binding-convention` diagnostic.
//!
//! It checks literal keys in keymap definitions and binding calls against
//! "Key Binding Conventions" in the GNU Emacs Lisp Reference Manual.

use std::str::Chars;

use crate::analysis::Form;
use crate::convention::{Finding, KEY_BINDING, Lint, Source};
use crate::package::user_init_view;
use crate::syntax::Kind;

const ALT: u8 = 1;
const CONTROL: u8 = 1 << 1;
const HYPER: u8 = 1 << 2;
const META: u8 = 1 << 3;
const SHIFT: u8 = 1 << 4;
const SUPER: u8 = 1 << 5;

/// The modifier prefixes in the order of `key-valid-p`, with their names in
/// event lists and their bits in character events.
const MODIFIERS: [(char, u8, &str, u32); 6] = [
    ('A', ALT, "alt", 1 << 22),
    ('C', CONTROL, "control", 1 << 26),
    ('H', HYPER, "hyper", 1 << 24),
    ('M', META, "meta", 1 << 27),
    ('S', SHIFT, "shift", 1 << 25),
    ('s', SUPER, "super", 1 << 23),
];

const NAMED: [(&str, char); 7] = [
    ("NUL", '\0'),
    ("RET", '\r'),
    ("LFD", '\n'),
    ("TAB", '\t'),
    ("ESC", '\x1b'),
    ("SPC", ' '),
    ("DEL", '\x7f'),
];

/// The first events of sequences that no key press produces.
const PSEUDO_PREFIXES: [&str; 8] = [
    "menu-bar",
    "tool-bar",
    "tab-bar",
    "tab-line",
    "header-line",
    "mode-line",
    "vertical-line",
    "remap",
];

const MAX_REPEAT: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Base {
    Char(char),
    Symbol(String),
}

/// An input event. A control character such as `C-g` is stored as the
/// character itself, without the control modifier.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Event {
    modifiers: u8,
    base: Base,
}

impl Event {
    fn char(modifiers: u8, c: char) -> Self {
        let (modifiers, c) = match c {
            '@'..='_' | 'a'..='z' if modifiers & CONTROL != 0 => {
                (modifiers & !CONTROL, char::from(c as u8 & 31))
            }
            _ => (modifiers, c),
        };
        Self {
            modifiers,
            base: Base::Char(c),
        }
    }

    /// A function key or another symbol event, such as `C-f5`.
    fn symbol(mut modifiers: u8, name: &str) -> Self {
        let mut rest = name;
        while let Some((modifier, tail)) = split_modifier(rest) {
            modifiers |= modifier;
            rest = tail;
        }
        Self {
            modifiers,
            base: Base::Symbol(rest.to_owned()),
        }
    }

    /// An integer in a vector, which holds the modifiers as high bits.
    fn number(value: u32) -> Option<Self> {
        let mut modifiers = 0;
        let mut code = value;
        for (_, modifier, _, bit) in MODIFIERS {
            if code & bit != 0 {
                modifiers |= modifier;
                code &= !bit;
            }
        }
        Some(Self::char(modifiers, char::from_u32(code)?))
    }

    fn is(&self, c: char) -> bool {
        self.modifiers == 0 && self.base == Base::Char(c)
    }

    fn name(&self) -> Option<&str> {
        match &self.base {
            Base::Symbol(name) => Some(name),
            Base::Char(_) => None,
        }
    }

    /// `ESC` or `<escape>` with any of `modifiers`.
    fn is_escape(&self, modifiers: u8) -> bool {
        self.modifiers & !modifiers == 0
            && (self.base == Base::Char('\x1b') || self.name() == Some("escape"))
    }

    fn is_letter(&self) -> bool {
        self.modifiers & !SHIFT == 0 && matches!(self.base, Base::Char(c) if c.is_alphabetic())
    }

    /// `<f5>` to `<f9>` without modifiers.
    fn is_user_function_key(&self) -> bool {
        self.modifiers == 0 && matches!(self.name(), Some("f5" | "f6" | "f7" | "f8" | "f9"))
    }

    fn is_pointer(&self) -> bool {
        self.name().is_some_and(|name| {
            name.contains("mouse-")
                || ["wheel-", "touch", "pinch", "drag-n-drop"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
        })
    }

    /// The event as `single-key-description` writes it.
    fn describe(&self) -> String {
        let control = matches!(self.base, Base::Char(c) if c < ' ' && !named(c));
        let mut out = String::new();
        for (prefix, modifier, ..) in MODIFIERS {
            if self.modifiers & modifier != 0 || (modifier == CONTROL && control) {
                out.push(prefix);
                out.push('-');
            }
        }
        match &self.base {
            Base::Symbol(name) => out.push_str(&format!("<{name}>")),
            Base::Char(c) if control => {
                out.push(char::from(*c as u8 + b'@').to_ascii_lowercase());
            }
            Base::Char(c) => match NAMED.iter().find(|(_, code)| code == c) {
                Some((name, _)) if named(*c) => out.push_str(name),
                _ => out.push(*c),
            },
        }
        out
    }
}

/// Whether Emacs describes the character by a name instead of `C-`.
fn named(c: char) -> bool {
    matches!(c, '\t' | '\r' | '\x1b' | ' ' | '\x7f')
}

/// Splits a modifier prefix such as `C-` from a non-empty rest.
fn split_modifier(word: &str) -> Option<(u8, &str)> {
    let rest = word.get(1..)?.strip_prefix('-')?;
    let first = word.chars().next()?;
    let (_, modifier, ..) = MODIFIERS.iter().find(|(prefix, ..)| *prefix == first)?;
    (!rest.is_empty()).then_some((*modifier, rest))
}

/// The angle bracket word at the start of `text`, such as `<f5>`.
fn angle_word(text: &str) -> Option<&str> {
    let body = text.strip_prefix('<')?;
    let end = body.find(['>', '\t', '\n', '\x0c'])?;
    (end > 0 && body[end..].starts_with('>') && !body.starts_with([' ', '<']))
        .then(|| &text[..end + 2])
}

/// Reads a key description like `key-parse`. The result is `None` where
/// `key-parse` signals an error or runs a command by name.
fn parse_description(text: &str) -> Option<Vec<Event>> {
    const BLANK: [char; 4] = [' ', '\t', '\n', '\x0c'];
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches(BLANK);
        if rest.is_empty() {
            return Some(out);
        }
        let word =
            angle_word(rest).unwrap_or_else(|| rest.split(BLANK).next().expect("first word"));
        if word == "REM" || word.starts_with(";;") {
            rest = rest.find('\n').map_or("", |end| &rest[end..]);
            continue;
        }
        rest = &rest[word.len()..];
        let (times, word) = match word.split_once('*') {
            Some((count, tail)) if !tail.is_empty() && !count.is_empty() => {
                match count.parse::<usize>() {
                    Ok(count) => (count.min(MAX_REPEAT), tail),
                    Err(_) => (1, word),
                }
            }
            _ => (1, word),
        };
        let events = parse_word(word)?;
        for _ in 0..times {
            out.extend_from_slice(&events);
        }
    }
}

fn parse_word(word: &str) -> Option<Vec<Event>> {
    if word.starts_with("<<") && word.ends_with(">>") {
        return None;
    }
    let mut modifiers = 0;
    let mut rest = word;
    while let Some((modifier, tail)) = split_modifier(rest) {
        modifiers |= modifier;
        rest = tail;
    }
    if let Some(name) = rest
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .filter(|name| !name.is_empty())
    {
        let event = Event::symbol(modifiers, name);
        let character = NAMED.iter().find(|(name, _)| event.name() == Some(name));
        return Some(vec![match character {
            Some((_, c)) => Event::char(event.modifiers, *c),
            None => event,
        }]);
    }
    if let Some(tail) = rest.strip_prefix('^')
        && tail.chars().count() == 1
    {
        modifiers |= CONTROL;
        rest = tail;
    }
    if let Some((_, c)) = NAMED.iter().find(|(name, _)| *name == rest) {
        return Some(vec![Event::char(modifiers, *c)]);
    }
    if let Some(digits) = rest.strip_prefix('\\')
        && !digits.is_empty()
        && digits.bytes().all(|byte| matches!(byte, b'0'..=b'7'))
    {
        let mut event = Event::number(u32::from_str_radix(digits, 8).ok()?)?;
        event.modifiers |= modifiers;
        return Some(vec![event]);
    }
    let number = || {
        let digits = rest.strip_prefix('-').unwrap_or(rest);
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    };
    if modifiers == 0 || rest.chars().count() == 1 || (modifiers == META && number()) {
        return Some(rest.chars().map(|c| Event::char(modifiers, c)).collect());
    }
    None
}

/// Whether `keymap-set` accepts the description, as `key-valid-p` decides.
fn valid_description(text: &str) -> bool {
    text.split(' ').all(|word| {
        let mut rest = word;
        for (prefix, ..) in MODIFIERS {
            rest = rest
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('-'))
                .unwrap_or(rest);
        }
        let mut chars = rest.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => !c.is_control(),
            _ => {
                NAMED.iter().any(|(name, _)| *name == rest)
                    || rest
                        .strip_prefix('<')
                        .and_then(|rest| rest.strip_suffix('>'))
                        .is_some_and(|name| {
                            !name.is_empty()
                                && split_modifier(name).is_none()
                                && name.bytes().all(|byte| {
                                    byte.is_ascii_alphanumeric() || b"-_".contains(&byte)
                                })
                        })
            }
        }
    })
}

/// Reads up to `max` digits of an escape.
fn digits(chars: &mut Chars<'_>, radix: u32, max: usize) -> Option<u32> {
    let mut value = None;
    for _ in 0..max {
        let Some(digit) = chars.clone().next().and_then(|c| c.to_digit(radix)) else {
            break;
        };
        chars.next();
        value = Some(
            value
                .unwrap_or(0_u32)
                .checked_mul(radix)?
                .checked_add(digit)?,
        );
    }
    value
}

/// Reads the character after `?`, or one character of a string. The inner
/// `None` is an escaped line break or space in a string, which stands for
/// nothing. The outer `None` is an escape that is not understood.
fn read_char(chars: &mut Chars<'_>, string: bool) -> Option<Option<(u8, char)>> {
    let c = chars.next()?;
    if c != '\\' {
        return Some(Some((0, c)));
    }
    let c = chars.next()?;
    // A numeric escape from 128 to 255 in a string is a meta character.
    let coded = |code: u32| {
        Some(Some(match code {
            128..=255 if string => (META, char::from_u32(code - 128)?),
            _ => (0, char::from_u32(code)?),
        }))
    };
    let plain = match c {
        'a' => '\x07',
        'b' => '\x08',
        'd' => '\x7f',
        'e' => '\x1b',
        'f' => '\x0c',
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'v' => '\x0b',
        '\n' | ' ' if string => return Some(None),
        's' if string || !chars.as_str().starts_with('-') => ' ',
        '^' => return Some(Some(modified(CONTROL, read_char(chars, string)??))),
        'x' => return coded(digits(chars, 16, usize::MAX)?),
        'u' => return coded(digits(chars, 16, 4)?),
        'U' => return coded(digits(chars, 16, 8)?),
        '0'..='7' => {
            let first = c.to_digit(8)?;
            let before = chars.as_str().len();
            let tail = digits(chars, 8, 2).unwrap_or(0);
            let count = before - chars.as_str().len();
            return coded(first * 8_u32.pow(count as u32) + tail);
        }
        'N' => return None,
        _ => match MODIFIERS.iter().find(|(prefix, ..)| *prefix == c) {
            Some((_, modifier, ..)) => {
                if chars.next()? != '-' {
                    return None;
                }
                return Some(Some(modified(*modifier, read_char(chars, string)??)));
            }
            None => c,
        },
    };
    Some(Some((0, plain)))
}

fn modified(modifier: u8, (modifiers, c): (u8, char)) -> (u8, char) {
    if modifier == CONTROL && c == '?' {
        return (modifiers, '\x7f');
    }
    let event = Event::char(modifiers | modifier, c);
    let Base::Char(c) = event.base else {
        unreachable!("a character event")
    };
    (event.modifiers, c)
}

/// The characters of a string literal with the modifiers of its escapes.
fn string_chars(literal: &str) -> Option<Vec<(u8, char)>> {
    let mut chars = literal.strip_prefix('"')?.strip_suffix('"')?.chars();
    let mut out = Vec::new();
    while !chars.as_str().is_empty() {
        out.extend(read_char(&mut chars, true)?);
    }
    Some(out)
}

/// The value of a string literal that holds only plain characters.
fn string_text(literal: &str) -> Option<String> {
    string_chars(literal)?
        .into_iter()
        .map(|(modifiers, c)| (modifiers == 0).then_some(c))
        .collect()
}

/// A key with the text that messages show for it.
type Key = (Vec<Event>, String);

/// Reads the keys and definitions of binding forms.
struct Reader<'a>(Source<'a>);

impl Reader<'_> {
    /// A key description as `keymap-set` takes it.
    fn description(&self, form: &Form) -> Option<Key> {
        let text = string_text(self.0.string(form)?)?;
        let events = valid_description(&text)
            .then(|| parse_description(&text))
            .flatten()?;
        Some((events, text))
    }

    /// A key as `define-key` takes it: `(kbd "...")`, a string of
    /// characters or a vector of events.
    fn key(&self, form: &Form) -> Option<Key> {
        let events = match form {
            Form::List { items, .. } => {
                let [head, literal] = &items[..] else {
                    return None;
                };
                if self.0.symbol(head)? != "kbd" || !self.0.global_head(head.range()) {
                    return None;
                }
                let text = string_text(self.0.string(literal)?)?;
                let shown = text.split_whitespace().collect::<Vec<_>>().join(" ");
                return Some((parse_description(&text)?, shown));
            }
            Form::Prefixed {
                prefix: Kind::Quote,
                inner: Some(inner),
                ..
            } if matches!(**inner, Form::Vector { .. }) => return self.key(inner),
            Form::Vector { items, .. } => match &items[..] {
                [only] if self.0.string(only).is_some() => return self.description(only),
                _ => items
                    .iter()
                    .map(|item| self.event(item))
                    .collect::<Option<Vec<_>>>()?,
            },
            _ => string_chars(self.0.string(form)?)?
                .into_iter()
                .map(|(modifiers, c)| Event::char(modifiers, c))
                .collect(),
        };
        let shown = events
            .iter()
            .map(Event::describe)
            .collect::<Vec<_>>()
            .join(" ");
        Some((events, shown))
    }

    fn event(&self, form: &Form) -> Option<Event> {
        match form {
            Form::Atom { kind, start, end } => {
                let text = &self.0.view.text[*start..*end];
                match kind {
                    Kind::Char => {
                        let mut chars = text.strip_prefix('?')?.chars();
                        let (modifiers, c) = read_char(&mut chars, false)??;
                        chars.as_str().is_empty().then(|| Event::char(modifiers, c))
                    }
                    Kind::Number => Event::number(text.parse().ok()?),
                    Kind::Symbol => Some(Event::symbol(0, &self.0.symbol(form)?)),
                    _ => None,
                }
            }
            // `event-convert-list` reads `(control ?c)` and `(control c)`.
            Form::List { items, .. } => {
                let (base, names) = items.split_last()?;
                let mut modifiers = 0;
                for name in names {
                    let name = self.0.symbol(name)?;
                    modifiers |= MODIFIERS.iter().find(|(_, _, long, _)| *long == name)?.1;
                }
                let mut event = self.event(base)?;
                let single = event.name().and_then(|name| {
                    let mut chars = name.chars();
                    chars.next().filter(|_| chars.next().is_none())
                });
                if let Some(c) = single {
                    event.base = Base::Char(c);
                }
                Some(match event.base {
                    Base::Char(c) if modifiers == SHIFT && c.is_ascii_lowercase() => {
                        Event::char(event.modifiers, c.to_ascii_uppercase())
                    }
                    Base::Char(c) => Event::char(event.modifiers | modifiers, c),
                    Base::Symbol(name) => Event::symbol(event.modifiers | modifiers, &name),
                })
            }
            _ => None,
        }
    }

    /// Whether the definition is a keymap, which makes its key a prefix.
    fn is_keymap(&self, form: &Form) -> bool {
        match form {
            Form::List { items, .. } => items
                .first()
                .and_then(|head| self.0.symbol(head))
                .is_some_and(|head| {
                    matches!(
                        head.as_str(),
                        "make-sparse-keymap" | "make-keymap" | "define-keymap"
                    )
                }),
            _ => self
                .0
                .symbol(form.quoted().unwrap_or(form))
                .is_some_and(|name| name.ends_with("-map") || name.ends_with("keymap")),
        }
    }

    fn bindings<'f>(&self, name: &str, args: &'f [Form]) -> Bindings<'f> {
        let one = |key: usize, described: bool| Bindings {
            pairs: match (args.get(key), args.get(key + 1)) {
                (Some(key), Some(definition)) => vec![(key, definition)],
                _ => Vec::new(),
            },
            described,
            defines_keymap: false,
        };
        match name {
            "defvar-keymap" => self.keymap_pairs(args.get(1..).unwrap_or_default()),
            "define-keymap" => self.keymap_pairs(args),
            "keymap-set" => one(1, true),
            "keymap-local-set" | "keymap-global-set" => one(0, true),
            "local-set-key" | "global-set-key" => one(0, false),
            "define-key" => {
                let mut bindings = one(1, false);
                // A non-nil fourth argument removes the binding.
                if args.get(3).is_some_and(|remove| !self.0.is_nil(remove)) {
                    bindings.pairs.clear();
                }
                bindings
            }
            _ => unreachable!("a key binding form"),
        }
    }

    /// The pairs after the leading keyword options of `define-keymap`. The
    /// pseudo key `:menu` ends the options and belongs to a pair.
    fn keymap_pairs<'f>(&self, mut args: &'f [Form]) -> Bindings<'f> {
        let mut defines_keymap = true;
        while let [keyword, value, rest @ ..] = args
            && let Some(name) = self.0.symbol(keyword)
            && name.starts_with(':')
            && name != ":menu"
        {
            defines_keymap &= name != ":keymap" || self.0.is_nil(value);
            args = rest;
        }
        Bindings {
            pairs: args
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[key, definition]| (key, definition))
                .collect(),
            described: true,
            defines_keymap,
        }
    }
}

struct Bindings<'f> {
    pairs: Vec<(&'f Form, &'f Form)>,
    /// Whether keys are descriptions for `key-valid-p`.
    described: bool,
    /// Whether the form creates the keymap instead of changing another one.
    defines_keymap: bool,
}

const HEADS: [&str; 8] = [
    "defvar-keymap",
    "define-keymap",
    "keymap-set",
    "keymap-local-set",
    "keymap-global-set",
    "define-key",
    "local-set-key",
    "global-set-key",
];

/// Reports the reserved keys that a view binds. `package` tells whether the
/// view is a library file of a package. A package cannot bind the keys that
/// are reserved for users, and neither can a file that creates a keymap with
/// them, unless it is a user init file.
pub(crate) fn check(source: Source<'_>, forms: &[Form], package: bool, out: &mut Vec<Finding>) {
    let calls = source.calls(forms, &HEADS);
    if calls.is_empty() {
        return;
    }
    let reader = Reader(source);
    let user_init = user_init_view(source.view);
    for call in calls {
        let bindings = reader.bindings(&call.name, call.args);
        for (key, definition) in bindings.pairs {
            if source.is_nil(definition) {
                continue;
            }
            let read = if bindings.described {
                reader.description(key)
            } else {
                reader.key(key)
            };
            let Some((events, shown)) = read else {
                continue;
            };
            let mut messages = sequence_messages(&events, &shown, reader.is_keymap(definition));
            if package || (bindings.defines_keymap && !user_init) {
                messages.extend(user_key_message(&events, &shown));
            }
            let (start, end) = key.range();
            out.extend(messages.into_iter().map(|message| Finding {
                start,
                end,
                code: KEY_BINDING,
                message,
                lint: Some((Lint::Key, call.range.1)),
            }));
        }
    }
}

/// Whether the events come from the keyboard.
fn typed(events: &[Event]) -> bool {
    !events.iter().any(Event::is_pointer)
        && events
            .first()
            .and_then(Event::name)
            .is_none_or(|name| !PSEUDO_PREFIXES.contains(&name))
}

/// The violations that depend only on the key sequence. `ESC C-g` and
/// `ESC C-h` are other spellings of the single keys `C-M-g` and `C-M-h`.
fn sequence_messages(events: &[Event], shown: &str, prefix: bool) -> Vec<String> {
    let mut out = Vec::new();
    let [.., before, last] = events else {
        return out;
    };
    if !typed(events) {
        return out;
    }
    if last.is('\x07') && !before.is_escape(0) {
        out.push(format!(
            "Key sequence `{shown}` ends with `C-g`, which is reserved for canceling a partial key sequence"
        ));
    }
    if events
        .windows(2)
        .any(|pair| pair[1].is('\x08') && !pair[0].is_escape(0))
    {
        out.push(format!(
            "Key sequence `{shown}` binds `C-h` after a prefix, which is reserved for prefix help"
        ));
    }
    if last.is_escape(0) && !before.is_escape(META) && !prefix {
        out.push(format!(
            "Key sequence `{shown}` ends with `ESC` without a preceding `ESC`, preventing function-key escape sequences"
        ));
    }
    out
}

/// The violation of a key that is reserved for users.
fn user_key_message(events: &[Event], shown: &str) -> Option<String> {
    match events {
        [first, second, ..] if first.is('\x03') && second.is_letter() => Some(format!(
            "Key sequence `{shown}` starts with `C-c` and a letter, which is reserved for users"
        )),
        [first, ..] if first.is_user_function_key() => Some(format!(
            "Key sequence `{shown}` starts with `{}`, which is reserved for users",
            first.describe()
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::DiagnosticFilter;

    fn findings(uri: &str, text: &str) -> Vec<(String, String)> {
        crate::lsp::check_source(
            text.to_owned(),
            uri,
            None,
            None,
            &DiagnosticFilter::default(),
        )
        .into_iter()
        .filter(|item| item["Code"] == KEY_BINDING)
        .map(|item| {
            assert_eq!(item["Severity"], "warning");
            assert_eq!(item["Line"], item["EndLine"]);
            let line = text.lines().nth(item["Line"].as_u64().unwrap() as usize);
            let column = |key: &str| item[key].as_u64().unwrap() as usize;
            (
                line.unwrap()
                    .chars()
                    .skip(column("Character"))
                    .take(column("EndCharacter") - column("Character"))
                    .collect(),
                item["Message"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
    }

    /// The keys reported in a file that is not a package.
    fn keys(text: &str) -> Vec<String> {
        findings("file:///work/x.el", text)
            .into_iter()
            .map(|(key, _)| key)
            .collect()
    }

    /// The keys reported in a file with a `Package-Requires` header.
    fn package_keys(text: &str) -> Vec<String> {
        keys(&format!(
            ";; Package-Requires: ((emacs \"29.1\"))\n;;; Code:\n{text}"
        ))
    }

    #[test]
    fn descriptions_parse_like_key_parse() {
        let describe = |text: &str| {
            parse_description(text).map(|events| {
                events
                    .iter()
                    .map(Event::describe)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        };
        for (text, expected) in [
            ("C-c C-G", "C-c C-g"),
            ("C-c C-[", "C-c ESC"),
            ("C-c <ESC>", "C-c ESC"),
            ("C-c M-ESC", "C-c M-ESC"),
            ("C-c foo", "C-c f o o"),
            ("3*x", "x x x"),
            ("C-c \\7", "C-c C-g"),
            ("^g x", "C-g x"),
            ("C-S-g", "C-S-g"),
            ("<C-g>", "C-<g>"),
            ("C-<f5> <M-down>", "C-<f5> M-<down>"),
            ("<f5>x", "<f5> x"),
            ("a ;; comment", "a"),
            ("C-@ SPC DEL TAB RET", "C-@ SPC DEL TAB RET"),
            ("M-12 C--", "M-1 M-2 C--"),
        ] {
            assert_eq!(describe(text).as_deref(), Some(expected), "{text}");
        }
        assert_eq!(describe("C-foo"), None);
        assert_eq!(describe("<<undo>>"), None);
        for valid in ["C-c C-g", "<f5>", "C-M-<down>", "M-ESC ESC", "C-c ;", "é"] {
            assert!(valid_description(valid), "{valid}");
        }
        for invalid in ["C-c  g", "C-cC-g", "foo", "<C-f5>", "M-C-g", ""] {
            assert!(!valid_description(invalid), "{invalid}");
        }
    }

    #[test]
    fn keymap_definitions_report_reserved_sequences() {
        assert_eq!(
            findings(
                "file:///work/x.el",
                "(defvar-keymap x-map :doc \"C-c C-g\" :parent p :repeat (:exit (a))\n\
                 \"C-c C-g\" #'a\n\"C-c x C-h\" #'b\n\"C-c ESC\" #'c\n\"C-c a\" #'d\n\"<f5>\" #'e)"
            ),
            [
                (
                    "\"C-c C-g\"".to_owned(),
                    "Key sequence `C-c C-g` ends with `C-g`, which is reserved for canceling a partial key sequence".to_owned()
                ),
                (
                    "\"C-c x C-h\"".to_owned(),
                    "Key sequence `C-c x C-h` binds `C-h` after a prefix, which is reserved for prefix help".to_owned()
                ),
                (
                    "\"C-c x C-h\"".to_owned(),
                    "Key sequence `C-c x C-h` starts with `C-c` and a letter, which is reserved for users".to_owned()
                ),
                (
                    "\"C-c ESC\"".to_owned(),
                    "Key sequence `C-c ESC` ends with `ESC` without a preceding `ESC`, preventing function-key escape sequences".to_owned()
                ),
                (
                    "\"C-c a\"".to_owned(),
                    "Key sequence `C-c a` starts with `C-c` and a letter, which is reserved for users".to_owned()
                ),
                (
                    "\"<f5>\"".to_owned(),
                    "Key sequence `<f5>` starts with `<f5>`, which is reserved for users".to_owned()
                ),
            ]
        );
        let reserved = [
            "C-x C-g",
            "C-c C-h",
            "C-c C-h a",
            "C-c <escape>",
            "C-c C-[",
            "C-c A",
            "C-c é",
            "C-c S-a",
            "C-c a b",
            "<f6>",
            "<f7>",
            "<f8>",
            "<f9> x",
        ];
        let allowed = [
            "C-g",
            "C-h",
            "ESC",
            "ESC ESC",
            "M-ESC ESC",
            "ESC ESC ESC",
            "C-M-g",
            "ESC C-g",
            "C-c C-v",
            "C-c 1",
            "C-c ;",
            "C-c .",
            "C-c M-a",
            "C-c s-a",
            "C-c C-a",
            "C-x a",
            "<f4>",
            "<f10>",
            "C-<f5>",
            "S-<f5>",
            "C-c <f5>",
            "<remap> <foo>",
            "<menu-bar> <x> C-g",
            "<mode-line> C-h",
            "<mouse-1> C-g",
            "C-c <mouse-1>",
        ];
        for form in [
            "(defvar-keymap x-map {} #'x)",
            "(define-keymap :full t {} #'x)",
        ] {
            let bind = |key: &str| keys(&form.replace("{}", &format!("{key:?}")));
            for key in reserved {
                assert_eq!(bind(key), [format!("{key:?}")], "{form}");
            }
            for key in allowed {
                assert!(bind(key).is_empty(), "{form} {key}");
            }
        }
        assert!(
            keys("(defvar-keymap x-map \"C-c C-g\" nil \"C-c a\" 'nil \"C-c b\" ())").is_empty()
        );
        assert_eq!(
            keys("(defvar-keymap x-map :menu '(\"C-c C-g\" [a b]) \"C-c C-h\" #'x)"),
            ["\"C-c C-h\""]
        );
        assert!(
            keys("(defvar-keymap x-map \"C-c ESC\" (make-sparse-keymap) \"C-x ESC\" x-esc-map)")
                .is_empty()
        );
    }

    #[test]
    fn binding_calls_read_every_key_syntax() {
        for (form, key) in [
            ("(keymap-set m \"C-c C-g\" #'x)", "\"C-c C-g\""),
            ("(keymap-local-set \"C-c C-h\" #'x)", "\"C-c C-h\""),
            ("(keymap-global-set \"C-c C-g\" #'x)", "\"C-c C-g\""),
            ("(define-key m (kbd \"C-c C-g\") #'x)", "(kbd \"C-c C-g\")"),
            ("(define-key m \"\\C-c\\C-g\" #'x)", "\"\\C-c\\C-g\""),
            ("(define-key m \"\\^c\\7\" #'x)", "\"\\^c\\7\""),
            ("(define-key m [?\\C-c ?\\C-g] #'x)", "[?\\C-c ?\\C-g]"),
            ("(define-key m [3 7] #'x)", "[3 7]"),
            (
                "(define-key m [(control c) (control h)] #'x)",
                "[(control c) (control h)]",
            ),
            ("(define-key m [\"C-c C-g\"] #'x)", "[\"C-c C-g\"]"),
            ("(define-key m '[?\\C-c escape] #'x)", "'[?\\C-c escape]"),
            ("(local-set-key (kbd \"C-c ESC\") #'x)", "(kbd \"C-c ESC\")"),
            ("(global-set-key [?\\C-x ?\\e] #'x)", "[?\\C-x ?\\e]"),
        ] {
            assert_eq!(keys(form), [key], "{form}");
        }
        for form in [
            "(define-key m \"C-c C-g\" #'x)",
            "(define-key m \"\\e\\C-g\" #'x)",
            "(define-key m [remap undo] #'x)",
            "(define-key m [menu-bar file ?\\C-g] #'x)",
            "(define-key m [?\\C-c ?\\C-g] nil)",
            "(define-key m (kbd \"C-c C-g\") 'nil)",
            "(define-key m (kbd \"C-c C-g\") #'x t)",
            "(define-key m (kbd key) #'x)",
            "(define-key m `[?\\C-c ,key] #'x)",
            "(keymap-set m (kbd \"C-c C-g\") #'x)",
            "(keymap-set m \"C-c C-g\")",
            "'(keymap-set m \"C-c C-g\" x)",
            "(cl-flet ((keymap-set (a b c) a)) (keymap-set m \"C-c C-g\" 1))",
        ] {
            assert!(keys(form).is_empty(), "{form}");
        }
    }

    #[test]
    fn keys_for_users_are_reported_in_packages_and_new_keymaps() {
        let forms = [
            "(keymap-set m \"C-c a\" #'x)",
            "(keymap-local-set \"C-c a\" #'x)",
            "(keymap-global-set \"<f5>\" #'x)",
            "(define-key m (kbd \"C-c a\") #'x)",
            "(define-key m [?\\C-c ?a] #'x)",
            "(define-key m [f5] #'x)",
            "(local-set-key \"\\C-ca\" #'x)",
            "(global-set-key [(control c) (shift a)] #'x)",
            "(define-keymap :keymap m \"C-c a\" #'x)",
        ];
        for form in forms {
            assert!(keys(form).is_empty(), "{form}");
            assert_eq!(package_keys(form).len(), 1, "{form}");
        }
        let keymap = "(defvar-keymap x-map \"C-c a\" #'x \"C-c C-g\" #'y)";
        assert_eq!(keys(keymap), ["\"C-c a\"", "\"C-c C-g\""]);
        for init in ["file:///home/me/init.el", "file:///home/me/.emacs"] {
            let found = findings(init, keymap);
            assert_eq!(found.len(), 1, "{init}");
            assert_eq!(found[0].0, "\"C-c C-g\"");
        }
    }

    #[test]
    fn the_check_can_be_disabled() {
        let mut filter = DiagnosticFilter::default();
        filter.disable_static(&[KEY_BINDING.to_owned()]).unwrap();
        let text = "(defvar-keymap x-map \"C-c C-g\" #'x)";
        let check = |filter: &DiagnosticFilter| {
            crate::lsp::check_source(text.to_owned(), "file:///work/x.el", None, None, filter)
        };
        assert!(check(&filter).is_empty());
        assert_eq!(check(&DiagnosticFilter::default()).len(), 1);
    }
}

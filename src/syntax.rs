#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Root,
    List,
    Vector,
    Prefixed,
    Whitespace,
    Comment,
    Shebang,
    Skip,
    Symbol,
    Number,
    String,
    Char,
    Atom,
    Open,
    HashOpen,
    RecordOpen,
    Close,
    OpenBracket,
    HashBracket,
    CharTableOpen,
    CloseBracket,
    Dot,
    Quote,
    Backquote,
    Comma,
    CommaAt,
    Function,
    Label,
    Reference,
    Error,
}

impl Kind {
    pub fn is_trivia(self) -> bool {
        matches!(
            self,
            Kind::Whitespace | Kind::Comment | Kind::Shebang | Kind::Skip
        )
    }

    fn is_prefix(self) -> bool {
        matches!(
            self,
            Kind::Quote
                | Kind::Backquote
                | Kind::Comma
                | Kind::CommaAt
                | Kind::Function
                | Kind::Label
        )
    }

    fn closer(self) -> Option<u8> {
        match self {
            Kind::Open | Kind::HashOpen | Kind::RecordOpen => Some(b')'),
            Kind::OpenBracket | Kind::HashBracket | Kind::CharTableOpen => Some(b']'),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub kind: Kind,
    pub len: usize,
    pub error: bool,
    pub children: Vec<Node>,
}

impl Node {
    fn token(kind: Kind, len: usize, error: bool) -> Self {
        Self {
            kind,
            len,
            error,
            children: Vec::new(),
        }
    }

    fn branch(kind: Kind, children: Vec<Node>, error: bool) -> Self {
        Self {
            kind,
            len: children.iter().map(|child| child.len).sum(),
            error,
            children,
        }
    }

    pub fn is_token(&self) -> bool {
        matches!(
            self.kind,
            Kind::Root | Kind::List | Kind::Vector | Kind::Prefixed
        )
        .then_some(())
        .is_none()
    }

    pub fn errors(&self) -> usize {
        usize::from(self.error) + self.children.iter().map(Node::errors).sum::<usize>()
    }

    pub fn significant(&self) -> impl Iterator<Item = &Node> {
        self.children.iter().filter(|child| !child.kind.is_trivia())
    }

    pub fn write_tokens(&self, source: &[u8], offset: usize, out: &mut Vec<u8>) -> usize {
        if self.is_token() {
            out.extend_from_slice(&source[offset..offset + self.len]);
            return offset + self.len;
        }
        self.children
            .iter()
            .fold(offset, |at, child| child.write_tokens(source, at, out))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coding {
    Utf8,
    Big5,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tree {
    pub root: Node,
    pub coding: Coding,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reparse {
    pub restart: usize,
    pub resumed: Option<usize>,
    pub full: bool,
}

struct Lexer<'a> {
    bytes: &'a [u8],
    coding: Coding,
}

fn delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'"' | b'\'' | b';' | b'#' | b'(' | b')' | b'[' | b']' | b'`' | b','
    )
}

impl Lexer<'_> {
    fn char_len(&self, at: usize) -> usize {
        let bytes = self.bytes;
        let Some(&lead) = bytes.get(at) else {
            return 0;
        };
        if lead < 0x80 {
            return 1;
        }
        let want = match self.coding {
            Coding::Big5 => {
                return if (0x81..=0xfe).contains(&lead) && at + 1 < bytes.len() {
                    2
                } else {
                    1
                };
            }
            Coding::Utf8 => match lead {
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                0xf8..=0xfb => 5,
                _ => 1,
            },
        };
        if at + want <= bytes.len()
            && bytes[at + 1..at + want]
                .iter()
                .all(|byte| (0x80..=0xbf).contains(byte))
        {
            want
        } else {
            1
        }
    }

    fn blank(&self, at: usize) -> Option<usize> {
        let byte = *self.bytes.get(at)?;
        if byte <= 32 {
            return Some(1);
        }
        (self.coding == Coding::Utf8 && self.bytes[at..].starts_with(&[0xc2, 0xa0])).then_some(2)
    }

    fn ends_symbol(&self, at: usize) -> bool {
        match self.bytes.get(at) {
            None => true,
            Some(&byte) => self.blank(at).is_some() || (byte < 0x80 && delimiter(byte)),
        }
    }

    fn symbol_end(&self, mut at: usize) -> (usize, bool) {
        let mut error = false;
        while !self.ends_symbol(at) {
            if self.bytes[at] == b'\\' {
                at += 1;
                if at >= self.bytes.len() {
                    error = true;
                    break;
                }
            }
            at += self.char_len(at);
        }
        (at, error)
    }

    fn digits(&self, mut at: usize, radix: u32) -> usize {
        while self
            .bytes
            .get(at)
            .is_some_and(|byte| (*byte as char).is_digit(radix))
        {
            at += 1;
        }
        at
    }

    fn escape_end(&self, at: usize) -> Option<usize> {
        let bytes = self.bytes;
        let byte = *bytes.get(at)?;
        let next = bytes.get(at + 1).copied();
        Some(match byte {
            b'C' | b'M' | b'S' | b'H' | b'A' | b's' if next == Some(b'-') => {
                self.char_spec_end(at + 2)?
            }
            b'^' => self.char_spec_end(at + 1)?,
            b'x' => {
                let end = self.digits(at + 1, 16);
                end.max(at + 1)
            }
            b'u' | b'U' => {
                let limit = if byte == b'u' { 4 } else { 8 };
                let mut end = at + 1;
                while end < at + 1 + limit && bytes.get(end).is_some_and(u8::is_ascii_hexdigit) {
                    end += 1;
                }
                end
            }
            b'N' if next == Some(b'{') => {
                let close = bytes[at..].iter().position(|byte| *byte == b'}')?;
                at + close + 1
            }
            b'0'..=b'7' => {
                let mut end = at + 1;
                while end < at + 3 && matches!(bytes.get(end), Some(b'0'..=b'7')) {
                    end += 1;
                }
                end
            }
            _ => at + self.char_len(at),
        })
    }

    fn char_spec_end(&self, at: usize) -> Option<usize> {
        match self.bytes.get(at)? {
            b'\\' => self.escape_end(at + 1),
            _ => Some(at + self.char_len(at)),
        }
    }

    fn char_literal(&self, at: usize) -> (usize, bool) {
        if matches!(self.bytes.get(at + 1), Some(b' ' | b'\t')) {
            return (at + 2, false);
        }
        let Some(end) = self.char_spec_end(at + 1) else {
            return (self.bytes.len(), true);
        };
        let valid = match self.bytes.get(end) {
            None => true,
            Some(&byte) => {
                byte <= 32
                    || matches!(
                        byte,
                        b'"' | b'\''
                            | b';'
                            | b'('
                            | b')'
                            | b'['
                            | b']'
                            | b'#'
                            | b'?'
                            | b'`'
                            | b','
                            | b'.'
                    )
            }
        };
        if valid {
            (end, false)
        } else {
            (self.symbol_end(end).0, true)
        }
    }

    fn string_end(&self, mut at: usize) -> (usize, bool) {
        while at < self.bytes.len() {
            match self.bytes[at] {
                b'"' => return (at + 1, false),
                b'\\' => {
                    at += 1;
                    at += self.char_len(at);
                }
                _ => at += self.char_len(at),
            }
        }
        (at, true)
    }

    fn line_end(&self, at: usize) -> usize {
        self.bytes[at..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(self.bytes.len(), |offset| at + offset)
    }

    fn hash(&self, at: usize) -> (Kind, usize, bool) {
        let bytes = self.bytes;
        let error = |end: usize| (Kind::Error, end.min(bytes.len()), true);
        let Some(&next) = bytes.get(at + 1) else {
            return error(at + 1);
        };
        match next {
            b'\'' => (Kind::Function, at + 2, false),
            b'#' | b'$' => (Kind::Atom, at + 2, false),
            b's' => {
                if bytes.get(at + 2) == Some(&b'(') {
                    (Kind::RecordOpen, at + 3, false)
                } else {
                    error(at + 2)
                }
            }
            b'^' => {
                let caret = if bytes.get(at + 2) == Some(&b'^') {
                    at + 3
                } else {
                    at + 2
                };
                if bytes.get(caret) == Some(&b'[') {
                    (Kind::CharTableOpen, caret + 1, false)
                } else {
                    error(caret)
                }
            }
            b'(' => (Kind::HashOpen, at + 2, false),
            b'[' => (Kind::HashBracket, at + 2, false),
            b'&' => {
                let digits = self.digits(at + 2, 10);
                if digits > at + 2 && bytes.get(digits) == Some(&b'"') {
                    let (end, unterminated) = self.string_end(digits + 1);
                    (Kind::Atom, end, unterminated)
                } else {
                    error(digits)
                }
            }
            b'!' => (Kind::Shebang, self.line_end(at), false),
            b'x' | b'X' | b'o' | b'O' | b'b' | b'B' => {
                let (end, escaped) = self.symbol_end(at + 2);
                (Kind::Number, end, escaped || end == at + 2)
            }
            b'@' => {
                let mut end = at + 2;
                let mut skip: usize = 0;
                let mut digits = 0;
                while let Some(byte @ b'0'..=b'9') = bytes.get(end) {
                    skip = skip
                        .saturating_mul(10)
                        .saturating_add(usize::from(byte - b'0'));
                    end += 1;
                    digits += 1;
                    if digits == 2 && skip == 0 {
                        return (Kind::Atom, bytes.len(), false);
                    }
                }
                if skip == 0 {
                    return (Kind::Skip, end, false);
                }
                let after = end + self.char_len(end);
                let stop = bytes
                    .get(after..)
                    .and_then(|rest| rest.iter().position(|byte| *byte == 0x1f))
                    .map_or(bytes.len(), |offset| after + offset + 1);
                (Kind::Skip, stop, false)
            }
            b':' | b'_' => {
                let (end, escaped) = self.symbol_end(at + 2);
                (Kind::Symbol, end, escaped)
            }
            b'0'..=b'9' => {
                let digits = self.digits(at + 1, 10);
                match bytes.get(digits) {
                    Some(b'=') => (Kind::Label, digits + 1, false),
                    Some(b'#') => (Kind::Reference, digits + 1, false),
                    Some(b'r' | b'R') => {
                        let (end, escaped) = self.symbol_end(digits + 1);
                        (Kind::Number, end, escaped || end == digits + 1)
                    }
                    _ => error(digits),
                }
            }
            _ => error(at + 1 + self.char_len(at + 1)),
        }
    }

    fn next(&self, at: usize) -> (Kind, usize, bool) {
        let bytes = self.bytes;
        if self.blank(at).is_some() {
            let mut end = at;
            while let Some(width) = self.blank(end) {
                end += width;
            }
            return (Kind::Whitespace, end, false);
        }
        match bytes[at] {
            b';' => (Kind::Comment, self.line_end(at), false),
            b'(' => (Kind::Open, at + 1, false),
            b')' => (Kind::Close, at + 1, false),
            b'[' => (Kind::OpenBracket, at + 1, false),
            b']' => (Kind::CloseBracket, at + 1, false),
            b'\'' => (Kind::Quote, at + 1, false),
            b'`' => (Kind::Backquote, at + 1, false),
            b',' if bytes.get(at + 1) == Some(&b'@') => (Kind::CommaAt, at + 2, false),
            b',' => (Kind::Comma, at + 1, false),
            b'"' => {
                let (end, unterminated) = self.string_end(at + 1);
                (Kind::String, end, unterminated)
            }
            b'?' => {
                let (end, error) = self.char_literal(at);
                (Kind::Char, end, error)
            }
            b'#' => self.hash(at),
            b'.' if bytes.get(at + 1).is_none_or(|&next| {
                self.blank(at + 1).is_some()
                    || matches!(
                        next,
                        b'"' | b'\'' | b';' | b'(' | b'[' | b'#' | b'?' | b'`' | b','
                    )
            }) =>
            {
                (Kind::Dot, at + 1, false)
            }
            _ => {
                let (end, error) = self.symbol_end(at);
                let token = &bytes[at..end];
                let kind = if !token.contains(&b'\\') && is_number(token) {
                    Kind::Number
                } else {
                    Kind::Symbol
                };
                (kind, end, error)
            }
        }
    }
}

pub fn is_number(token: &[u8]) -> bool {
    let body = token
        .strip_prefix(b"+")
        .or_else(|| token.strip_prefix(b"-"));
    let body = body.unwrap_or(token);
    let (mantissa, exponent) = match body.iter().position(|byte| *byte == b'e' || *byte == b'E') {
        Some(index) => (&body[..index], Some(&body[index + 1..])),
        None => (body, None),
    };
    let (integer, fraction) = match mantissa.iter().position(|byte| *byte == b'.') {
        Some(index) => (&mantissa[..index], Some(&mantissa[index + 1..])),
        None => (mantissa, None),
    };
    let digits = |part: &[u8]| part.iter().all(u8::is_ascii_digit);
    if !digits(integer) || !fraction.is_none_or(digits) {
        return false;
    }
    let fraction_len = fraction.map_or(0, <[u8]>::len);
    if integer.is_empty() && fraction_len == 0 {
        return false;
    }
    match exponent {
        None => true,
        Some(exponent) => {
            let exponent = exponent
                .strip_prefix(b"+")
                .or_else(|| exponent.strip_prefix(b"-"))
                .unwrap_or(exponent);
            (!exponent.is_empty() && digits(exponent))
                || ((exponent == b"INF" || exponent == b"NaN") && !integer.is_empty())
        }
    }
}

struct Frame {
    kind: Kind,
    children: Vec<Node>,
    closer: Option<u8>,
}

impl Frame {
    fn finish(self, closed: bool) -> Node {
        let kind = match self.kind {
            Kind::Open | Kind::HashOpen | Kind::RecordOpen => Kind::List,
            Kind::OpenBracket | Kind::HashBracket | Kind::CharTableOpen => Kind::Vector,
            _ => Kind::Prefixed,
        };
        let complete = if kind == Kind::Prefixed {
            self.children
                .iter()
                .skip(1)
                .any(|child| !child.kind.is_trivia())
        } else {
            closed
        };
        let mut children = self.children;
        if self.kind == Kind::Open {
            mark_dots(&mut children);
        }
        Node::branch(kind, children, !complete)
    }
}

fn mark_dots(children: &mut [Node]) {
    let significant: Vec<usize> = (0..children.len())
        .filter(|index| {
            let kind = children[*index].kind;
            !kind.is_trivia() && kind != Kind::Open && kind != Kind::Close
        })
        .collect();
    let dots: Vec<usize> = significant
        .iter()
        .copied()
        .filter(|index| children[*index].kind == Kind::Dot)
        .collect();
    let valid = match dots.as_slice() {
        [] => true,
        [dot] => significant.last().is_some_and(|last| {
            significant.len() >= 2 && significant[significant.len() - 2] == *dot && last != dot
        }),
        _ => false,
    };
    if !valid {
        for dot in dots {
            children[dot].error = true;
        }
    }
}

const MAX_DEPTH: usize = 512;

struct Parser<'a> {
    lexer: Lexer<'a>,
    stack: Vec<Frame>,
    top: Vec<Node>,
}

impl Parser<'_> {
    fn push(&mut self, node: Node) {
        let mut node = node;
        loop {
            match self.stack.last_mut() {
                None => {
                    self.top.push(node);
                    return;
                }
                Some(frame) => {
                    let completes = frame.closer.is_none() && !node.kind.is_trivia();
                    frame.children.push(node);
                    if !completes {
                        return;
                    }
                    let frame = self.stack.pop().expect("a frame exists");
                    node = frame.finish(true);
                }
            }
        }
    }

    fn close(&mut self, token: Node, closer: u8) {
        let Some(depth) = self
            .stack
            .iter()
            .rposition(|frame| frame.closer == Some(closer))
        else {
            let mut token = token;
            token.error = true;
            self.push(token);
            return;
        };
        let innermost = self
            .stack
            .iter()
            .rposition(|frame| frame.closer.is_some())
            .expect("a delimited frame exists");
        if innermost != depth {
            let mut token = token;
            token.error = true;
            self.push(token);
            return;
        }
        while self.stack.len() > depth + 1 {
            let frame = self.stack.pop().expect("a prefix frame exists");
            let node = frame.finish(false);
            self.stack
                .last_mut()
                .expect("the delimited frame exists")
                .children
                .push(node);
        }
        let mut frame = self.stack.pop().expect("the delimited frame exists");
        frame.children.push(token);
        let node = frame.finish(true);
        self.push(node);
    }

    fn top_level_complete(&self) -> bool {
        self.stack.is_empty()
    }

    fn step(&mut self, at: usize) -> usize {
        let (kind, end, error) = self.lexer.next(at);
        let token = Node::token(kind, end - at, error);
        if let Some(closer) = kind.closer() {
            if self.stack.len() < MAX_DEPTH {
                self.stack.push(Frame {
                    kind,
                    children: vec![token],
                    closer: Some(closer),
                });
            } else {
                let mut token = token;
                token.error = true;
                self.push(token);
            }
        } else if kind.is_prefix() {
            if self.stack.len() < MAX_DEPTH {
                self.stack.push(Frame {
                    kind,
                    children: vec![token],
                    closer: None,
                });
            } else {
                let mut token = token;
                token.error = true;
                self.push(token);
            }
        } else if kind == Kind::Close {
            self.close(token, b')');
        } else if kind == Kind::CloseBracket {
            self.close(token, b']');
        } else if kind == Kind::Dot {
            let in_list = self
                .stack
                .last()
                .is_some_and(|frame| frame.kind == Kind::Open);
            let mut token = token;
            token.error = !in_list;
            if in_list {
                self.stack
                    .last_mut()
                    .expect("a list frame exists")
                    .children
                    .push(token);
            } else {
                self.push(token);
            }
        } else {
            self.push(token);
        }
        end
    }

    fn finish(&mut self) {
        while let Some(frame) = self.stack.pop() {
            let node = frame.finish(false);
            match self.stack.last_mut() {
                Some(parent) => parent.children.push(node),
                None => self.top.push(node),
            }
        }
    }
}

fn coding_value(line: &[u8]) -> Option<&[u8]> {
    let at = line
        .windows(7)
        .position(|window| window.eq_ignore_ascii_case(b"coding:"))?;
    let value = line[at + 7..].trim_ascii_start();
    let end = value
        .iter()
        .position(|byte| byte.is_ascii_whitespace() || *byte == b';')
        .unwrap_or(value.len());
    Some(&value[..end])
}

pub(crate) fn coding_cookie(bytes: &[u8]) -> Option<&[u8]> {
    let mut lines = bytes.split(|byte| *byte == b'\n');
    let first = lines.next().unwrap_or_default();
    let header = if first.starts_with(b"#!") {
        lines.next().unwrap_or_default()
    } else {
        first
    };
    let header = header
        .windows(3)
        .position(|window| window == b"-*-")
        .and_then(|at| coding_value(&header[at..]));
    let tail = &bytes[bytes.len().saturating_sub(3000)..];
    let trailer = tail
        .windows(16)
        .rposition(|window| window == b"Local Variables:")
        .and_then(|at| {
            tail[at..]
                .split(|byte| *byte == b'\n')
                .take_while(|line| !line.windows(4).any(|window| window == b"End:"))
                .find_map(coding_value)
        });
    header.or(trailer)
}

fn detect_coding(bytes: &[u8]) -> Coding {
    match coding_cookie(bytes) {
        Some(value) if value.to_ascii_lowercase().windows(4).any(|w| w == b"big5") => Coding::Big5,
        _ => Coding::Utf8,
    }
}

fn parse_from(bytes: &[u8], coding: Coding, start: usize) -> Vec<Node> {
    let mut parser = Parser {
        lexer: Lexer { bytes, coding },
        stack: Vec::new(),
        top: Vec::new(),
    };
    let mut at = start;
    while at < bytes.len() {
        at = parser.step(at);
    }
    parser.finish();
    parser.top
}

impl Tree {
    pub fn parse(bytes: &[u8]) -> Self {
        Self::parse_with(bytes, detect_coding(bytes))
    }

    pub fn parse_str(text: &str) -> Self {
        Self::parse_with(text.as_bytes(), Coding::Utf8)
    }

    fn parse_with(bytes: &[u8], coding: Coding) -> Self {
        let children = parse_from(bytes, coding, 0);
        Self {
            root: Node::branch(Kind::Root, children, false),
            coding,
        }
    }

    pub fn len(&self) -> usize {
        self.root.len
    }

    pub fn is_empty(&self) -> bool {
        self.root.len == 0
    }

    pub fn errors(&self) -> usize {
        self.root.errors()
    }

    pub fn forms(&self) -> usize {
        self.root.significant().count()
    }

    pub fn reconstruct(&self, source: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(source.len());
        self.root.write_tokens(source, 0, &mut out);
        out
    }

    pub fn edit(&mut self, text: &[u8], start: usize, old_end: usize, new_end: usize) -> Reparse {
        if self.coding != Coding::Utf8 {
            *self = Self::parse_with(text, self.coding);
            return Reparse {
                restart: 0,
                resumed: None,
                full: true,
            };
        }
        let old = std::mem::take(&mut self.root.children);
        let mut boundaries = Vec::with_capacity(old.len() + 1);
        let mut offset = 0;
        for child in &old {
            boundaries.push(offset);
            offset += child.len;
        }
        let first = boundaries
            .iter()
            .rposition(|boundary| *boundary < start)
            .unwrap_or(0);
        let restart = boundaries.get(first).copied().unwrap_or(0);
        let mut children: Vec<Node> = old[..first].to_vec();
        let mut parser = Parser {
            lexer: Lexer {
                bytes: text,
                coding: Coding::Utf8,
            },
            stack: Vec::new(),
            top: Vec::new(),
        };
        let mut at = restart;
        let mut resumed = None;
        while at < text.len() {
            at = parser.step(at);
            if parser.top_level_complete()
                && at >= new_end
                && let Some(old_at) = (at + old_end).checked_sub(new_end)
                && old_at >= old_end
                && let Ok(index) = boundaries.binary_search(&old_at)
            {
                resumed = Some(at);
                children.append(&mut parser.top);
                children.extend_from_slice(&old[index..]);
                break;
            }
        }
        if resumed.is_none() {
            parser.finish();
            children.append(&mut parser.top);
        }
        self.root = Node::branch(Kind::Root, children, false);
        Reparse {
            restart,
            resumed,
            full: restart == 0 && resumed.is_none(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(Kind, String, bool)> {
        let tree = Tree::parse_str(text);
        let mut offset = 0;
        tree.root
            .children
            .iter()
            .map(|child| {
                let item = (
                    child.kind,
                    text[offset..offset + child.len].to_owned(),
                    child.errors() > 0,
                );
                offset += child.len;
                item
            })
            .filter(|item| !item.0.is_trivia())
            .collect()
    }

    #[test]
    fn reads_the_full_reader_syntax_without_errors() {
        let text = include_str!("../tests/fixtures/reader.el");
        let tree = Tree::parse_str(text);
        assert_eq!(tree.reconstruct(text.as_bytes()), text.as_bytes());
        assert_eq!(tree.errors(), 0, "{:#?}", kinds(text));
    }

    #[test]
    fn tokens_follow_the_emacs_reader() {
        let cases = [
            ("foo\\ bar", Kind::Symbol),
            ("?\\)", Kind::Char),
            ("?\\C-x", Kind::Char),
            ("?\\N{LATIN SMALL LETTER A}", Kind::Char),
            ("?\\M-\\C-a", Kind::Char),
            ("?\\^?", Kind::Char),
            ("? ", Kind::Char),
            ("?😀", Kind::Char),
            ("#'car", Kind::Prefixed),
            ("#(\"abc\" 0 1 (face bold))", Kind::List),
            ("#s(hash-table data (a 1))", Kind::List),
            ("[1 2 3]", Kind::Vector),
            ("#1=(a . #1#)", Kind::Prefixed),
            ("#x1F", Kind::Number),
            ("#24r1k", Kind::Number),
            ("1.0e+INF", Kind::Number),
            ("-1.5", Kind::Number),
            ("1+", Kind::Symbol),
            ("#:uninterned", Kind::Symbol),
            ("#_noshorthand", Kind::Symbol),
            ("##", Kind::Atom),
            ("#&5\"\\37\"", Kind::Atom),
            ("`(a ,b ,@c)", Kind::Prefixed),
            ("\"line\\\"break\"", Kind::String),
            ("#^[nil nil x]", Kind::Vector),
        ];
        for (text, kind) in cases {
            let items = kinds(text);
            assert_eq!(items.len(), 1, "{text}: {items:?}");
            assert_eq!(items[0].0, kind, "{text}");
            assert!(!items[0].2, "{text} has an error");
            assert_eq!(items[0].1, text);
        }
    }

    #[test]
    fn broken_input_is_recovered_and_kept() {
        for text in [
            "(defun f (x) \"unterminated",
            "(a b",
            ")) (a)",
            "(a ']",
            "'",
            "?ab",
            "#<buffer x>",
            "(a . b . c)",
            "(a] b)",
        ] {
            let tree = Tree::parse_str(text);
            assert!(tree.errors() > 0, "{text}");
            assert_eq!(tree.reconstruct(text.as_bytes()), text.as_bytes());
        }
        assert_eq!(kinds(")) (a)").last().unwrap().1, "(a)");
    }

    #[test]
    fn skip_and_shebang_are_trivia() {
        let text = "#!/usr/bin/env emacs\n#@5 abcd\x1f(a)\n#@00 (ignored";
        let tree = Tree::parse_str(text);
        assert_eq!(tree.errors(), 0);
        assert_eq!(tree.forms(), 2);
        assert_eq!(kinds(text)[0].1, "(a)");
    }

    #[test]
    fn big5_trailing_bytes_stay_inside_strings() {
        let mut bytes = b";; -*- coding: cn-big5 -*-\n(a \"".to_vec();
        bytes.extend_from_slice(&[0xa5, 0x5c, 0xa6, 0x22]);
        bytes.extend_from_slice(b"\" b)\n");
        let tree = Tree::parse(&bytes);
        assert_eq!(tree.coding, Coding::Big5);
        assert_eq!(tree.errors(), 0);
        assert_eq!(tree.forms(), 1);
        assert_eq!(tree.reconstruct(&bytes), bytes);
    }

    #[test]
    fn deeply_nested_input_round_trips_clones_and_drops() {
        let text = "(".repeat(1_000_000);
        let tree = Tree::parse_str(&text);
        let cloned = tree.clone();
        assert!(cloned.errors() > 0);
        assert_eq!(cloned.reconstruct(text.as_bytes()), text.as_bytes());
        drop(cloned);
        drop(tree);
    }
}

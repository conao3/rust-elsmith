use serde_json::{Value, json};

use crate::analysis::{Analysis, Definition, Occurrence, Role, Space};
use crate::position::{self, Encoding, Position, Resolution};
use crate::syntax::{Kind, Node, Tree};

pub struct Lines<'a> {
    text: &'a str,
    ranges: Vec<(usize, usize)>,
    encoding: Encoding,
}

impl<'a> Lines<'a> {
    pub fn new(text: &'a str, encoding: Encoding) -> Self {
        Self {
            text,
            ranges: position::line_ranges(text).collect(),
            encoding,
        }
    }

    pub fn offset(&self, position: Position) -> Option<usize> {
        let (start, end) = *self.ranges.get(position.line as usize)?;
        let line = &self.text[start..end];
        match position::resolve(self.encoding, line, position.character) {
            Resolution::Exact(n) | Resolution::Clamped(n) => Some(
                start
                    + line
                        .char_indices()
                        .nth(n)
                        .map_or(line.len(), |(index, _)| index),
            ),
            Resolution::SplitsChar(_) => None,
        }
    }

    pub fn line(&self, offset: usize) -> usize {
        self.ranges
            .partition_point(|(start, _)| *start <= offset)
            .saturating_sub(1)
    }

    pub fn point(&self, offset: usize) -> (usize, u64) {
        let line = self.line(offset);
        let (start, end) = self.ranges[line];
        let column = offset.clamp(start, end);
        let prefix = &self.text[start..column];
        let chars = prefix.chars().count();
        (line, position::offset(self.encoding, prefix, chars))
    }

    pub fn line_start(&self, line: usize) -> Option<usize> {
        self.ranges.get(line).map(|(start, _)| *start)
    }

    pub fn position(&self, offset: usize) -> Value {
        let (line, character) = self.point(offset);
        json!({"line": line, "character": character})
    }

    pub fn range(&self, start: usize, end: usize) -> Value {
        json!({"start": self.position(start), "end": self.position(end)})
    }
}

fn location(uri: &str, lines: &Lines, start: usize, end: usize) -> Value {
    json!({"uri": uri, "range": lines.range(start, end)})
}

fn target<'a>(analysis: &'a Analysis, lines: &Lines, position: Position) -> Option<&'a Occurrence> {
    analysis.occurrence_at(lines.offset(position)?)
}

fn definitions_for<'a>(
    analysis: &'a Analysis,
    occurrence: &'a Occurrence,
    declarations: bool,
) -> impl Iterator<Item = &'a Definition> {
    analysis.definitions.iter().filter(move |definition| {
        definition.name == occurrence.name
            && definition.space == occurrence.space
            && definition.declaration == declarations
    })
}

pub(crate) fn definition(
    uri: &str,
    lines: &Lines,
    analysis: &Analysis,
    position: Position,
    declaration: bool,
) -> Value {
    let Some(occurrence) = target(analysis, lines, position) else {
        return Value::Null;
    };
    if let Some(id) = occurrence.binder {
        let binder = &analysis.binders[id];
        return json!([location(uri, lines, binder.start, binder.end)]);
    }
    if occurrence.role == Role::Quoted {
        return Value::Null;
    }
    let mut found: Vec<&Definition> = definitions_for(analysis, occurrence, declaration).collect();
    if found.is_empty() {
        found = definitions_for(analysis, occurrence, !declaration).collect();
    }
    if found.is_empty() {
        return Value::Null;
    }
    Value::Array(
        found
            .into_iter()
            .map(|definition| location(uri, lines, definition.selection.0, definition.selection.1))
            .collect(),
    )
}

pub(crate) fn references(
    uri: &str,
    lines: &Lines,
    analysis: &Analysis,
    position: Position,
    include_declaration: bool,
) -> Value {
    let Some(occurrence) = target(analysis, lines, position) else {
        return json!([]);
    };
    Value::Array(
        analysis
            .related(occurrence)
            .filter(|related| {
                include_declaration
                    || !matches!(
                        related.role,
                        Role::Definition | Role::Declaration | Role::Binding
                    )
            })
            .map(|related| location(uri, lines, related.start, related.end))
            .collect(),
    )
}

pub(crate) fn highlight(lines: &Lines, analysis: &Analysis, position: Position) -> Value {
    let Some(occurrence) = target(analysis, lines, position) else {
        return json!([]);
    };
    let mut items: Vec<Value> = analysis
        .related(occurrence)
        .map(|related| {
            let kind = match related.role {
                Role::Definition | Role::Declaration | Role::Binding | Role::Write => 3,
                _ => 2,
            };
            json!({"range": lines.range(related.start, related.end), "kind": kind})
        })
        .collect();
    if occurrence.binder.is_none() {
        items.extend(
            analysis
                .occurrences
                .iter()
                .filter(|other| {
                    other.role == Role::Quoted
                        && other.name == occurrence.name
                        && occurrence.role != Role::Quoted
                })
                .map(|other| json!({"range": lines.range(other.start, other.end), "kind": 1})),
        );
    }
    Value::Array(items)
}

struct Item {
    name: String,
    detail: String,
    kind: u32,
    range: (usize, usize),
    selection: (usize, usize),
    level: usize,
    children: Vec<Item>,
}

impl Item {
    fn contains(&self, other: &Item) -> bool {
        self.range.0 <= other.range.0 && other.range.1 <= self.range.1
    }

    fn json(&self, lines: &Lines) -> Value {
        let mut value = json!({
            "name": self.name,
            "detail": self.detail,
            "kind": self.kind,
            "range": lines.range(self.range.0, self.range.1),
            "selectionRange": lines.range(self.selection.0, self.selection.1),
        });
        if !self.children.is_empty() {
            value["children"] = Value::Array(
                self.children
                    .iter()
                    .map(|child| child.json(lines))
                    .collect(),
            );
        }
        value
    }
}

pub(crate) fn symbol_kind_of(
    name: &str,
    space: Space,
    kind: &str,
    origin: &crate::analysis::Origin,
) -> u32 {
    let generated = matches!(origin, crate::analysis::Origin::Generated(_));
    match (kind, space) {
        ("cl-defstruct", Space::Type) => 23,
        ("defclass", Space::Type) => 5,
        ("cl-defstruct" | "defclass", Space::Function) if name.starts_with("make-") => 9,
        ("cl-defstruct" | "defclass", Space::Function) => 8,
        ("cl-defmethod", _) => 6,
        ("defconst", _) => 14,
        (_, Space::Value) if generated => 13,
        (_, Space::Value | Space::Face) => 13,
        (_, Space::Feature) => 4,
        (_, Space::Group) => 3,
        _ => 12,
    }
}

pub(crate) fn symbol_kind(definition: &Definition) -> u32 {
    symbol_kind_of(
        &definition.name,
        definition.space,
        &definition.kind,
        &definition.origin,
    )
}

struct Section<'a> {
    level: usize,
    name: &'a str,
    line_start: usize,
    line_end: usize,
    end: usize,
}

fn sections<'a>(tree: &Tree, text: &'a str) -> Vec<Section<'a>> {
    let mut sections: Vec<Section<'_>> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let file_end = text.trim_end().len();
    let mut offset = 0;
    for node in &tree.root.children {
        let start = offset;
        offset += node.len;
        if node.kind != Kind::Comment || start == 0 || text.as_bytes()[start - 1] != b'\n' {
            continue;
        }
        let body = text[start..offset].trim_end_matches('\r');
        let semis = body.bytes().take_while(|byte| *byte == b';').count();
        if semis < 3 || body[semis..].starts_with("###") {
            continue;
        }
        let name = body[semis..].trim();
        if name.is_empty() || name.ends_with("ends here") {
            continue;
        }
        let level = semis - 2;
        let end = text[..start].trim_end().len();
        while let Some(&index) = open.last()
            && sections[index].level >= level
        {
            sections[index].end = end;
            open.pop();
        }
        open.push(sections.len());
        sections.push(Section {
            level,
            name,
            line_start: start,
            line_end: start + body.len(),
            end: file_end,
        });
    }
    sections
}

pub(crate) fn document_symbols(tree: &Tree, lines: &Lines, analysis: &Analysis) -> Value {
    let mut items: Vec<Item> = sections(tree, lines.text)
        .into_iter()
        .map(|section| Item {
            name: section.name.to_owned(),
            detail: String::new(),
            kind: 15,
            range: (section.line_start, section.end.max(section.line_end)),
            selection: (section.line_start, section.line_end),
            level: section.level,
            children: Vec::new(),
        })
        .collect();
    let mut definitions: Vec<&Definition> = analysis
        .definitions
        .iter()
        .filter(|definition| !definition.declaration && !definition.name.is_empty())
        .collect();
    definitions.sort_by_key(|definition| (definition.range.0, definition.selection.0));
    let mut forms: Vec<Item> = Vec::new();
    for definition in definitions {
        let item = Item {
            name: definition.name.clone(),
            detail: definition.kind.clone(),
            kind: symbol_kind(definition),
            range: definition.range,
            selection: definition.selection,
            level: usize::MAX,
            children: Vec::new(),
        };
        match forms.last_mut() {
            Some(primary) if primary.range == item.range => primary.children.push(item),
            _ => forms.push(item),
        }
    }
    items.extend(forms);
    items.sort_by(|a, b| {
        a.range
            .0
            .cmp(&b.range.0)
            .then(b.range.1.cmp(&a.range.1))
            .then(a.level.cmp(&b.level))
    });
    let mut stack: Vec<Item> = Vec::new();
    let mut roots: Vec<Item> = Vec::new();
    for item in items {
        while let Some(top) = stack.last() {
            if top.contains(&item) && top.level < item.level {
                break;
            }
            let done = stack.pop().expect("an item is on the stack");
            match stack.last_mut() {
                Some(parent) => parent.children.push(done),
                None => roots.push(done),
            }
        }
        stack.push(item);
    }
    while let Some(done) = stack.pop() {
        match stack.last_mut() {
            Some(parent) => parent.children.push(done),
            None => roots.push(done),
        }
    }
    Value::Array(roots.iter().map(|item| item.json(lines)).collect())
}

type Fold = (usize, usize, Option<&'static str>);

fn collect_folds(
    node: &Node,
    offset: usize,
    lines: &Lines,
    folds: &mut Vec<Fold>,
    comments: &mut Vec<usize>,
) {
    let mut at = offset;
    for child in &node.children {
        match child.kind {
            Kind::List | Kind::Vector | Kind::Prefixed => {
                if child.kind != Kind::Prefixed {
                    let first = lines.line(at);
                    let last = lines.line(at + child.len.saturating_sub(1));
                    if first < last {
                        folds.push((first, last, None));
                    }
                }
                collect_folds(child, at, lines, folds, comments);
            }
            Kind::Comment => {
                let line = lines.line(at);
                if lines.text[lines.ranges[line].0..at].trim().is_empty() {
                    comments.push(line);
                }
            }
            _ => {}
        }
        at += child.len;
    }
}

pub(crate) fn folding_ranges(tree: &Tree, lines: &Lines) -> Value {
    let mut folds = Vec::new();
    let mut comments = Vec::new();
    collect_folds(&tree.root, 0, lines, &mut folds, &mut comments);
    let mut comments = comments.into_iter().peekable();
    while let Some(first) = comments.next() {
        let mut last = first;
        while comments.next_if_eq(&(last + 1)).is_some() {
            last += 1;
        }
        if first < last {
            folds.push((first, last, Some("comment")));
        }
    }
    for section in sections(tree, lines.text) {
        let first = lines.line(section.line_start);
        let last = lines.line(section.end);
        if first < last {
            folds.push((first, last, Some("region")));
        }
    }
    folds.sort_by_key(|&(start, end, kind)| (start, end, kind.is_none(), kind));
    folds.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
    Value::Array(
        folds
            .into_iter()
            .map(|(start, end, kind)| {
                let mut value = json!({"startLine": start, "endLine": end});
                if let Some(kind) = kind {
                    value["kind"] = json!(kind);
                }
                value
            })
            .collect(),
    )
}

fn enclosing(node: &Node, offset: usize, target: usize, out: &mut Vec<(usize, usize)>) {
    let mut at = offset;
    let mut chosen = None;
    for child in &node.children {
        let end = at + child.len;
        if at <= target && target < end {
            chosen = Some((child, at));
            break;
        }
        if end == target && !child.kind.is_trivia() {
            chosen = Some((child, at));
        }
        at = end;
    }
    let Some((child, start)) = chosen else {
        return;
    };
    if child.kind != Kind::Whitespace {
        out.push((start, start + child.len));
    }
    enclosing(child, start, target, out);
}

pub(crate) fn selection_ranges(
    tree: &Tree,
    lines: &Lines,
    positions: &[Position],
) -> Option<Value> {
    let mut results = Vec::new();
    for position in positions {
        let offset = lines.offset(*position)?;
        let mut ranges = vec![(0, tree.len())];
        enclosing(&tree.root, 0, offset, &mut ranges);
        ranges.dedup();
        if ranges.last().is_some_and(|last| last.0 == last.1) || ranges.len() == 1 {
            ranges.push((offset, offset));
        }
        let mut value: Option<Value> = None;
        for (start, end) in ranges {
            let mut node = json!({"range": lines.range(start, end)});
            if let Some(parent) = value {
                node["parent"] = parent;
            }
            value = Some(node);
        }
        results.push(value.expect("the root range exists"));
    }
    Some(Value::Array(results))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::analyze;

    const TEXT: &str = ";;; demo.el --- Demo -*- lexical-binding: t -*-\r\n;;; Code:\r\n(defun demo-greet (name) \"Greet 😀.\" (message \"%s\" name))\r\n(defvar demo-count 0)\r\n(let ((f 1)) (list f (f) #'f 'f))\r\n(demo-greet \"日本\")\r\n;;; demo.el ends here\r\n";

    fn setup() -> (Tree, Analysis) {
        let tree = Tree::parse_str(TEXT);
        let analysis = analyze(TEXT, &tree);
        (tree, analysis)
    }

    fn pos(line: u32, character: u32) -> Position {
        Position { line, character }
    }

    #[test]
    fn definitions_and_references_use_utf16_positions() {
        let (_, analysis) = setup();
        let lines = Lines::new(TEXT, Encoding::Utf16);
        let found = definition("file:///demo.el", &lines, &analysis, pos(5, 3), false);
        assert_eq!(
            found[0]["range"],
            json!({"start": {"line": 2, "character": 7}, "end": {"line": 2, "character": 17}})
        );
        let refs = references("file:///demo.el", &lines, &analysis, pos(2, 20), false);
        assert_eq!(refs.as_array().unwrap().len(), 1);
        assert_eq!(
            refs[0]["range"]["start"],
            json!({"line": 2, "character": 51})
        );
        let lines8 = Lines::new(TEXT, Encoding::Utf8);
        let refs = references("file:///demo.el", &lines8, &analysis, pos(2, 20), true);
        assert_eq!(
            refs[0]["range"]["start"],
            json!({"line": 2, "character": 19})
        );
        assert_eq!(
            refs[1]["range"]["start"],
            json!({"line": 2, "character": 53})
        );
    }

    #[test]
    fn highlights_separate_lisp2_roles() {
        let (_, analysis) = setup();
        let lines = Lines::new(TEXT, Encoding::Utf16);
        let value = highlight(&lines, &analysis, pos(4, 7));
        let kinds: Vec<_> = value
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["kind"].as_u64().unwrap())
            .collect();
        assert_eq!(kinds, vec![3, 2]);
        let function = highlight(&lines, &analysis, pos(4, 22));
        let kinds: Vec<_> = function
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["kind"].as_u64().unwrap())
            .collect();
        assert_eq!(kinds, vec![2, 2, 1]);
    }

    #[test]
    fn only_real_comments_make_folds_and_only_top_level_headings_make_sections() {
        let text = concat!(
            ";;; outline.el --- Outline\r\n",
            ";;; Parent\r\n",
            "(defun demo ()\r\n",
            "  \"Example 😀\r\n",
            ";;; Not a section\r\n",
            ";;;; Nor a comment\"\r\n",
            ";;; A real comment inside the function\r\n",
            "  ;; Still a comment\r\n",
            "  nil)\r\n",
            ";;;; Child\r\n",
            "; near child\r\n",
            "(defconst demo-value 1)\r\n",
            "\r\n",
            ";;; Sibling\r\n",
            "t\r\n",
        );
        let tree = Tree::parse_str(text);
        let lines = Lines::new(text, Encoding::Utf16);
        let symbols = document_symbols(&tree, &lines, &analyze(text, &tree));
        assert_eq!(symbols.as_array().unwrap().len(), 2);
        assert_eq!(symbols[0]["name"], "Parent");
        assert_eq!(symbols[0]["children"][0]["name"], "demo");
        assert_eq!(symbols[0]["children"][1]["name"], "Child");
        assert_eq!(
            symbols[0]["children"][1]["children"][0]["name"],
            "demo-value"
        );
        assert_eq!(symbols[1]["name"], "Sibling");
        assert_eq!(
            folding_ranges(&tree, &lines),
            json!([
                {"startLine": 0, "endLine": 1, "kind": "comment"},
                {"startLine": 1, "endLine": 11, "kind": "region"},
                {"startLine": 2, "endLine": 8},
                {"startLine": 6, "endLine": 7, "kind": "comment"},
                {"startLine": 9, "endLine": 10, "kind": "comment"},
                {"startLine": 9, "endLine": 11, "kind": "region"},
                {"startLine": 13, "endLine": 14, "kind": "region"},
            ])
        );
    }

    #[test]
    fn symbols_folds_and_selections_are_nested() {
        let (tree, analysis) = setup();
        let lines = Lines::new(TEXT, Encoding::Utf16);
        let symbols = document_symbols(&tree, &lines, &analysis);
        assert_eq!(symbols[0]["name"], "Code:");
        let children: Vec<_> = symbols[0]["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(|child| child["name"].as_str().unwrap())
            .collect();
        assert_eq!(children, vec!["demo-greet", "demo-count"]);
        let folds = folding_ranges(&tree, &lines);
        assert!(
            folds
                .as_array()
                .unwrap()
                .iter()
                .any(|fold| fold["kind"] == "region")
        );
        let selection = selection_ranges(&tree, &lines, &[pos(2, 20)]).unwrap();
        assert_eq!(
            selection[0]["range"],
            json!({"start": {"line": 2, "character": 19}, "end": {"line": 2, "character": 23}})
        );
        assert_eq!(
            selection[0]["parent"]["range"]["start"],
            json!({"line": 2, "character": 18})
        );
        assert_eq!(
            selection[0]["parent"]["parent"]["range"]["start"],
            json!({"line": 2, "character": 0})
        );
    }
}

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
        let chars = self.text[start..column].chars().count();
        (
            line,
            position::offset(self.encoding, &self.text[start..end], chars),
        )
    }

    pub fn line_start(&self, line: usize) -> Option<usize> {
        self.ranges.get(line).map(|(start, _)| *start)
    }

    pub fn position(&self, offset: usize) -> Value {
        let line = self.line(offset);
        let (start, end) = self.ranges[line];
        let column = offset.clamp(start, end);
        let chars = self.text[start..column].chars().count();
        let character = position::offset(self.encoding, &self.text[start..end], chars);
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

pub fn definition(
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

pub fn references(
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

pub fn highlight(lines: &Lines, analysis: &Analysis, position: Position) -> Value {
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

pub fn symbol_kind(definition: &Definition) -> u32 {
    let generated = matches!(definition.origin, crate::analysis::Origin::Generated(_));
    match (definition.kind.as_str(), definition.space) {
        ("cl-defstruct", Space::Type) => 23,
        ("defclass", Space::Type) => 5,
        ("cl-defstruct" | "defclass", Space::Function) if definition.name.starts_with("make-") => 9,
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

pub struct Section {
    pub level: usize,
    pub name: String,
    pub line_start: usize,
    pub line_end: usize,
}

pub fn sections(text: &str) -> Vec<Section> {
    let mut out: Vec<Section> = Vec::new();
    let mut offset = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += line.len();
        let body = line.trim_end_matches(['\n', '\r']);
        let semis = body.bytes().take_while(|byte| *byte == b';').count();
        if semis < 3 || body[semis..].starts_with("###") || index == 0 {
            continue;
        }
        let name = body[semis..].trim();
        if name.is_empty() || name.ends_with("ends here") {
            continue;
        }
        out.push(Section {
            level: semis - 2,
            name: name.to_owned(),
            line_start: start,
            line_end: start + body.len(),
        });
    }
    out
}

pub fn document_symbols(text: &str, lines: &Lines, analysis: &Analysis) -> Value {
    let section_list = sections(text);
    let mut items: Vec<Item> = Vec::new();
    for (index, section) in section_list.iter().enumerate() {
        let end = section_list[index + 1..]
            .iter()
            .find(|next| next.level <= section.level)
            .map_or(text.len(), |next| next.line_start);
        let end = text[..end].trim_end().len().max(section.line_end);
        items.push(Item {
            name: section.name.clone(),
            detail: String::new(),
            kind: 15,
            range: (section.line_start, end),
            selection: (section.line_start, section.line_end),
            level: section.level,
            children: Vec::new(),
        });
    }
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

fn collect_folds(
    node: &Node,
    offset: usize,
    lines: &Lines,
    out: &mut Vec<(usize, usize, Option<&'static str>)>,
) {
    let mut at = offset;
    for child in &node.children {
        if matches!(child.kind, Kind::List | Kind::Vector | Kind::Prefixed) {
            if child.kind != Kind::Prefixed {
                let first = lines.line(at);
                let last = lines.line(at + child.len.saturating_sub(1));
                if first < last {
                    out.push((first, last, None));
                }
            }
            collect_folds(child, at, lines, out);
        }
        at += child.len;
    }
}

pub fn folding_ranges(text: &str, tree: &Tree, lines: &Lines) -> Value {
    let mut folds = Vec::new();
    collect_folds(&tree.root, 0, lines, &mut folds);
    let mut block: Option<(usize, usize)> = None;
    let mut offset = 0;
    let mut comment_blocks = Vec::new();
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let comment = line.trim_start().starts_with(';');
        offset += line.len();
        block = match (block, comment) {
            (Some((start, _)), true) => Some((start, index)),
            (None, true) => Some((index, index)),
            (Some(range), false) => {
                comment_blocks.push(range);
                None
            }
            (None, false) => None,
        };
    }
    let _ = offset;
    comment_blocks.extend(block);
    for (start, end) in comment_blocks {
        if start < end {
            folds.push((start, end, Some("comment")));
        }
    }
    let section_list = sections(text);
    for (index, section) in section_list.iter().enumerate() {
        let end = section_list[index + 1..]
            .iter()
            .find(|next| next.level <= section.level)
            .map_or(text.len(), |next| next.line_start);
        let first = lines.line(section.line_start);
        let last = lines.line(text[..end].trim_end().len());
        if first < last {
            folds.push((first, last, Some("region")));
        }
    }
    folds.sort();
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

pub fn selection_ranges(tree: &Tree, lines: &Lines, positions: &[Position]) -> Option<Value> {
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
    fn symbols_folds_and_selections_are_nested() {
        let (tree, analysis) = setup();
        let lines = Lines::new(TEXT, Encoding::Utf16);
        let symbols = document_symbols(TEXT, &lines, &analysis);
        assert_eq!(symbols[0]["name"], "Code:");
        let children: Vec<_> = symbols[0]["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(|child| child["name"].as_str().unwrap())
            .collect();
        assert_eq!(children, vec!["demo-greet", "demo-count"]);
        let folds = folding_ranges(TEXT, &tree, &lines);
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

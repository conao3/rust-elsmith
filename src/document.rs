use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::Value;

use crate::analysis::{self, Analysis};
use crate::position::{ContentChange, Edit, Encoding, apply_content_change};
use crate::syntax::Tree;

#[derive(Default)]
pub(crate) struct Documents(HashMap<String, Document>);

pub(crate) struct Document {
    pub version: i32,
    pub text: String,
    pub tree: Tree,
    analysis: OnceLock<Analysis>,
}

impl Document {
    pub fn new(version: i32, text: String) -> Self {
        Self {
            version,
            tree: Tree::parse_str(&text),
            text,
            analysis: OnceLock::new(),
        }
    }

    pub fn analysis(&self) -> &Analysis {
        self.analysis
            .get_or_init(|| analysis::analyze(&self.text, &self.tree))
    }

    fn apply(&mut self, text: String, edit: Edit) {
        self.tree
            .edit(text.as_bytes(), edit.start, edit.old_end, edit.new_end);
        self.text = text;
        self.analysis.take();
    }
}

#[derive(Deserialize)]
struct Params<D> {
    #[serde(rename = "textDocument")]
    document: D,
}

#[derive(Deserialize)]
struct Open {
    uri: String,
    #[serde(rename = "languageId")]
    language_id: Option<String>,
    version: i32,
    text: String,
}

#[derive(Deserialize)]
struct VersionedDocument {
    uri: String,
    version: i32,
}

#[derive(Deserialize)]
struct Change {
    #[serde(rename = "textDocument")]
    document: VersionedDocument,
    #[serde(rename = "contentChanges")]
    changes: Vec<ContentChange>,
}

#[derive(Deserialize)]
struct Identifier {
    uri: String,
}

impl Documents {
    pub(crate) fn insert(&mut self, uri: String, version: i32, text: String) {
        self.0.insert(uri, Document::new(version, text));
    }

    pub(crate) fn open(&mut self, params: Value) -> Option<()> {
        let params: Params<Open> = serde_json::from_value(params).ok()?;
        let Open {
            uri,
            language_id,
            version,
            text,
        } = params.document;
        let parsed = url::Url::parse(&uri).ok()?;
        let extension = std::path::Path::new(parsed.path())
            .extension()
            .and_then(|extension| extension.to_str());
        if matches!(extension, Some("lisp" | "asd" | "cl"))
            || language_id.as_deref().is_some_and(|id| match id {
                "emacs-lisp" | "elisp" => false,
                "lisp" => extension != Some("el"),
                _ => true,
            })
        {
            return None;
        }
        let std::collections::hash_map::Entry::Vacant(document) = self.0.entry(uri) else {
            return None;
        };
        document.insert(Document::new(version, text));
        Some(())
    }

    pub(crate) fn change(&mut self, params: Value, encoding: Encoding) -> Option<()> {
        let Change {
            document,
            mut changes,
        } = serde_json::from_value(params).ok()?;
        let current = self.0.get_mut(&document.uri)?;
        if document.version <= current.version {
            return None;
        }
        if changes.len() == 1 {
            let (text, edit) = apply_content_change(&current.text, encoding, changes.pop()?)?;
            current.apply(text, edit);
            current.version = document.version;
            return Some(());
        }
        let mut next = Document {
            version: document.version,
            text: current.text.clone(),
            tree: current.tree.clone(),
            analysis: OnceLock::new(),
        };
        for change in changes {
            let (text, edit) = apply_content_change(&next.text, encoding, change)?;
            next.apply(text, edit);
        }
        *current = next;
        Some(())
    }

    pub(crate) fn entry(&self, uri: &str) -> Option<(&String, &Document)> {
        self.0.get_key_value(uri)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Document)> {
        self.0.iter()
    }

    pub(crate) fn get(&self, uri: &str) -> Option<&Document> {
        self.0.get(uri)
    }

    pub(crate) fn save(&self, params: Value) -> Option<()> {
        let params: Params<Identifier> = serde_json::from_value(params).ok()?;
        self.0.get(&params.document.uri)?;
        Some(())
    }

    pub(crate) fn close(&mut self, params: Value) -> Option<()> {
        let params: Params<Identifier> = serde_json::from_value(params).ok()?;
        self.0.remove(&params.document.uri)?;
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn rejects_a_partial_or_stale_change_and_accepts_reopening() {
        let mut docs = Documents::default();
        let id = "file:///sample.el";
        let open = json!({"textDocument": {"uri": id, "text": "a😀\r\n", "version": 8}});
        let identifier = json!({"textDocument": {"uri": id}});
        docs.open(open.clone()).unwrap();
        let bad = json!({"textDocument": {"uri": id, "version": 9}, "contentChanges": [
            {"text": "b😀\r\n"},
            {"text": "X", "range": {"start": {"line": 0, "character": 2}, "end": {"line": 0, "character": 3}}}
        ]});
        assert!(docs.change(bad, Encoding::Utf16).is_none());
        assert_eq!(docs.0[id].text, "a😀\r\n");
        assert_eq!(docs.0[id].version, 8);
        let bad = json!({"textDocument": {"uri": id, "version": 9}, "contentChanges": [
            {"text": "X", "range": {"start": {"line": 0, "character": 2}, "end": {"line": 0, "character": 3}}}
        ]});
        assert!(docs.change(bad, Encoding::Utf16).is_none());
        assert_eq!(docs.0[id].text, "a😀\r\n");
        assert_eq!(docs.0[id].version, 8);
        let stale =
            json!({"textDocument": {"uri": id, "version": 7}, "contentChanges": [{"text": "old"}]});
        assert!(docs.change(stale, Encoding::Utf16).is_none());
        docs.save(identifier.clone()).unwrap();
        docs.close(identifier).unwrap();
        docs.open(open).unwrap();
        let change =
            json!({"textDocument": {"uri": id, "version": 9}, "contentChanges": [{"text": "new"}]});
        docs.change(change, Encoding::Utf16).unwrap();
        assert_eq!(docs.0[id].text, "new");
        assert_eq!(docs.0[id].tree, Tree::parse_str("new"));
    }

    #[test]
    fn sequential_changes_reparse_incrementally_and_reset_the_analysis() {
        let mut docs = Documents::default();
        let id = "file:///edit.el";
        let text =
            ";; -*- lexical-binding: t -*-\n(defun a () 1)\n(defun b () 2)\n(defun c () 3)\n";
        docs.open(json!({"textDocument": {"uri": id, "text": text, "version": 1}}))
            .unwrap();
        let range = |line: u32, start: u32, end: u32| json!({"start": {"line": line, "character": start}, "end": {"line": line, "character": end}});
        let change = json!({"textDocument": {"uri": id, "version": 2}, "contentChanges": [
            {"range": range(2, 12, 13), "text": "20"},
            {"range": range(3, 7, 8), "text": "\"open"},
            {"range": range(3, 7, 8), "text": "c"},
            {"range": range(0, 24, 25), "text": "nil"}
        ]});
        docs.change(change, Encoding::Utf16).unwrap();
        let document = docs.get(id).unwrap();
        assert_eq!(document.tree, Tree::parse_str(&document.text));
        assert!(document.text.contains("(defun b () 20)"));
        assert!(!document.analysis().lexical);
        let macro_change = json!({"textDocument": {"uri": id, "version": 3}, "contentChanges": [
            {"range": range(1, 1, 6), "text": "defmacro"}
        ]});
        docs.change(macro_change, Encoding::Utf16).unwrap();
        let document = docs.get(id).unwrap();
        assert_eq!(document.tree, Tree::parse_str(&document.text));
        assert_eq!(document.analysis().definitions[0].kind, "defmacro");
    }
}

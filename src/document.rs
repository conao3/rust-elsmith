use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use crate::position::{ContentChange, Encoding, apply_content_changes};

#[derive(Default)]
pub(crate) struct Documents(HashMap<String, Document>);

#[derive(Deserialize)]
struct Params<D> {
    #[serde(rename = "textDocument")]
    document: D,
}

#[derive(Deserialize)]
struct Document {
    version: i32,
    text: String,
}

#[derive(Deserialize)]
struct Open {
    uri: String,
    #[serde(flatten)]
    content: Document,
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
    pub(crate) fn open(&mut self, params: Value) -> Option<()> {
        let params: Params<Open> = serde_json::from_value(params).ok()?;
        let Open { uri, content } = params.document;
        let std::collections::hash_map::Entry::Vacant(document) = self.0.entry(uri) else {
            return None;
        };
        document.insert(content);
        Some(())
    }

    pub(crate) fn change(&mut self, params: Value, encoding: Encoding) -> Option<()> {
        let Change { document, changes } = serde_json::from_value(params).ok()?;
        let current = self.0.get_mut(&document.uri)?;
        if document.version <= current.version {
            return None;
        }
        let text = apply_content_changes(current.text.clone(), encoding, changes)?;
        *current = Document {
            text,
            version: document.version,
        };
        Some(())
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
    }
}

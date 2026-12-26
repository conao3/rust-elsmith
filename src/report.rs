use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    version: u32,
    warnings: BTreeMap<String, usize>,
}

impl Baseline {
    pub fn load(path: Option<&Path>) -> io::Result<Self> {
        let Some(path) = path else {
            return Ok(Self {
                version: 1,
                warnings: BTreeMap::new(),
            });
        };
        let data: Self = serde_json::from_reader(File::open(path)?)
            .map_err(|err| super::invalid(format!("{}: {err}", path.display())))?;
        if data.version != 1
            || data.warnings.iter().any(|(key, count)| {
                key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) || *count == 0
            })
        {
            return Err(super::invalid(format!(
                "invalid or unsupported baseline: {}",
                path.display()
            )));
        }
        Ok(data)
    }

    pub fn apply(&mut self, file: &str, source: &str, diagnostics: &mut Vec<Value>, record: bool) {
        let lines: Vec<_> = source.lines().collect();
        diagnostics.retain(|item| {
            if item["Severity"] != "warning" {
                return true;
            }
            let line = item["Line"].as_u64().unwrap() as usize;
            let context = lines.get(line).copied().unwrap_or("").trim();
            let identity = json!([file, item["Code"], item["Message"], context]);
            let mut key = String::with_capacity(64);
            for byte in Sha256::digest(identity.to_string()) {
                use std::fmt::Write;
                write!(key, "{byte:02x}").unwrap();
            }
            if record {
                *self.warnings.entry(key).or_default() += 1;
                return true;
            }
            if let Some(count) = self.warnings.get_mut(&key)
                && *count > 0
            {
                *count -= 1;
                return false;
            }
            true
        });
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
        serde_json::to_writer_pretty(&mut temp, self)?;
        writeln!(temp)?;
        temp.persist(path)?;
        Ok(())
    }
}

fn artifact_uri(file: &str) -> String {
    if let Ok(url) = url::Url::from_file_path(file) {
        return url.into();
    }
    // Encode each UTF-8 byte outside the unreserved set, preserving separators.
    let mut uri = String::new();
    for b in file.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            uri.push(char::from(b));
        } else {
            use std::fmt::Write;
            write!(uri, "%{b:02X}").unwrap();
        }
    }
    uri
}

pub fn sarif(reports: &[Value]) -> Value {
    let mut indices = BTreeMap::new();
    let mut rules = Vec::new();
    let mut results = Vec::new();
    for report in reports {
        let uri = artifact_uri(report["File"].as_str().unwrap());
        for item in report["Diagnostics"].as_array().unwrap() {
            let id = item["Code"].as_str().unwrap();
            let index = *indices.entry(id).or_insert_with(|| {
                rules.push(json!({"id":id, "shortDescription":{"text":id.replace('-', " ")}}));
                rules.len() - 1
            });
            let pos = |key: &str| item[key].as_u64().unwrap() + 1;
            results.push(json!({
                "ruleId":id, "ruleIndex":index, "level":item["Severity"],
                "message":{"text":item["Message"]},
                "locations":[{"physicalLocation":{
                    "artifactLocation":{"uri":uri},
                    "region":{"startLine":pos("Line"),"startColumn":pos("Character"),
                        "endLine":pos("EndLine"),"endColumn":pos("EndCharacter")}
                }}]
            }));
        }
    }
    json!({
        "$schema":"https://json.schemastore.org/sarif-2.1.0.json",
        "version":"2.1.0",
        "runs":[{
            "tool":{"driver":{"name":"elsmith","version":env!("CARGO_PKG_VERSION"),
                "informationUri":env!("CARGO_PKG_REPOSITORY"),"rules":rules}},
            "columnKind":"utf16CodeUnits","results":results
        }]
    })
}

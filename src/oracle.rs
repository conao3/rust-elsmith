use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::convention::{self, Finding};
use crate::navigation::Lines;
use crate::position::Encoding;
use crate::project::DiagnosticFilter;

mod process;

pub use process::supervise;

pub(crate) struct Input {
    pub emacs: PathBuf,
    pub file: PathBuf,
    pub load_paths: Vec<PathBuf>,
    pub text: String,
    pub form: Option<String>,
}

pub(crate) struct Job {
    dir: tempfile::TempDir,
    child: Child,
    control: Option<ChildStdin>,
    started: Instant,
}

impl Job {
    pub fn start(input: &Input) -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let source_dir = dir.path().join("source");
        fs::create_dir(&source_dir)?;
        let file = source_dir.join(
            input
                .file
                .file_name()
                .ok_or_else(|| io::Error::other("No source filename"))?,
        );
        fs::write(&file, input.text.replace("\r\n", "\n"))?;
        fs::write(dir.path().join("pass.el"), include_str!("oracle/pass.el"))?;
        let mut request = json!({"file": file, "loadPaths": input.load_paths});
        if let Some(form) = &input.form {
            request["form"] = json!(form);
        }
        fs::write(
            dir.path().join("request.json"),
            serde_json::to_vec(&request)?,
        )?;
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--elsmith-oracle")
            .arg(&input.emacs)
            .arg(std::process::id().to_string())
            .current_dir(dir.path())
            .env_clear()
            .env("HOME", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let control = child.stdin.take();
        Ok(Self {
            dir,
            child,
            control,
            started: Instant::now(),
        })
    }

    pub fn poll(&mut self) -> io::Result<Option<Value>> {
        let Some(status) = self.child.try_wait()? else {
            if self.started.elapsed() >= Duration::from_secs(10) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Emacs oracle timed out",
                ));
            }
            return Ok(None);
        };
        if !status.success() {
            let tail = stderr_tail(&self.dir.path().join("stderr.log"));
            let message = if tail.is_empty() {
                format!("Emacs oracle exited with {status}")
            } else {
                format!("Emacs oracle exited with {status}: {tail}")
            };
            return Err(io::Error::other(message));
        }
        let result = fs::read(self.dir.path().join("result.json"))?;
        let result: Value = serde_json::from_slice(&result)?;
        if let Some(error) = result.get("error").and_then(Value::as_str) {
            return Err(io::Error::other(error));
        }
        Ok(Some(result))
    }
}

fn stderr_tail(path: &Path) -> String {
    const MAX_TAIL_BYTES: u64 = 8192;
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map_or(0, |meta| meta.len());
    let truncated_head =
        len > MAX_TAIL_BYTES && file.seek(SeekFrom::End(-(MAX_TAIL_BYTES as i64))).is_ok();
    let mut bytes = Vec::new();
    if file.take(MAX_TAIL_BYTES).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let slice = if truncated_head {
        match bytes.iter().position(|&byte| byte == b'\n') {
            Some(pos) if pos + 1 < bytes.len() => &bytes[pos + 1..],
            _ => &bytes,
        }
    } else {
        &bytes
    };
    let text = String::from_utf8_lossy(slice);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .rev()
        .take(3)
        .collect();
    lines.into_iter().rev().collect::<Vec<_>>().join(" | ")
}

impl Drop for Job {
    fn drop(&mut self) {
        self.control.take();
        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(None) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct OracleFinding {
    source: String,
    start: usize,
    end: Option<usize>,
    severity: u8,
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    byte_compile: Vec<OracleFinding>,
    checkdoc: Vec<OracleFinding>,
    package_lint: PackageLint,
}

#[derive(Deserialize)]
struct PackageLint {
    status: String,
    findings: Vec<OracleFinding>,
    message: Option<String>,
}

impl Report {
    pub fn package_status(&self) -> (&str, usize, Option<&str>) {
        (
            &self.package_lint.status,
            self.package_lint.findings.len(),
            self.package_lint.message.as_deref(),
        )
    }

    /// The static `conventions` replace package-lint's findings of the same
    /// rules.
    pub fn diagnostics(
        self,
        text: &str,
        encoding: Encoding,
        filter: &DiagnosticFilter,
        conventions: &[Finding],
    ) -> Vec<Value> {
        let lines = Lines::new(text, encoding);
        // The static `emacs-version-requirement` check replaces package-lint's
        // version findings for files with their own `emacs` requirement.
        let static_versions = !filter.is_disabled("emacs-version-requirement")
            && crate::emacs_version::package_requires(text).is_some();
        let offsets: Vec<_> = text
            .char_indices()
            .filter_map(|(offset, c)| {
                (!(c == '\r' && text[offset..].starts_with("\r\n"))).then_some(offset)
            })
            .chain(std::iter::once(text.len()))
            .collect();
        self.byte_compile
            .into_iter()
            .chain(self.checkdoc)
            .chain(self.package_lint.findings.into_iter().filter(|finding| {
                !(static_versions
                    && crate::emacs_version::package_lint_version_message(&finding.message))
                    && !offsets.get(finding.start).is_some_and(|&offset| {
                        convention::replaces(conventions, text, &finding.message, offset)
                    })
            }))
            .filter(|finding| !filter.is_disabled(&finding.source))
            .filter_map(|finding| {
                let start = *offsets.get(finding.start)?;
                let end = *offsets.get(
                    finding
                        .end
                        .unwrap_or((finding.start + 1).min(offsets.len() - 1)),
                )?;
                Some(json!({
                    "source": finding.source,
                    "severity": finding.severity,
                    "range": lines.range(start, end.max(start)),
                    "message": finding.message,
                }))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_tail_reads_final_lines_past_8kib() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("stderr.log");
        let mut content = "early noise line\n".repeat(700);
        content.push_str("tail-1\ntail-2\ntail-3\n");
        assert!(content.len() > 8192);
        fs::write(&log, content).unwrap();
        assert_eq!(stderr_tail(&log), "tail-1 | tail-2 | tail-3");
    }
}

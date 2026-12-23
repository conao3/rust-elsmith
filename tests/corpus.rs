use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use elsmith::analysis;
use elsmith::syntax::{Coding, Tree};
use serde_json::json;

const SNIPPETS: &[&str] = &[
    "(", ")", "\"", ";", "?", "\\", "#'", "'", " ", "\n", "foo", "#@5 ", "[", "]", ".", "#s(",
    "日本", "?\\", "`", ",@", "#1=", "#1#", "😀", "\r\n",
];

struct Random(u64);

impl Random {
    fn next(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % bound.max(1)
    }
}

fn files(directory: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            files(&path, out);
        } else {
            let name = path.to_string_lossy();
            if name.ends_with(".el") || name.ends_with(".el.gz") {
                out.push(path);
            }
        }
    }
}

fn contents(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    if path.extension().is_some_and(|extension| extension == "gz") {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(bytes.as_slice())
            .read_to_end(&mut out)
            .unwrap();
        out
    } else {
        bytes
    }
}

fn emacs_form_counts(paths: &[PathBuf]) -> Vec<String> {
    let mut list = tempfile::NamedTempFile::new().unwrap();
    for path in paths {
        writeln!(list, "{}", path.display()).unwrap();
    }
    let script = r#"
(let ((coding-system-for-write 'utf-8))
  (with-temp-buffer
    (insert-file-contents (car command-line-args-left))
    (dolist (file (split-string (buffer-string) "\n" t))
      (princ
       (with-temp-buffer
         (insert-file-contents file)
         (goto-char (point-min))
         (let ((count 0))
           (condition-case err
               (progn (while t (read (current-buffer)) (setq count (1+ count))) count)
             (end-of-file (number-to-string count))
             (error (format "error %S" err))))))
      (terpri))))
"#;
    let output = Command::new("emacs")
        .args(["-Q", "--batch", "--eval", script])
        .arg(list.path())
        .output()
        .expect("emacs runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn edit_rounds(text: &str, random: &mut Random, rounds: usize) -> (usize, usize) {
    let mut text = text.to_owned();
    let mut tree = Tree::parse_str(&text);
    let mut resumed = 0;
    for _ in 0..rounds {
        let mut start = random.next(text.len() + 1);
        while !text.is_char_boundary(start) {
            start -= 1;
        }
        let mut end = (start + random.next(24)).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        let insert = SNIPPETS[random.next(SNIPPETS.len())];
        text.replace_range(start..end, insert);
        let reparse = tree.edit(text.as_bytes(), start, end, start + insert.len());
        resumed += usize::from(reparse.resumed.is_some());
        assert_eq!(tree, Tree::parse_str(&text), "incremental parse diverged");
        assert_eq!(tree.reconstruct(text.as_bytes()), text.as_bytes());
    }
    (rounds, resumed)
}

fn recovery(text: &str, random: &mut Random) {
    let original = Tree::parse_str(text);
    let mut at = random.next(text.len() + 1);
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let mut broken = text.to_owned();
    broken.insert(at, '"');
    let mut tree = original.clone();
    tree.edit(broken.as_bytes(), at, at, at + 1);
    assert_eq!(tree, Tree::parse_str(&broken));
    tree.edit(text.as_bytes(), at, at + 1, at);
    assert_eq!(
        tree, original,
        "the tree did not recover after removing the quote"
    );
}

#[test]
fn fixtures_reparse_incrementally_like_a_full_parse() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut paths = Vec::new();
    files(&fixtures, &mut paths);
    assert!(paths.len() >= 30);
    let mut random = Random(0xf17e);
    for path in paths {
        let text = fs::read_to_string(&path).unwrap();
        edit_rounds(&text, &mut random, 40);
        recovery(&text, &mut random);
        recovery(&text, &mut random);
    }
}

#[test]
fn emacs_lisp_corpus() {
    let Ok(lisp) = std::env::var("ELSMITH_EMACS_LISP") else {
        assert!(
            std::env::var_os("ELSMITH_REQUIRE_CORPUS").is_none(),
            "ELSMITH_EMACS_LISP must be set when ELSMITH_REQUIRE_CORPUS=1"
        );
        eprintln!("ELSMITH_EMACS_LISP is unset; `make check` sets it from the devShell Emacs");
        return;
    };
    let mut paths = Vec::new();
    files(Path::new(&lisp), &mut paths);
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut fixture_paths = Vec::new();
    files(&fixtures, &mut fixture_paths);
    let corpus_files = paths.len();
    paths.extend(fixture_paths);
    let expected = emacs_form_counts(&paths);
    assert_eq!(expected.len(), paths.len());
    let mut random = Random(0x5eed);
    let mut stats = BTreeMap::new();
    let (mut bytes, mut forms, mut errors, mut raw, mut edits, mut resumed) = (0, 0, 0, 0, 0, 0);
    let (mut definitions, mut occurrences, mut binders) = (0, 0, 0);
    let mut lossless = 0;
    let mut mismatches = Vec::new();
    for (index, (path, emacs)) in paths.iter().zip(&expected).enumerate() {
        let source = contents(path);
        let tree = Tree::parse(&source);
        bytes += source.len();
        forms += tree.forms();
        errors += tree.errors();
        if tree.reconstruct(&source) == source {
            lossless += 1;
        }
        if tree.errors() > 0 || emacs != &tree.forms().to_string() {
            mismatches.push(format!(
                "{}: elsmith {} forms, {} errors; emacs {emacs}",
                path.display(),
                tree.forms(),
                tree.errors()
            ));
        }
        match std::str::from_utf8(&source) {
            Ok(text) if tree.coding == Coding::Utf8 => {
                let result = analysis::analyze(text, &tree);
                definitions += result.definitions.len();
                occurrences += result.occurrences.len();
                binders += result.binders.len();
                if index % 4 == 0 {
                    let (count, resumes) = edit_rounds(text, &mut random, 6);
                    edits += count;
                    resumed += resumes;
                    recovery(text, &mut random);
                }
            }
            _ => raw += 1,
        }
    }
    stats.insert("Files", json!(paths.len()));
    stats.insert("EmacsLispFiles", json!(corpus_files));
    stats.insert("Bytes", json!(bytes));
    stats.insert("Forms", json!(forms));
    stats.insert("ErrorNodes", json!(errors));
    stats.insert("Lossless", json!(lossless));
    stats.insert("RawTextFiles", json!(raw));
    stats.insert("FormCountMismatches", json!(mismatches.len()));
    stats.insert("IncrementalEdits", json!(edits));
    stats.insert("IncrementalResumed", json!(resumed));
    stats.insert("Definitions", json!(definitions));
    stats.insert("Occurrences", json!(occurrences));
    stats.insert("LocalBinders", json!(binders));
    let report = serde_json::to_string_pretty(&stats).unwrap();
    println!("{report}");
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-out");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("corpus.json"), format!("{report}\n")).unwrap();
    assert!(corpus_files >= 1600, "{corpus_files} corpus files");
    assert_eq!(lossless, paths.len());
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

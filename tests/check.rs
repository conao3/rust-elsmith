use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

const HEADER: &str = ";; -*- lexical-binding: t; -*-\n";
const WARNING: &str = "(let ((unused 1)) nil)\n";

fn run(root: &Path, args: &[&str], status: i32) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_elsmith"))
        .current_dir(root)
        .env("ELSMITH_CONFIG_DIR", root.join(".config"))
        .env("PATH", "")
        .arg("check")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(status), "{result:?}");
    if status > 1 {
        assert!(result.stdout.is_empty() && !result.stderr.is_empty());
        Value::Null
    } else {
        serde_json::from_slice(&result.stdout).unwrap()
    }
}

#[test]
fn project_uses_workspace_exclusions_and_sorted_relative_names() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["lisp", "build", ".keg", "test"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    fs::write(root.join(".gitignore"), "lisp/*.el\n!lisp/pkg.el\n").unwrap();
    fs::write(root.join("elsmith.toml"), "ignored_paths = ['build']\n").unwrap();
    for name in [
        "lisp/ignored.el",
        ".dir-locals.el",
        ".#lock.el",
        "build/out.el",
        ".keg/dep.el",
        "compiled.elc",
        "data.txt",
    ] {
        fs::write(root.join(name), "(").unwrap();
    }
    fs::write(root.join("test/pkg-test.el"), "nil").unwrap();
    fs::write(root.join("lisp/pkg.el"), format!("{HEADER}{WARNING}")).unwrap();
    std::os::unix::fs::symlink("lisp/pkg.el", root.join("link.el")).unwrap();
    let report = run(root, &["."], 1);
    let files = report["Files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["File"], "lisp/pkg.el");
    assert_eq!(files[1]["File"], "test/pkg-test.el");
    assert_eq!(report, run(root, &[".", "--fail-on", "error"], 0));
    assert_eq!(
        run(root, &[".", "--disable", "unused-local"], 0)["Files"][0]["Diagnostics"],
        json!([])
    );
}

#[test]
fn sarif_links_unique_rules_and_encodes_utf16_regions_and_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let args = ["--format", "sarif", "."];
    let empty = run(root, &args, 0);
    assert_eq!(empty["runs"][0]["results"], json!([]));
    assert_eq!(empty["runs"][0]["tool"]["driver"]["rules"], json!([]));
    fs::write(
        root.join("a #%é.el"),
        format!("{HEADER}\"😀\" {WARNING}{WARNING}"),
    )
    .unwrap();
    fs::write(root.join("b.el"), "(").unwrap();
    let report = run(root, &args, 1);
    assert_eq!(report["version"], "2.1.0");
    assert_eq!(report["runs"].as_array().unwrap().len(), 1);
    let sarif = &report["runs"][0];
    assert_eq!(sarif["columnKind"], "utf16CodeUnits");
    let driver = &sarif["tool"]["driver"];
    assert_eq!(driver["name"], "elsmith");
    let rules = driver["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 2);
    let results = sarif["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    for finding in results {
        let index = finding["ruleIndex"].as_u64().unwrap() as usize;
        assert_eq!(rules[index]["id"], finding["ruleId"]);
        assert!(!finding["message"]["text"].as_str().unwrap().is_empty());
    }
    assert_eq!(results[0]["level"], "warning");
    assert_eq!(results[2]["level"], "error");
    let location = &results[0]["locations"][0]["physicalLocation"];
    assert_eq!(location["artifactLocation"]["uri"], "a%20%23%25%C3%A9.el");
    assert_eq!(
        location["region"],
        json!({"startLine":2,"endLine":2,"startColumn":13,"endColumn":19})
    );
}

#[test]
fn baseline_survives_line_shifts_and_counts_duplicate_warnings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let file = root.join("pkg.el");
    fs::write(&file, format!("{HEADER}{WARNING}")).unwrap();
    let write = [".", "--write-baseline", "warnings.json"];
    run(root, &write, 0);
    let saved = fs::read(root.join("warnings.json")).unwrap();
    fs::write(&file, format!("{HEADER}\n{WARNING}")).unwrap();
    run(root, &write, 0);
    assert_eq!(saved, fs::read(root.join("warnings.json")).unwrap());
    let args = [".", "--baseline", "warnings.json", "--format", "sarif"];
    assert_eq!(run(root, &args, 0)["runs"][0]["results"], json!([]));
    fs::write(&file, format!("{HEADER}{WARNING}{WARNING}")).unwrap();
    let report = run(root, &args, 1);
    let results = report["runs"][0]["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["ruleId"], "unused-local");
    fs::rename(&file, root.join("other.el")).unwrap();
    assert_eq!(
        run(root, &args, 1)["runs"][0]["results"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn baseline_never_hides_errors_and_rejects_invalid_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("bad.el"), "(").unwrap();
    let single = [
        "check-file",
        "--file",
        "bad.el",
        "--write-baseline",
        "base.json",
    ];
    run(root, &single, 1);
    let args = [".", "--baseline", "base.json"];
    assert_eq!(
        run(root, &args, 1)["Files"][0]["Diagnostics"][0]["Code"],
        "syntax"
    );
    for data in ["{", r#"{"version":2,"warnings":{}}"#] {
        fs::write(root.join("base.json"), data).unwrap();
        run(root, &args, 254);
    }
    run(root, &[".", "--baseline", "missing"], 254);
    run(
        root,
        &[".", "--baseline", "base.json", "--write-baseline", "out"],
        252,
    );
    fs::write(root.join("bad.el"), [0xff]).unwrap();
    run(root, &[".", "--write-baseline", "out"], 254);
    assert!(!root.join("out").exists());
}

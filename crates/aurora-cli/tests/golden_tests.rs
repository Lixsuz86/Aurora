//! Golden-file harness: every file in `tests/golden` must pass the checker,
//! be canonically formatted, and execute successfully.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn get_aurora_bin() -> &'static str {
    env!("CARGO_BIN_EXE_aurora")
}

fn get_repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn golden_files() -> Vec<PathBuf> {
    let dir = get_repo_root().join("tests/golden");
    let mut files = fs::read_dir(&dir)
        .expect("tests/golden must exist")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("au"))
        .collect::<Vec<_>>();
    files.sort();
    assert!(
        !files.is_empty(),
        "no golden files found in {}",
        dir.display()
    );
    files
}

#[test]
fn test_golden_files_check() {
    let bin = get_aurora_bin();
    for file in golden_files() {
        let output = Command::new(bin)
            .arg("check")
            .arg(&file)
            .output()
            .expect("failed to run aurora check");
        assert!(
            output.status.success(),
            "golden file failed to check: {}\n{}{}",
            file.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn test_golden_files_are_formatted() {
    let bin = get_aurora_bin();
    for file in golden_files() {
        let output = Command::new(bin)
            .arg("fmt")
            .arg("--check")
            .arg(&file)
            .output()
            .expect("failed to run aurora fmt --check");
        assert!(
            output.status.success(),
            "golden file is not canonically formatted: {}\n{}{}",
            file.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn test_golden_files_run() {
    let bin = get_aurora_bin();
    for file in golden_files() {
        let output = Command::new(bin)
            .arg("run")
            .arg(&file)
            .output()
            .expect("failed to run golden file");
        assert!(
            output.status.success(),
            "golden file failed to execute: {}\n{}{}",
            file.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

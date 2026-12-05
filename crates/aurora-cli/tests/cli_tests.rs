//! CLI end-to-end integration test suite.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

#[test]
fn test_cli_check_command() {
    let bin = get_aurora_bin();
    let sample = get_repo_root().join("examples/algorithms.au");

    // Check valid file
    let status = Command::new(bin)
        .arg("check")
        .arg(&sample)
        .status()
        .expect("Failed to execute aurora check");
    assert!(status.success());
}

#[test]
fn test_cli_build_and_run_aub_bundle() {
    let bin = get_aurora_bin();
    let fib_sample = get_repo_root().join("examples/fibonacci.au");
    let aub_path = get_repo_root().join("examples/test_bundle.aub");

    // Build .aub bundle
    let build_status = Command::new(bin)
        .arg("build")
        .arg(&fib_sample)
        .arg("-o")
        .arg(&aub_path)
        .status()
        .expect("Failed to execute aurora build");
    assert!(build_status.success());
    assert!(fs::metadata(&aub_path).is_ok());

    // Run the compiled .aub bundle
    let run_output = Command::new(bin)
        .arg("run")
        .arg(&aub_path)
        .output()
        .expect("Failed to execute aurora run on .aub");
    assert!(run_output.status.success());

    let stdout = String::from_utf8_lossy(&run_output.stdout);
    assert!(stdout.contains("Verification: PASSED!"));

    // Clean up
    let _ = fs::remove_file(&aub_path);
}

#[test]
fn test_cli_fmt_check() {
    let bin = get_aurora_bin();
    let sample = get_repo_root().join("examples/algorithms.au");

    let status = Command::new(bin)
        .arg("fmt")
        .arg("--check")
        .arg(&sample)
        .status()
        .expect("Failed to execute aurora fmt");
    assert!(status.success());
}

#[test]
fn test_cli_version_flag() {
    let bin = get_aurora_bin();

    let output = Command::new(bin)
        .arg("--version")
        .output()
        .expect("Failed to execute aurora --version");
    assert!(output.status.success());

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("aurora"));
}

#[test]
fn test_cli_repl_persists_symbols_and_prints_expression_results() {
    let bin = get_aurora_bin();

    let mut child = Command::new(bin)
        .arg("repl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("Failed to spawn aurora repl");

    {
        let stdin = child.stdin.as_mut().expect("REPL stdin is available");
        stdin
            .write_all(b"let x = 5\nx + 1\n:exit\n")
            .expect("Failed to write to REPL stdin");
    }

    let output = child
        .wait_with_output()
        .expect("Failed to read REPL output");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        stderr.is_empty(),
        "REPL reported unexpected errors:\n{stderr}"
    );
    assert!(
        stdout.contains("=> 6"),
        "REPL did not preserve symbols / print expression value:\n{stdout}"
    );
}

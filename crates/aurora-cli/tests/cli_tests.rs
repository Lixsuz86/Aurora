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
fn test_cli_mir_command() {
    let bin = get_aurora_bin();
    let sample = get_repo_root().join("tests/golden/01_basics.au");

    let output = Command::new(bin)
        .arg("mir")
        .arg(&sample)
        .output()
        .expect("Failed to execute aurora mir");
    assert!(output.status.success());

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("def main("), "{stdout}");
    assert!(stdout.contains("bb0:"), "{stdout}");
    assert!(stdout.contains("call abs("), "{stdout}");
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
fn test_cli_check_json_reports_success() {
    let bin = get_aurora_bin();
    let sample = get_repo_root().join("tests/golden/01_basics.au");

    let output = Command::new(bin)
        .arg("check")
        .arg("--json")
        .arg(&sample)
        .output()
        .expect("Failed to execute aurora check --json");
    assert!(output.status.success());

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\"ok\":true"), "unexpected JSON: {stdout}");
    assert!(stdout.contains("\"errors\":[]"), "unexpected JSON: {stdout}");
}

#[test]
fn test_cli_check_json_reports_errors() {
    let bin = get_aurora_bin();
    let path = std::env::temp_dir().join(format!("aurora_check_json_{}.au", std::process::id()));
    fs::write(&path, "def main() {\n    let x = \"unterminated\n}\n")
        .expect("write temp source");

    let output = Command::new(bin)
        .arg("check")
        .arg("--json")
        .arg(&path)
        .output()
        .expect("Failed to execute aurora check --json");
    let _ = fs::remove_file(&path);

    assert!(!output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\"ok\":false"), "unexpected JSON: {stdout}");
    assert!(stdout.contains("\"line\":"), "unexpected JSON: {stdout}");
}

#[test]
fn test_cli_fmt_check_json() {
    let bin = get_aurora_bin();
    let sample = get_repo_root().join("tests/golden/02_structs.au");

    let output = Command::new(bin)
        .arg("fmt")
        .arg("--check")
        .arg("--json")
        .arg(&sample)
        .output()
        .expect("Failed to execute aurora fmt --check --json");
    assert!(output.status.success());

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\"ok\":true"), "unexpected JSON: {stdout}");
    assert!(stdout.contains("\"formatted\":true"), "unexpected JSON: {stdout}");
}

#[test]
fn test_cli_migrate_rewrites_legacy_syntax() {
    let bin = get_aurora_bin();
    let path = std::env::temp_dir().join(format!("aurora_migrate_{}.au", std::process::id()));
    fs::write(
        &path,
        "fn main() {\n    let mut total = 1;\n    total += 2;\n    println(total)\n}\n",
    )
    .expect("write legacy source");

    let migrate = Command::new(bin)
        .arg("migrate")
        .arg(&path)
        .output()
        .expect("Failed to execute aurora migrate");
    assert!(migrate.status.success());

    let migrated = fs::read_to_string(&path).expect("read migrated source");
    assert!(migrated.contains("def main()"), "migration output: {migrated}");
    assert!(migrated.contains("var total = 1"), "migration output: {migrated}");
    assert!(!migrated.contains("let mut"), "migration output: {migrated}");
    assert!(!migrated.contains(';'), "migration output: {migrated}");

    let check = Command::new(bin)
        .arg("check")
        .arg(&path)
        .output()
        .expect("Failed to execute aurora check after migration");
    let _ = fs::remove_file(&path);
    assert!(
        check.status.success(),
        "migrated source failed to check:\n{}{}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
}

#[test]
fn test_cli_migrate_check_reports_pending_work() {
    let bin = get_aurora_bin();
    let path = std::env::temp_dir().join(format!("aurora_migrate_check_{}.au", std::process::id()));
    fs::write(&path, "fn main() {\n}\n").expect("write legacy source");

    let output = Command::new(bin)
        .arg("migrate")
        .arg("--check")
        .arg("--json")
        .arg(&path)
        .output()
        .expect("Failed to execute aurora migrate --check");
    let original = fs::read_to_string(&path).expect("read source");
    let _ = fs::remove_file(&path);

    assert!(!output.status.success());
    assert_eq!(original, "fn main() {\n}\n", "check mode must not write");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\"changed\":true"), "unexpected JSON: {stdout}");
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


#[test]
fn test_cli_aot_mir_backend_runs_and_matches_vm() {
    let bin = get_aurora_bin();
    let sample = get_repo_root().join("tests/golden/01_basics.au");
    let exe = std::env::temp_dir().join(format!(
        "aurora_cli_mir_{}{}",
        std::process::id(),
        if cfg!(windows) { ".exe" } else { "" }
    ));

    let clang_available = Command::new("clang")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !clang_available {
        eprintln!("clang not available; skipping MIR AOT CLI test");
        return;
    }

    let compile = Command::new(bin)
        .arg("aot")
        .arg(&sample)
        .arg("--backend")
        .arg("mir")
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("Failed to execute aurora aot --backend mir");
    assert!(
        compile.status.success(),
        "MIR AOT failed:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let native = Command::new(&exe)
        .output()
        .expect("Failed to run MIR binary");
    let _ = fs::remove_file(&exe);
    assert!(
        native.status.success(),
        "MIR binary failed:\n{}",
        String::from_utf8_lossy(&native.stderr)
    );

    let vm = Command::new(bin)
        .arg("run")
        .arg(&sample)
        .output()
        .expect("Failed to run sample on the VM");
    assert!(vm.status.success());

    let native_stdout = String::from_utf8_lossy(&native.stdout).replace("\r\n", "\n");
    let vm_stdout = String::from_utf8_lossy(&vm.stdout).replace("\r\n", "\n");
    assert_eq!(native_stdout, vm_stdout);
}

#[test]
fn test_cli_aot_x64_backend_runs_and_matches_vm() {
    let bin = get_aurora_bin();
    let sample = get_repo_root().join("tests/golden/01_basics.au");
    let exe = std::env::temp_dir().join(format!(
        "aurora_cli_x64_{}{}",
        std::process::id(),
        if cfg!(windows) { ".exe" } else { "" }
    ));

    if aurora_x64::find_clang().is_none() {
        eprintln!("clang not available; skipping x64 AOT CLI test");
        return;
    }

    let compile = Command::new(bin)
        .arg("aot")
        .arg(&sample)
        .arg("--backend")
        .arg("x64")
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("Failed to execute aurora aot --backend x64");
    assert!(
        compile.status.success(),
        "x64 AOT failed:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let native = Command::new(&exe)
        .output()
        .expect("Failed to run x64 binary");
    let _ = fs::remove_file(&exe);
    assert!(
        native.status.success(),
        "x64 binary failed:\n{}",
        String::from_utf8_lossy(&native.stderr)
    );

    let vm = Command::new(bin)
        .arg("run")
        .arg(&sample)
        .output()
        .expect("Failed to run sample on the VM");
    assert!(vm.status.success());

    let native_stdout = String::from_utf8_lossy(&native.stdout).replace("\r\n", "\n");
    let vm_stdout = String::from_utf8_lossy(&vm.stdout).replace("\r\n", "\n");
    assert_eq!(native_stdout, vm_stdout);
    assert!(
        native_stdout.contains("Aurora 4 7 yes large"),
        "{native_stdout}"
    );
}

#[test]
fn test_cli_aot_x64_emit_asm() {
    let bin = get_aurora_bin();
    let sample = get_repo_root().join("tests/golden/01_basics.au");
    let exe = std::env::temp_dir().join(format!(
        "aurora_cli_x64_asm_{}{}",
        std::process::id(),
        if cfg!(windows) { ".exe" } else { "" }
    ));
    let asm = exe.with_extension("s");
    let _ = fs::remove_file(&exe);
    let _ = fs::remove_file(&asm);

    if aurora_x64::find_clang().is_none() {
        eprintln!("clang not available; skipping x64 --emit-asm CLI test");
        return;
    }

    let compile = Command::new(bin)
        .arg("aot")
        .arg(&sample)
        .arg("--backend")
        .arg("x64")
        .arg("--emit-asm")
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("Failed to execute aurora aot --backend x64 --emit-asm");
    assert!(
        compile.status.success(),
        "x64 AOT with --emit-asm failed:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let assembly = fs::read_to_string(&asm).expect("assembly file should be written");
    assert!(assembly.contains(".intel_syntax noprefix"), "{assembly}");
    assert!(assembly.contains("call av_print"), "{assembly}");
    assert!(!assembly.contains("bytecode"), "{assembly}");
    assert!(exe.is_file(), "native executable should be produced");

    let _ = fs::remove_file(&exe);
    let _ = fs::remove_file(&asm);
}

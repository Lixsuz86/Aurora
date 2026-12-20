//! CLI end-to-end integration test suite.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn get_aurora_bin() -> &'static str {
    env!("CARGO_BIN_EXE_aurora")
}

fn find_gcc_on_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        for name in ["gcc", "gcc.exe"] {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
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
    assert!(
        stdout.contains("\"errors\":[]"),
        "unexpected JSON: {stdout}"
    );
}

#[test]
fn test_cli_check_json_reports_errors() {
    let bin = get_aurora_bin();
    let path = std::env::temp_dir().join(format!("aurora_check_json_{}.au", std::process::id()));
    fs::write(&path, "def main() {\n    let x = \"unterminated\n}\n").expect("write temp source");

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
    assert!(
        stdout.contains("\"formatted\":true"),
        "unexpected JSON: {stdout}"
    );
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
    assert!(
        migrated.contains("def main()"),
        "migration output: {migrated}"
    );
    assert!(
        migrated.contains("var total = 1"),
        "migration output: {migrated}"
    );
    assert!(
        !migrated.contains("let mut"),
        "migration output: {migrated}"
    );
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
    assert!(
        stdout.contains("\"changed\":true"),
        "unexpected JSON: {stdout}"
    );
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

    if !aurora_x64::toolchain_available() {
        eprintln!("C toolchain not available; skipping x64 AOT CLI test");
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
fn test_cli_aot_default_backend_is_x64() {
    let bin = get_aurora_bin();
    let sample = get_repo_root().join("tests/golden/01_basics.au");
    let exe = std::env::temp_dir().join(format!(
        "aurora_cli_default_{}{}",
        std::process::id(),
        if cfg!(windows) { ".exe" } else { "" }
    ));
    let _ = fs::remove_file(&exe);

    if !aurora_x64::toolchain_available() {
        eprintln!("C toolchain not available; skipping default backend CLI test");
        return;
    }

    let compile = Command::new(bin)
        .arg("aot")
        .arg(&sample)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("Failed to execute aurora aot");
    assert!(
        compile.status.success(),
        "default AOT failed:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let compile_stdout = String::from_utf8_lossy(&compile.stdout);
    assert!(
        compile_stdout.contains("via x86-64"),
        "default backend should be x86-64, got:\n{compile_stdout}"
    );

    let native = Command::new(&exe)
        .output()
        .expect("Failed to run default AOT binary");
    let _ = fs::remove_file(&exe);
    assert!(
        native.status.success(),
        "default AOT binary failed:\n{}",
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
fn test_cli_aot_x64_honors_toolchain_env_and_falls_back() {
    let bin = get_aurora_bin();
    let sample = get_repo_root().join("tests/golden/01_basics.au");
    let exe = std::env::temp_dir().join(format!(
        "aurora_cli_env_{}{}",
        std::process::id(),
        if cfg!(windows) { ".exe" } else { "" }
    ));
    let _ = fs::remove_file(&exe);

    let Some(compiler) = find_gcc_on_path().or_else(aurora_x64::find_c_compiler) else {
        eprintln!("C toolchain not available; skipping toolchain override CLI test");
        return;
    };

    let vm = Command::new(bin)
        .arg("run")
        .arg(&sample)
        .output()
        .expect("Failed to run sample on the VM");
    assert!(vm.status.success());
    let vm_stdout = String::from_utf8_lossy(&vm.stdout).replace("\r\n", "\n");

    // Explicit AURORA_CC / AURORA_LINKER overrides take the first candidate
    // slot and can drive both runtime compilation and linking.
    let compile = Command::new(bin)
        .arg("aot")
        .arg(&sample)
        .arg("-o")
        .arg(&exe)
        .env("AURORA_CC", &compiler)
        .env("AURORA_LINKER", &compiler)
        .output()
        .expect("Failed to execute aurora aot with toolchain overrides");
    assert!(
        compile.status.success(),
        "AOT with toolchain overrides failed:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let native = Command::new(&exe)
        .output()
        .expect("Failed to run override AOT binary");
    let _ = fs::remove_file(&exe);
    assert!(native.status.success());
    assert_eq!(
        String::from_utf8_lossy(&native.stdout).replace("\r\n", "\n"),
        vm_stdout
    );

    // An unavailable override falls back to the discovered toolchain instead
    // of disabling native compilation outright.
    let missing =
        std::env::temp_dir().join(format!("aurora-missing-toolchain-{}", std::process::id()));
    let compile = Command::new(bin)
        .arg("aot")
        .arg(&sample)
        .arg("-o")
        .arg(&exe)
        .env("AURORA_CC", &missing)
        .env("AURORA_LINKER", &missing)
        .output()
        .expect("Failed to execute aurora aot with missing toolchain overrides");
    assert!(
        compile.status.success(),
        "AOT fallback from unavailable overrides failed:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let native = Command::new(&exe)
        .output()
        .expect("Failed to run fallback AOT binary");
    let _ = fs::remove_file(&exe);
    assert!(native.status.success());
    assert_eq!(
        String::from_utf8_lossy(&native.stdout).replace("\r\n", "\n"),
        vm_stdout
    );
}

#[test]
fn test_cli_aot_x64_matches_llvm_on_supported_programs() {
    let bin = get_aurora_bin();
    if !aurora_x64::toolchain_available() || aurora_codegen::find_clang().is_none() {
        eprintln!("C toolchain or LLVM not available; skipping x64/LLVM parity CLI test");
        return;
    }

    let root = get_repo_root();
    let programs = [
        "tests/golden/01_basics.au",
        "tests/golden/04_control.au",
        "tests/golden/06_raw_memory.au",
        "tests/golden/07_generics.au",
        "examples/algorithms.au",
        "examples/native_aot.au",
        "examples/systems_lowlevel.au",
    ];
    let pid = std::process::id();
    let ext = if cfg!(windows) { ".exe" } else { "" };

    for (index, relative) in programs.iter().enumerate() {
        let source = root.join(relative);
        let x64_exe = std::env::temp_dir().join(format!("aurora_parity_x64_{pid}_{index}{ext}"));
        let mir_exe = std::env::temp_dir().join(format!("aurora_parity_mir_{pid}_{index}{ext}"));
        let _ = fs::remove_file(&x64_exe);
        let _ = fs::remove_file(&mir_exe);

        let mut outputs = Vec::new();
        for (backend, exe) in [("x64", &x64_exe), ("mir", &mir_exe)] {
            let compile = Command::new(bin)
                .arg("aot")
                .arg(&source)
                .arg("--backend")
                .arg(backend)
                .arg("-o")
                .arg(exe)
                .output()
                .unwrap_or_else(|error| {
                    panic!("failed to run {backend} AOT for {relative}: {error}")
                });
            assert!(
                compile.status.success(),
                "{backend} AOT failed for {relative}:\n{}",
                String::from_utf8_lossy(&compile.stderr)
            );
            let run = Command::new(exe).output().unwrap_or_else(|error| {
                panic!("failed to run {backend} binary for {relative}: {error}")
            });
            assert!(
                run.status.success(),
                "{backend} binary failed for {relative}:\n{}",
                String::from_utf8_lossy(&run.stderr)
            );
            outputs.push(String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"));
        }
        let _ = fs::remove_file(&x64_exe);
        let _ = fs::remove_file(&mir_exe);
        assert_eq!(
            outputs[0], outputs[1],
            "x64/LLVM output mismatch for {relative}"
        );
    }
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

    if !aurora_x64::toolchain_available() {
        eprintln!("C toolchain not available; skipping x64 --emit-asm CLI test");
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

#[test]
fn test_cli_aot_x64_matches_mir_on_scalar_edge_cases() {
    let bin = get_aurora_bin();
    if !aurora_x64::toolchain_available() {
        eprintln!("C toolchain not available; skipping x64/MIR parity CLI test");
        return;
    }

    let pid = std::process::id();
    let source = std::env::temp_dir().join(format!("aurora_cli_x64_mir_edges_{pid}.au"));
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let x64_exe = std::env::temp_dir().join(format!("aurora_cli_edges_x64_{pid}{ext}"));
    let mir_exe = std::env::temp_dir().join(format!("aurora_cli_edges_mir_{pid}{ext}"));
    let code = r#"
def classify(n: i64) -> string {
    match n {
        0 => "zero"
        1 => "one"
        _ => "many"
    }
}

def char_class(c: char) -> string {
    match c {
        'A' => "alpha"
        _ => "other"
    }
}

def pick(c: bool, x: i64, y: i64) -> i64 {
    if c { x } else { y }
}

def main() {
    var a = 1
    var b = 2
    var i = 0
    var acc = 0
    while i < 4 {
        let t = a
        a = b
        b = t
        acc += pick(i == 2, a, b)
        i += 1
    }
    let u8v: u8 = 250
    let f: f32 = 2.5
    let c: char = 'A'
    println("edge:", a, b, acc, (u8v + 10) as i64, (f % 1.0 as f32) as f64)
    println("char:", c == 'A', c != 'B', char_class('A'), char_class('B'))
    println("match:", classify(0), classify(1), classify(9))
    println("mix:", "n=" + 42, math.max(3, 7), bit.count_ones(0b1011_0110), str.char_at("aurora", 1), -7 % 3)
}
"#;
    fs::write(&source, code).expect("write parity source");

    for (backend, exe) in [("x64", &x64_exe), ("mir", &mir_exe)] {
        let compile = Command::new(bin)
            .arg("aot")
            .arg(&source)
            .arg("--backend")
            .arg(backend)
            .arg("-o")
            .arg(exe)
            .output()
            .expect("Failed to execute aurora aot");
        assert!(
            compile.status.success(),
            "{backend} AOT failed:\n{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let run = Command::new(exe)
            .output()
            .expect("Failed to run AOT binary");
        let _ = fs::remove_file(exe);
        assert!(
            run.status.success(),
            "{backend} binary failed:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let stdout = String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n");
        let expected = "edge: 1 2 7 260 0.5\n\
char: true true alpha other\n\
match: zero one many\n\
mix: n=42 7 5 u -1\n";
        assert_eq!(stdout, expected, "{backend} backend output mismatch");
    }
    let _ = fs::remove_file(&source);
}

#[test]
fn test_cli_reports_syntax_errors_for_check_and_aot() {
    let bin = get_aurora_bin();
    let pid = std::process::id();
    let source = std::env::temp_dir().join(format!("aurora_cli_bad_syntax_{pid}.au"));
    let exe = std::env::temp_dir().join(format!(
        "aurora_cli_bad_syntax_{pid}{}",
        if cfg!(windows) { ".exe" } else { "" }
    ));
    fs::write(&source, "def main( {\n    println(\"x\")\n}\n").expect("write bad syntax source");

    for args in [
        vec!["check".to_string(), source.to_string_lossy().into_owned()],
        vec![
            "aot".to_string(),
            source.to_string_lossy().into_owned(),
            "--backend".to_string(),
            "x64".to_string(),
            "-o".to_string(),
            exe.to_string_lossy().into_owned(),
        ],
    ] {
        let output = Command::new(bin)
            .args(&args)
            .output()
            .expect("Failed to execute aurora CLI");
        assert!(!output.status.success(), "expected failure for {args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Unexpected token") || stderr.contains("Parse error"),
            "stderr should report syntax error for {args:?}: {stderr}"
        );
    }
    assert!(!exe.exists(), "syntax error must not produce an executable");

    let _ = fs::remove_file(&source);
    let _ = fs::remove_file(&exe);
}

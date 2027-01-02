use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "mac",
        "windows" => "windows",
        "freebsd" => "freebsd",
        "openbsd" => "openbsd",
        "netbsd" => "netbsd",
        "dragonfly" => "dragonfly",
        _ => "linux",
    }
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !path.exists() {
        assert!(Instant::now() < deadline, "timed out waiting for {path:?}");
        std::thread::yield_now();
    }
}

#[test]
fn matrix_worker() {
    let Ok(mode) = std::env::var("MATRIX_TEST_MODE") else {
        return;
    };
    let directory = std::env::var("MATRIX_TEST_DIR").unwrap();
    let directory = Path::new(&directory);
    let value = std::env::var("CARGO_MAKE_MATRIX_AXIS").unwrap();
    fs::write(directory.join(format!("start-{value}")), "").unwrap();
    match mode.as_str() {
        "ordered" | "pair" => {
            if value == "a" {
                wait_for(&directory.join("start-b"));
                wait_for(&directory.join(if mode == "ordered" {
                    "start-c"
                } else {
                    "done-b"
                }));
            } else if value == "b" {
                wait_for(&directory.join("start-a"));
                println!("BLOCK-b");
                eprintln!("ERROR-b");
                fs::write(directory.join("done-b"), "").unwrap();
                return;
            }
            println!("BLOCK-{value}");
            eprintln!("ERROR-{value}");
        }
        "fail-two" => {
            if value == "a" {
                wait_for(&directory.join("start-b"));
                wait_for(&directory.join("fail-b"));
                std::process::exit(41);
            } else if value == "b" {
                wait_for(&directory.join("start-a"));
                fs::write(directory.join("fail-b"), "").unwrap();
                std::process::exit(42);
            }
        }
        "fail" => {
            if value == "a" {
                std::process::exit(41);
            }
        }
        "held" => {
            assert_eq!(std::env::var("TASK_ONLY").unwrap(), value);
            // macOS temp directories are symlinked
            assert_eq!(
                std::env::current_dir().unwrap().canonicalize().unwrap(),
                directory.join("sub").canonicalize().unwrap()
            );
            wait_for(&directory.join("release"));
        }
        "parent" => {
            assert_eq!(value, "parent");
            assert_eq!(std::env::var("TASK_ONLY").unwrap(), "original");
            println!("PARENT-parent");
        }
        _ => panic!("unknown mode"),
    }
}

#[test]
fn numeric_parallel_caps_concurrency_and_isolates_task_environment_and_cwd() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("sub")).unwrap();
    let executable =
        serde_json::to_string(std::env::current_exe().unwrap().to_str().unwrap()).unwrap();
    let dir = serde_json::to_string(directory.path().to_str().unwrap()).unwrap();
    let makefile = format!(
        r#"[config]
skip_git_env_info = true
skip_rust_env_info = true
[tasks.test]
workspace = false
matrix = {{ axis = ["a", "b", "c"] }}
parallel = 1
cwd = "sub"
env = {{ MATRIX_TEST_DIR = {dir}, MATRIX_TEST_MODE = "held", TASK_ONLY = "${{CARGO_MAKE_MATRIX_AXIS}}" }}
command = {executable}
args = ["--exact", "matrix_worker", "--nocapture"]
[tasks.test.{platform}]
parallel = 2
"#,
        platform = platform()
    );
    fs::write(directory.path().join("Makefile.toml"), makefile).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_cargo-make"))
        .current_dir(directory.path())
        .args(["make", "--disable-check-for-updates", "--no-color", "test"])
        .env_remove("TASK_ONLY")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for(&directory.path().join("start-a"));
    wait_for(&directory.path().join("start-b"));
    assert!(!directory.path().join("start-c").exists());
    fs::write(directory.path().join("release"), "").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(directory.path().join("start-c").exists());
}

#[test]
fn print_steps_shows_parallel_fields() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("Makefile.toml"),
        r#"[tasks.matrix-listing]
workspace = false
matrix = { axis = ["a", "b"] }
parallel = 2
command = "echo"
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-make"))
        .current_dir(directory.path())
        .args([
            "make",
            "--disable-check-for-updates",
            "--no-color",
            "--print-steps",
            "matrix-listing",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output_text = format!("{stdout}{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output_text
            .split_whitespace()
            .collect::<String>()
            .contains("parallel:Some(Number(2),"),
        "{output_text}"
    );
}

fn run_matrix(directory: &Path, mode: &str, extra: &str) -> Output {
    let executable = std::env::current_exe().unwrap();
    let executable = serde_json::to_string(executable.to_str().unwrap()).unwrap();
    let dir = serde_json::to_string(directory.to_str().unwrap()).unwrap();
    let makefile = format!(
        r#"[config]
skip_git_env_info = true
skip_rust_env_info = true
[tasks.test]
workspace = false
matrix = {{ axis = ["a", "b", "c"] }}
{extra}
env = {{ MATRIX_TEST_DIR = {dir}, MATRIX_TEST_MODE = "{mode}" }}
command = {executable}
args = ["--exact", "matrix_worker", "--nocapture"]
"#
    );
    fs::write(directory.join("Makefile.toml"), makefile).unwrap();
    Command::new(env!("CARGO_BIN_EXE_cargo-make"))
        .current_dir(directory)
        .args(["make", "--disable-check-for-updates", "--no-color", "test"])
        .env("CARGO_MAKE_MATRIX_AXIS", "parent")
        .output()
        .unwrap()
}

fn run_makefile(directory: &Path, makefile: &str, task: &str) -> Output {
    fs::write(directory.join("Makefile.toml"), makefile).unwrap();
    Command::new(env!("CARGO_BIN_EXE_cargo-make"))
        .current_dir(directory)
        .args(["make", "--disable-check-for-updates", "--no-color", task])
        .env("CARGO_MAKE_MATRIX_AXIS", "parent")
        .env("TASK_ONLY", "original")
        .output()
        .unwrap()
}

#[test]
fn forked_matrix_uses_current_binary_without_cargo_on_path() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("Makefile.toml"),
        r#"[config]
skip_git_env_info = true
skip_rust_env_info = true
skip_crate_env_info = true
[tasks.matrix]
workspace = false
matrix = { axis = ["a", "b"] }
parallel = 1
script_runner = "@duckscript"
script = ['echo "VALUE-${CARGO_MAKE_MATRIX_AXIS}"']
[tasks.outer]
workspace = false
run_task = { name = "matrix", fork = true }
"#,
    )
    .unwrap();
    for (binary, subcommand) in [
        (env!("CARGO_BIN_EXE_cargo-make"), true),
        (env!("CARGO_BIN_EXE_makers"), false),
    ] {
        let mut command = Command::new(binary);
        command
            .current_dir(directory.path())
            .env("PATH", directory.path());
        if subcommand {
            command.arg("make");
        }
        let output = command
            .args(["--disable-check-for-updates", "--no-color", "outer"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{binary}\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("VALUE-a"), "{stdout}");
        assert!(stdout.contains("VALUE-b"), "{stdout}");
    }
}

#[test]
fn invalid_parallel_options_are_reported() {
    for (definition, expected) in [
        (
            "matrix = { axis = ['a'] }\nparallel = 0",
            "parallel must be a positive integer",
        ),
        (
            "matrix = { axis = ['a'] }\nparallel = -1",
            "positive integer",
        ),
        (
            "matrix = { axis = ['a'] }\nparallel = 1.5",
            "positive integer",
        ),
        (
            "matrix = { axis = ['a'] }\nparallel = '2'",
            "positive integer",
        ),
        ("parallel = true", "parallel requires a matrix"),
        ("parallel = 2", "parallel requires a matrix"),
        (
            "matrix = { axis = ['a'] }\nparallel = 1\nassign = 'OUT'",
            "assign cannot be used",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let makefile = format!(
            "[tasks.test]\nworkspace = false\n{definition}\ncommand = 'echo'\nargs = ['bad']\n"
        );
        let output = run_makefile(directory.path(), &makefile, "test");
        assert!(!output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stdout.contains(expected) || stderr.contains(expected),
            "expected {expected:?} in stdout {stdout:?} or stderr {stderr:?}"
        );
    }
    let directory = tempfile::tempdir().unwrap();
    let output = run_makefile(
        directory.path(),
        "[tasks.test]\nworkspace = false\nparallel = false\ncommand = 'echo'\n",
        "test",
    );
    assert!(output.status.success());
}

#[test]
fn numeric_parallel_implies_parallel_and_parent_environment_is_preserved() {
    let directory = tempfile::tempdir().unwrap();
    let executable =
        serde_json::to_string(std::env::current_exe().unwrap().to_str().unwrap()).unwrap();
    let dir = serde_json::to_string(directory.path().to_str().unwrap()).unwrap();
    let makefile = format!(
        r#"[config]
skip_git_env_info = true
skip_rust_env_info = true
[tasks.dep]
workspace = false
script_runner = "@duckscript"
script = ['echo MATRIX-DEPENDENCY']
[tasks.matrix]
workspace = false
dependencies = ["dep"]
matrix = {{ axis = ["a", "b"] }}
parallel = 2
env = {{ MATRIX_TEST_DIR = {dir}, MATRIX_TEST_MODE = "pair", TASK_ONLY = "${{CARGO_MAKE_MATRIX_AXIS}}" }}
command = {executable}
args = ["--exact", "matrix_worker", "--nocapture"]
[tasks.verify]
workspace = false
dependencies = ["matrix"]
env = {{ MATRIX_TEST_DIR = {dir}, MATRIX_TEST_MODE = "parent" }}
command = {executable}
args = ["--exact", "matrix_worker", "--nocapture"]
"#
    );
    let output = run_makefile(directory.path(), &makefile, "verify");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("PARENT-parent"), "{stdout}");
    assert_eq!(stdout.matches("MATRIX-DEPENDENCY").count(), 1);
}

#[test]
fn condition_script_and_run_task_execute_in_child() {
    let directory = tempfile::tempdir().unwrap();
    let makefile = r#"
[config]
skip_git_env_info = true
skip_rust_env_info = true
[tasks.inner]
workspace = false
script_runner = "@duckscript"
script = ['echo "INNER-${CARGO_MAKE_MATRIX_AXIS}"']
[tasks.matrix]
workspace = false
matrix = { axis = ["true", "false"] }
parallel = true
condition = { env_true = ["CARGO_MAKE_MATRIX_AXIS"] }
run_task = "inner"
"#;
    let output = run_makefile(directory.path(), makefile, "matrix");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("INNER-true"), "{stdout}");
    assert!(!stdout.contains("INNER-false"), "{stdout}");
}

#[test]
fn forked_matrix_forwards_task_arguments() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("Makefile.toml"),
        r#"[tasks.matrix-args]
workspace = false
matrix = { axis = ["a", "b"] }
parallel = true
script = '''
#!@duckscript
echo "ARG-${1}-${2}"
echo "MARKER-${CARGO_MAKE_MATRIX_FORK_TASK}"
'''
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-make"))
        .current_dir(directory.path())
        .args([
            "make",
            "--disable-check-for-updates",
            "--no-color",
            "--loglevel",
            "verbose",
            "matrix-args",
            "one",
            "two words",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert_eq!(stdout.matches("ARG-one-two words").count(), 2, "{stdout}");
    assert_eq!(stdout.matches("MARKER-").count(), 2, "{stdout}");
    let logs = format!("{stdout}{stderr}");
    assert!(
        logs.contains("Running Task: matrix-args")
            && logs.contains("Execute Command:")
            && logs.contains("matrix-args"),
        "{logs}"
    );
}

#[test]
fn former_internal_cli_option_is_not_a_dispatch_mode() {
    let internal_option = ["--cargo-make-internal-", "matrix"].concat();
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-make"))
        .arg(internal_option)
        .output()
        .unwrap();
    assert!(!output.status.success());
}

#[test]
fn nested_parallel_matrix_runs_after_clearing_parent_marker() {
    let directory = tempfile::tempdir().unwrap();
    let makefile = r#"
[config]
skip_git_env_info = true
skip_rust_env_info = true
[tasks.inner]
workspace = false
matrix = { inner = ["a", "b"] }
parallel = 1
script_runner = "@duckscript"
script = ['echo "NESTED-${CARGO_MAKE_MATRIX_OUTER}-${CARGO_MAKE_MATRIX_INNER}"']
[tasks.outer]
workspace = false
matrix = { outer = ["x", "y"] }
parallel = 2
run_task = "inner"
"#;
    let output = run_makefile(directory.path(), makefile, "outer");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stdout.matches("NESTED-").count(), 4, "{stdout}");
    assert!(stdout.contains("NESTED-x-a"), "{stdout}");
    assert!(stdout.contains("NESTED-y-b"), "{stdout}");
}

#[test]
fn absent_and_false_parallel_keep_sequential_semantics_and_run_dependencies_once() {
    for parallel in ["", "parallel = false\n"] {
        let directory = tempfile::tempdir().unwrap();
        let makefile = r#"
[config]
skip_git_env_info = true
skip_rust_env_info = true
[tasks.dep]
workspace = false
script_runner = "@duckscript"
script = ['echo DEPENDENCY']
[tasks.matrix]
workspace = false
dependencies = ["dep"]
matrix = { axis = ["a", "b"] }
@@PARALLEL@@
env = { TASK_ONLY = "${CARGO_MAKE_MATRIX_AXIS}" }
script_runner = "@duckscript"
script = ['echo "VALUE-${CARGO_MAKE_MATRIX_AXIS}"']
[tasks.verify]
workspace = false
dependencies = ["matrix"]
script_runner = "@duckscript"
script = ['echo "RESTORED-${CARGO_MAKE_MATRIX_AXIS}-${TASK_ONLY}"']
"#
        .replace("@@PARALLEL@@", parallel);
        let output = run_makefile(directory.path(), &makefile, "verify");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(stdout.matches("DEPENDENCY").count(), 1);
        assert!(stdout.find("VALUE-a").unwrap() < stdout.find("VALUE-b").unwrap());
        assert!(stdout.contains("RESTORED-parent-b"), "{stdout}");
    }
}

#[test]
fn stdout_logs_are_preserved() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("Makefile.toml"),
        r#"[tasks.matrix-log]
workspace = false
matrix = { axis = ["a", "b"] }
parallel = true
script_runner = "@duckscript"
script = ['echo "VALUE-${CARGO_MAKE_MATRIX_AXIS}"']
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_cargo-make"))
        .current_dir(directory.path())
        .args([
            "make",
            "--disable-check-for-updates",
            "--no-color",
            "matrix-log",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stderr.contains("[cargo-make]"));
    assert!(stdout.find("VALUE-a").unwrap() < stdout.find("VALUE-b").unwrap());
}

#[test]
fn output_is_ordered_and_separated_despite_completion_order() {
    let directory = tempfile::tempdir().unwrap();
    let output = run_matrix(directory.path(), "ordered", "parallel = 10");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.find("BLOCK-a").unwrap() < stdout.find("BLOCK-b").unwrap());
    assert!(stdout.find("BLOCK-b").unwrap() < stdout.find("BLOCK-c").unwrap());
    assert!(!stdout.contains("ERROR-"));
    assert!(stderr.find("ERROR-a").unwrap() < stderr.find("ERROR-b").unwrap());
    assert!(stderr.find("ERROR-b").unwrap() < stderr.find("ERROR-c").unwrap());
    assert!(!stderr.contains("BLOCK-"));
}

#[test]
fn fail_fast_and_ignore_errors() {
    for (limit, mode, ignore, expected) in [
        (1, "fail", false, vec!["a"]),
        (2, "fail-two", false, vec!["a", "b"]),
        (1, "fail", true, vec!["a", "b", "c"]),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let output = run_matrix(
            directory.path(),
            mode,
            &format!("parallel = {limit}\nignore_errors = {ignore}"),
        );
        assert_eq!(
            output.status.success(),
            ignore,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        for value in ["a", "b", "c"] {
            assert_eq!(
                directory.path().join(format!("start-{value}")).exists(),
                expected.contains(&value)
            );
        }
        if mode == "fail-two" {
            let output_text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output_text.contains("exit code: 41"), "{output_text}");
        }
    }
}

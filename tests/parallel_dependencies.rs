use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[test]
fn parallel_helper() {
    let Ok(name) = std::env::var("CM_PARALLEL_HELPER") else {
        return;
    };
    let dir = std::env::var("CM_PARALLEL_DIR").unwrap();
    let dir = Path::new(&dir);
    fs::write(dir.join(format!("{name}.start")), "").unwrap();
    if let Ok(wait_for) = std::env::var("CM_WAIT_FOR") {
        for item in wait_for.split(',') {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !dir.join(item).exists() {
                assert!(Instant::now() < deadline, "timed out waiting for {item}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    if let Ok(ms) = std::env::var("CM_SLEEP_MS") {
        thread::sleep(Duration::from_millis(ms.parse().unwrap()));
    }
    if let Ok(required) = std::env::var("CM_REQUIRE_ONE") {
        assert!(required.split(',').any(|item| dir.join(item).exists()));
    }
    if let Ok(expected) = std::env::var("CM_EXPECT_ENV") {
        assert_eq!(std::env::var("PARALLEL_TEST_VAR").unwrap(), expected);
    }
    if std::env::var_os("CM_EXPECT_UNSET").is_some() {
        assert!(std::env::var_os("PARALLEL_TEST_VAR").is_none());
    }
    if let Ok(expected) = std::env::var("CM_EXPECT_ASSIGN") {
        assert_eq!(std::env::var("ASSIGN_TEST_VALUE").unwrap(), expected);
    }
    if let Ok(expected) = std::env::var("CM_EXPECT_CWD") {
        assert_eq!(
            fs::canonicalize(std::env::current_dir().unwrap()).unwrap(),
            fs::canonicalize(expected).unwrap()
        );
    }
    if let Ok(expected) = std::env::var("CM_EXPECT_PROFILE") {
        assert_eq!(std::env::var("CARGO_MAKE_PROFILE").unwrap(), expected);
    }
    if let Ok(expected) = std::env::var("CM_EXPECT_ARGS") {
        let args = std::env::var("CARGO_MAKE_TASK_ARGS").unwrap();
        for value in expected.split('|') {
            assert!(args.contains(value), "{args}");
        }
    }
    if std::env::var_os("CM_RECORD").is_some() {
        let records = dir.join("records");
        fs::create_dir_all(&records).unwrap();
        let mut file = tempfile::NamedTempFile::new_in(records).unwrap();
        if let Ok(caller) = std::env::var("CARGO_MAKE_HOOK_CALLER") {
            writeln!(file, "{name}:{caller}").unwrap();
        } else {
            writeln!(file, "{name}").unwrap();
        }
        file.keep().unwrap();
    }
    if let Ok(matrix) = std::env::var("CARGO_MAKE_MATRIX_X") {
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(dir.join("matrix"))
            .unwrap();
        writeln!(file, "{matrix}").unwrap();
    }
    println!("OUT-{name}");
    eprintln!("ERR-{name}");
    fs::write(dir.join(format!("{name}.done")), "").unwrap();
    if std::env::var("CM_FAIL_ONCE").ok().as_deref() == Some(&name) {
        let marker = dir.join(format!("{name}.failed_once"));
        if !marker.exists() {
            fs::write(marker, "").unwrap();
            std::process::exit(7);
        }
    }
    if std::env::var_os("CM_FAIL").is_some() {
        std::process::exit(7);
    }
}

fn read_record(dir: &TempDir) -> String {
    let mut record = String::new();
    for entry in fs::read_dir(dir.path().join("records")).unwrap() {
        record.push_str(&fs::read_to_string(entry.unwrap().path()).unwrap());
    }
    record
}

#[test]
fn concurrent_helper_records_remain_distinct() {
    let dir = TempDir::new().unwrap();
    let mut children = Vec::new();
    for index in 0..32 {
        children.push(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "parallel_helper"])
                .env("CM_PARALLEL_DIR", dir.path())
                .env("CM_PARALLEL_HELPER", format!("event{index}"))
                .env("CM_RECORD", "true")
                .env_remove("CARGO_MAKE_HOOK_CALLER")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
    }
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let record = read_record(&dir);
    for index in 0..32 {
        assert_eq!(
            record
                .lines()
                .filter(|line| *line == format!("event{index}"))
                .count(),
            1,
            "{record}"
        );
    }
    assert_eq!(record.lines().count(), 32, "{record}");
}

fn helper(name: &str, settings: &[(&str, &str)], extra: &str) -> String {
    let exe = serde_json::to_string(&std::env::current_exe().unwrap().to_string_lossy()).unwrap();
    let mut task = format!(
        "\n[tasks.{name}]\ncommand = {exe}\nargs = [\"--exact\", \"parallel_helper\", \"--nocapture\"]\n{extra}\n[tasks.{name}.env]\nCM_PARALLEL_HELPER = \"{name}\"\n"
    );
    for (key, value) in settings {
        task.push_str(&format!(
            "{key} = {}\n",
            serde_json::to_string(value).unwrap()
        ));
    }
    task
}

fn run(makefile: &str, dir: &TempDir) -> Output {
    run_with_args(makefile, dir, &[])
}

fn run_with_args(makefile: &str, dir: &TempDir, args: &[&str]) -> Output {
    run_with_task_args(makefile, dir, args, &[])
}

fn run_with_task_args(makefile: &str, dir: &TempDir, args: &[&str], task_args: &[&str]) -> Output {
    run_with_binary(
        Path::new(env!("CARGO_BIN_EXE_cargo-make")),
        makefile,
        dir,
        args,
        task_args,
        true,
        false,
    )
}

fn run_with_binary(
    binary: &Path,
    makefile: &str,
    dir: &TempDir,
    args: &[&str],
    task_args: &[&str],
    subcommand: bool,
    isolated_path: bool,
) -> Output {
    fs::write(dir.path().join("Makefile.toml"), makefile).unwrap();
    let mut command = Command::new(binary);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("CARGO_MAKE_") {
            command.env_remove(key);
        }
    }
    if subcommand {
        command.arg("make");
    }
    if isolated_path {
        command.env("PATH", dir.path());
    }
    command
        .args([
            "--disable-check-for-updates",
            "--no-color",
            "--no-workspace",
        ])
        .args(args)
        .arg("all")
        .args(task_args)
        .env("CM_PARALLEL_DIR", dir.path())
        .env("PARALLEL_TEST_VAR", "original")
        .env("ASSIGN_TEST_VALUE", "parent")
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_MAKE_SKIP_GIT_ENV_INFO", "true")
        .env("CARGO_MAKE_SKIP_RUST_ENV_INFO", "true")
        .env("CARGO_MAKE_SKIP_CRATE_ENV_INFO", "true")
        .env("RUST_MIN_STACK", "8388608")
        .env("RUST_BACKTRACE", "0")
        .current_dir(dir.path())
        .output()
        .unwrap()
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn bounded_parallelism_and_ordered_output() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "{}{}{}{}",
        helper(
            "all",
            &[],
            "dependencies = [\"first\", \"second\", \"third\"]\nparallel = 2"
        ),
        helper("first", &[("CM_WAIT_FOR", "second.done")], ""),
        helper(
            "second",
            &[("CM_WAIT_FOR", "first.start"), ("CM_SLEEP_MS", "250")],
            ""
        ),
        helper(
            "third",
            &[
                ("CM_WAIT_FOR", "first.start,second.start"),
                ("CM_REQUIRE_ONE", "first.done,second.done")
            ],
            ""
        )
    );
    let output = run(&makefile, &dir);
    success(&output);
    for (stream, first, second) in [
        (&output.stdout, "OUT-first", "OUT-second"),
        (&output.stderr, "ERR-first", "ERR-second"),
    ] {
        let text = String::from_utf8_lossy(stream);
        assert!(
            text.find(first).unwrap() < text.find(second).unwrap(),
            "{text}"
        );
    }
}

#[test]
fn fail_fast_and_ignore_errors() {
    for ignore in [false, true] {
        let dir = TempDir::new().unwrap();
        let makefile = format!(
            "{}{}{}{}",
            helper("all", &[], &format!("dependencies = [\"first\", \"second\", \"queued\"]\nparallel = 2\nignore_errors = {ignore}")),
            helper("first", &[("CM_WAIT_FOR", "second.start"), ("CM_FAIL", "true")], ""),
            helper("second", &[("CM_WAIT_FOR", "first.done"), ("CM_SLEEP_MS", "300")], ""),
            helper("queued", &[], "")
        );
        let output = run(&makefile, &dir);
        assert_eq!(output.status.success(), ignore, "{output:?}");
        assert_eq!(dir.path().join("queued.start").exists(), ignore);
        assert_eq!(dir.path().join("all.start").exists(), ignore);
        assert!(dir.path().join("second.done").exists());
    }
}

#[test]
fn completed_duplicates_and_shared_transitive_dependencies() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "{}{}{}{}{}{}",
        helper(
            "all",
            &[],
            "dependencies = [\"already\", \"group\", \"branch\", \"shared\"]"
        ),
        helper("already", &[("CM_RECORD", "true")], ""),
        helper(
            "group",
            &[],
            "dependencies = [\"already\", \"branch\", \"branch\", \"other\"]\nparallel = 2"
        ),
        helper(
            "branch",
            &[("CM_RECORD", "true")],
            "dependencies = [\"shared\"]"
        ),
        helper(
            "other",
            &[("CM_RECORD", "true")],
            "dependencies = [\"shared\"]"
        ),
        helper("shared", &[("CM_RECORD", "true")], "")
    );
    let output = run(&makefile, &dir);
    success(&output);
    let record = read_record(&dir);
    for (name, count) in [("already", 1), ("branch", 1), ("other", 1), ("shared", 2)] {
        assert_eq!(
            record.lines().filter(|line| *line == name).count(),
            count,
            "{record}"
        );
    }
}

#[test]
fn matrix_runs_after_dependencies_and_sequentially() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "{}{}{}",
        helper("all", &[("CM_WAIT_FOR", "first.done,second.done")], "dependencies = [\"first\", \"second\"]\nparallel = 2\nmatrix = { x = [\"one\", \"two\"] }"),
        helper("first", &[("CM_WAIT_FOR", "second.start")], ""),
        helper("second", &[("CM_WAIT_FOR", "first.start")], "")
    );
    let output = run(&makefile, &dir);
    success(&output);
    assert_eq!(
        fs::read_to_string(dir.path().join("matrix")).unwrap(),
        "one\ntwo\n"
    );
}

#[test]
fn one_is_forked_and_default_is_in_process() {
    for (parallel, expected) in [
        ("parallel = 1", "original"),
        ("", "changed"),
        ("parallel = false", "changed"),
    ] {
        let dir = TempDir::new().unwrap();
        let makefile = format!(
            "\n[tasks.change]\nscript = '''\n#!@duckscript\nset_env PARALLEL_TEST_VAR changed\n'''\n{}{}",
            helper("all", &[("CM_EXPECT_ENV", expected)], &format!("dependencies = [\"change\", \"check\"]\n{parallel}")),
            helper("check", &[("CM_EXPECT_ENV", expected)], "")
        );
        let output = run(&makefile, &dir);
        success(&output);
    }
}

#[test]
fn true_and_no_dependencies_are_valid() {
    for value in ["true", "1", "3"] {
        let dir = TempDir::new().unwrap();
        let output = run(&helper("all", &[], &format!("parallel = {value}")), &dir);
        success(&output);
    }
}

#[test]
fn nested_forks_use_the_current_executable() {
    for (binary, subcommand) in [
        (env!("CARGO_BIN_EXE_cargo-make"), true),
        (env!("CARGO_BIN_EXE_makers"), false),
    ] {
        let dir = TempDir::new().unwrap();
        let makefile = format!(
            "{}{}{}",
            helper("all", &[], "dependencies = [\"group\"]\nparallel = 1"),
            helper("group", &[], "dependencies = [\"child\"]\nparallel = 1"),
            helper("child", &[], "")
        );
        let output = run_with_binary(
            Path::new(binary),
            &makefile,
            &dir,
            &[],
            &[],
            subcommand,
            true,
        );
        success(&output);
        assert!(dir.path().join("child.done").exists());
    }
}

#[test]
fn true_uses_available_parallelism() {
    let dir = TempDir::new().unwrap();
    let available = thread::available_parallelism().map_or(1, |value| value.get());
    let first = if available > 1 {
        vec![("CM_WAIT_FOR", "second.start")]
    } else {
        vec![("CM_RECORD", "true")]
    };
    let second = if available > 1 {
        vec![("CM_WAIT_FOR", "first.start")]
    } else {
        vec![("CM_WAIT_FOR", "first.done")]
    };
    let makefile = format!(
        "{}{}{}",
        helper(
            "all",
            &[],
            "dependencies = [\"first\", \"second\"]\nparallel = true"
        ),
        helper("first", &first, ""),
        helper("second", &second, "")
    );
    success(&run(&makefile, &dir));
}

#[test]
fn limit_one_starts_dependencies_serially() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "{}{}{}",
        helper(
            "all",
            &[],
            "dependencies = [\"first\", \"second\"]\nparallel = 1"
        ),
        helper("first", &[("CM_SLEEP_MS", "250")], ""),
        helper("second", &[("CM_REQUIRE_ONE", "first.done")], "")
    );
    success(&run(&makefile, &dir));
}

#[test]
fn invalid_parallel_values_fail_before_running_tasks() {
    for value in ["0", "-1", "1.5", "\"2\"", "\"true\""] {
        let dir = TempDir::new().unwrap();
        let output = run(&helper("all", &[], &format!("parallel = {value}")), &dir);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("positive integer"),
            "{output:?}"
        );
        assert!(!dir.path().join("all.start").exists());
    }
}

#[test]
fn print_steps_includes_parallel_branches_without_running_them() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "{}{}{}",
        helper(
            "all",
            &[],
            "dependencies = [\"first\", \"second\"]\nparallel = 2"
        ),
        helper("first", &[], ""),
        helper("second", &[], "")
    );
    let output = run_with_args(&makefile, &dir, &["--print-steps"]);
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("first") && stdout.contains("second"),
        "{stdout}"
    );
    assert!(!dir.path().join("first.start").exists());
    assert!(!dir.path().join("second.start").exists());
}

#[test]
fn fork_inherits_profile_and_task_arguments() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "{}{}",
        helper("all", &[], "dependencies = [\"child\"]\nparallel = 1"),
        helper(
            "child",
            &[
                ("CM_EXPECT_PROFILE", "ci"),
                ("CM_EXPECT_ARGS", "alpha|two words")
            ],
            ""
        )
    );
    let output = run_with_task_args(
        &makefile,
        &dir,
        &["--profile", "ci"],
        &["alpha", "two words"],
    );
    success(&output);
}

#[test]
fn logs_follow_the_selected_stream() {
    for (args, logs_stdout) in [
        (vec![], false),
        (vec!["--log-output", "stdout"], true),
        (vec!["--log-output", "stderr"], false),
    ] {
        let dir = TempDir::new().unwrap();
        let makefile = format!(
            "{}{}",
            helper("all", &[], "dependencies = [\"first\"]\nparallel = 1"),
            helper("first", &[], "")
        );
        let output = run_with_args(&makefile, &dir, &args);
        success(&output);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stdout.contains("OUT-first") && stderr.contains("ERR-first"));
        assert_eq!(stdout.contains("Task: first"), logs_stdout, "{stdout}");
        assert_eq!(stderr.contains("Task: first"), !logs_stdout, "{stderr}");
    }

    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "[tasks.change_log_env]\nscript = '''\n#!@duckscript\nset_env CARGO_MAKE_LOG_OUTPUT stdout\n'''\n{}{}{}",
        helper("all", &[], "dependencies = [\"change_log_env\", \"group\"]"),
        helper("group", &[], "dependencies = [\"first\"]\nparallel = 1"),
        helper("first", &[], "")
    );
    let output = run(&makefile, &dir);
    success(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("Task: first"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Task: first"));
}

#[test]
fn earliest_failure_is_reported_in_declaration_order() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "{}{}{}{}",
        helper(
            "all",
            &[],
            "dependencies = [\"first\", \"second\", \"queued\"]\nparallel = 2"
        ),
        helper(
            "first",
            &[("CM_WAIT_FOR", "second.done"), ("CM_FAIL", "true")],
            ""
        ),
        helper("second", &[("CM_FAIL", "true")], ""),
        helper("queued", &[], "")
    );
    let output = run(&makefile, &dir);
    assert!(!output.status.success());
    assert!(!dir.path().join("queued.start").exists());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.find("Parallel dependency first failed").unwrap()
            < stderr.find("Parallel dependency second failed").unwrap(),
        "{stderr}"
    );
}

#[test]
fn dependency_ignore_errors_is_respected_in_its_fork() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "{}{}",
        helper("all", &[], "dependencies = [\"first\"]\nparallel = 1"),
        helper("first", &[("CM_FAIL", "true")], "ignore_errors = true")
    );
    success(&run(&makefile, &dir));
    assert!(dir.path().join("all.done").exists());
}

#[test]
fn foreign_dependencies_are_deduplicated_and_keep_their_own_flow() {
    for dependencies in [
        "dependencies = [\"group\", { name = \"foreign\", path = \"other\" }]",
        "dependencies = [{ name = \"foreign\", path = \"other\" }, \"group\", { name = \"foreign\", path = \"other\" }]",
    ] {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("other")).unwrap();
        let foreign = format!(
            "{}{}",
            helper(
                "foreign",
                &[("CM_RECORD", "true")],
                "dependencies = [\"foreign_dep\"]"
            ),
            helper("foreign_dep", &[("CM_RECORD", "true")], "")
        );
        fs::write(dir.path().join("other/Makefile.toml"), foreign).unwrap();
        let makefile = format!(
            "{}{}",
            helper("all", &[], dependencies),
            helper("group", &[], "dependencies = [{ name = \"foreign\", path = \"other\" }, { name = \"foreign\", path = \"other\" }]\nparallel = 2")
        );
        success(&run(&makefile, &dir));
        let record = read_record(&dir);
        for name in ["foreign", "foreign_dep"] {
            assert_eq!(
                record.lines().filter(|line| *line == name).count(),
                1,
                "{record}"
            );
        }
    }
}

#[test]
fn child_flows_preserve_hooks_private_disabled_alias_and_conditions() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
            "[config]\nbefore_each_task = \"before\"\nafter_each_task = \"after\"\n{}{}{}{}{}{}{}{}{}{}",
            helper("all", &[], "dependencies = [\"alias_task\", \"private_task\", \"disabled_task\", \"conditional\"]\nparallel = 2"),
            "\n[tasks.alias_task]\nalias = \"actual\"\n",
            helper("actual", &[("CM_RECORD", "true")], ""),
            helper("private_task", &[("CM_RECORD", "true")], "private = true"),
            helper("disabled_task", &[("CM_RECORD", "true")], "disabled = true"),
            helper("conditional", &[("CM_RECORD", "true")], "condition = { env_set = [\"CM_PARALLEL_MISSING_VAR\"] }"),
            helper("before", &[("CM_RECORD", "true")], ""),
            helper("after", &[("CM_RECORD", "true")], ""),
            helper("init", &[("CM_RECORD", "true")], ""),
            helper("end", &[("CM_RECORD", "true")], "")
        );
    success(&run(&makefile, &dir));
    let record = read_record(&dir);
    for name in [
        "init",
        "end",
        "before:all",
        "after:all",
        "before:alias_task",
        "after:alias_task",
        "private_task",
    ] {
        assert_eq!(
            record.lines().filter(|line| *line == name).count(),
            1,
            "{record}"
        );
    }
    for name in [
        "disabled_task",
        "conditional",
        "before:private_task",
        "after:private_task",
    ] {
        assert!(!record.lines().any(|line| line == name), "{record}");
    }
}

#[test]
fn skip_filter_is_inherited_by_children() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join("other")).unwrap();
    fs::write(
        dir.path().join("other/Makefile.toml"),
        helper("skip_me", &[], ""),
    )
    .unwrap();
    let makefile = format!(
        "{}{}{}",
        helper(
            "all",
            &[],
            "dependencies = [\"group\", { name = \"skip_me\", path = \"other\" }]\nparallel = 2"
        ),
        helper("group", &[], "dependencies = [\"skip_me\"]"),
        helper("skip_me", &[], "")
    );
    let output = run_with_args(&makefile, &dir, &["--skip-tasks", "^skip_me$"]);
    success(&output);
    assert!(!dir.path().join("skip_me.start").exists());
}

#[test]
fn nested_ignored_failure_reports_only_completed_tasks() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "{}{}{}{}",
        helper("all", &[], "dependencies = [\"group\", \"bad\", \"ok\"]"),
        helper(
            "group",
            &[],
            "dependencies = [\"bad\"]\nparallel = 1\nignore_errors = true"
        ),
        helper(
            "bad",
            &[("CM_RECORD", "true"), ("CM_FAIL_ONCE", "bad")],
            "dependencies = [\"ok\"]"
        ),
        helper("ok", &[("CM_RECORD", "true")], "")
    );
    success(&run(&makefile, &dir));
    let record = read_record(&dir);
    assert_eq!(
        record.lines().filter(|line| *line == "ok").count(),
        1,
        "{record}"
    );
    assert_eq!(
        record.lines().filter(|line| *line == "bad").count(),
        2,
        "{record}"
    );
}

#[test]
fn circular_parallel_dependencies_fail_without_recursing() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "{}{}",
        helper("all", &[], "dependencies = [\"branch\"]\nparallel = 1"),
        helper("branch", &[], "dependencies = [\"all\"]")
    );
    let output = run(&makefile, &dir);
    assert!(!output.status.success());
    assert!(!dir.path().join("all.start").exists());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Circular reference"),
        "{output:?}"
    );
}

#[test]
fn fork_observes_environment_changes_from_earlier_tasks() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "[env]\nPARALLEL_TEST_VAR = \"initial\"\n[tasks.change]\nscript = '''\n#!@duckscript\nset_env PARALLEL_TEST_VAR changed\n'''\n{}{}{}{}",
        helper("all", &[], "dependencies = [\"change\", \"group\"]"),
        helper("group", &[], "dependencies = [\"nested\"]\nparallel = 1"),
        helper("nested", &[], "dependencies = [\"check\"]\nparallel = 1"),
        helper("check", &[("CM_EXPECT_ENV", "changed")], "")
    );
    success(&run(&makefile, &dir));
}

#[test]
fn fork_observes_variables_unset_by_earlier_tasks() {
    let dir = TempDir::new().unwrap();
    let makefile = format!(
        "[env]\nPARALLEL_TEST_VAR = \"initial\"\n[tasks.remove]\nenv = {{ PARALLEL_TEST_VAR = {{ unset = true }} }}\nscript = '''\n#!@duckscript\necho removed\n'''\n{}{}{}",
        helper("all", &[], "dependencies = [\"remove\", \"group\"]"),
        helper("group", &[], "dependencies = [\"check\"]\nparallel = 1"),
        helper("check", &[("CM_EXPECT_UNSET", "true")], "")
    );
    success(&run(&makefile, &dir));
}

#[test]
fn assign_and_working_directory_stay_inside_their_forks() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join("other")).unwrap();
    let root = dir.path().to_str().unwrap();
    let other = dir.path().join("other");
    let other = other.to_str().unwrap();
    let makefile = format!(
        "{}{}{}",
        helper(
            "all",
            &[("CM_EXPECT_ASSIGN", "parent"), ("CM_EXPECT_CWD", root)],
            "dependencies = [\"first\", \"second\"]\nparallel = 2"
        ),
        helper(
            "first",
            &[("CM_EXPECT_CWD", other)],
            "cwd = \"other\"\nassign = \"ASSIGN_TEST_VALUE\""
        ),
        helper(
            "second",
            &[("CM_EXPECT_ASSIGN", "parent"), ("CM_EXPECT_CWD", root)],
            ""
        )
    );
    success(&run(&makefile, &dir));
}

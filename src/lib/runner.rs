//! # runner
//!
//! Runs the requested tasks.<br>
//! The flow is as follows:
//!
//! * Load env variables
//! * Create an execution plan based on the requested task and its dependencies
//! * Run all tasks defined in the execution plan
//!

#[cfg(test)]
#[path = "runner_test.rs"]
mod runner_test;

use indexmap::IndexMap;
use regex::Regex;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::SystemTime;

use crate::command;
use crate::condition;
use crate::environment;
use crate::error::CargoMakeError;
use crate::execution_plan::{get_normalized_task, ExecutionPlanBuilder};
use crate::functions;
use crate::installer;
use crate::logger;
use crate::plugin::runner::run_task as run_task_plugin;
use crate::profile;
use crate::proxy_task::create_proxy_task;
use crate::scriptengine;
use crate::time_summary;
use crate::types::{
    CliArgs, Config, DeprecationInfo, EnvInfo, EnvValue, ExecutionPlan, FlowInfo, FlowState,
    MaybeArray, ParallelEnvSnapshot, RunTaskInfo, RunTaskName, RunTaskOptions, RunTaskRoutingInfo,
    Step, Task, TaskHook, TaskIdentifier, TaskWatchOptions,
};

const PARALLEL_COMPLETED: &str = "CARGO_MAKE_INTERNAL_PARALLEL_COMPLETED";
const PARALLEL_JOURNAL: &str = "CARGO_MAKE_INTERNAL_PARALLEL_JOURNAL";
const PARALLEL_ANCESTORS: &str = "CARGO_MAKE_INTERNAL_PARALLEL_ANCESTORS";
const PARALLEL_ENV_KEYS: &str = "CARGO_MAKE_INTERNAL_PARALLEL_ENV_KEYS";

pub(crate) struct ParallelContext {
    completed: HashSet<String>,
    journal: PathBuf,
    ancestors: Vec<String>,
    environment: Vec<(String, Option<OsString>)>,
}

impl ParallelContext {
    pub(crate) fn restore_environment(&self) {
        for (key, value) in &self.environment {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

pub(crate) fn take_parallel_context() -> Result<Option<ParallelContext>, CargoMakeError> {
    let journal = std::env::var_os(PARALLEL_JOURNAL);
    let completed = std::env::var(PARALLEL_COMPLETED);
    let ancestors = std::env::var(PARALLEL_ANCESTORS);
    let env_keys = std::env::var(PARALLEL_ENV_KEYS);
    std::env::remove_var(PARALLEL_COMPLETED);
    std::env::remove_var(PARALLEL_ANCESTORS);
    std::env::remove_var(PARALLEL_JOURNAL);
    std::env::remove_var(PARALLEL_ENV_KEYS);
    let Some(journal) = journal else {
        return Ok(None);
    };
    let completed = completed
        .map_err(|error| CargoMakeError::InvalidConfig(format!("parallel state: {error}")))?;
    let ancestors = ancestors
        .map_err(|error| CargoMakeError::InvalidConfig(format!("parallel state: {error}")))?;
    let env_keys = env_keys
        .map_err(|error| CargoMakeError::InvalidConfig(format!("parallel state: {error}")))?;
    let env_keys: Vec<String> = serde_json::from_str(&env_keys)
        .map_err(|error| CargoMakeError::InvalidConfig(format!("parallel state: {error}")))?;
    if env_keys.iter().any(|key| {
        key.is_empty()
            || key.contains(['=', '\0'])
            || key.starts_with("CARGO_MAKE_INTERNAL_PARALLEL_")
    }) {
        return Err(CargoMakeError::InvalidConfig(
            "invalid parallel environment variable name".to_string(),
        ));
    }
    Ok(Some(ParallelContext {
        completed: serde_json::from_str(&completed)
            .map_err(|error| CargoMakeError::InvalidConfig(format!("parallel state: {error}")))?,
        journal: journal.into(),
        ancestors: serde_json::from_str(&ancestors)
            .map_err(|error| CargoMakeError::InvalidConfig(format!("parallel state: {error}")))?,
        environment: env_keys
            .into_iter()
            .map(|key| {
                let value = std::env::var_os(&key);
                (key, value)
            })
            .collect(),
    }))
}

struct CompletionJournal(PathBuf);

impl CompletionJournal {
    fn new() -> Result<Self, CargoMakeError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "cargo-make-parallel-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(mut file) => {
                    let journal = Self(path);
                    file.write_all(b"[]")?;
                    return Ok(journal);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn read(&self) -> Result<HashSet<String>, CargoMakeError> {
        let contents = fs::read(&self.0)?;
        serde_json::from_slice(&contents).map_err(|error| {
            CargoMakeError::InvalidConfig(format!("parallel completion journal: {error}"))
        })
    }
}

struct ParallelWorkerGuard {
    index: usize,
    sender: mpsc::Sender<(usize, std::io::Result<Output>)>,
    sent: bool,
}

struct ParallelResult {
    dependency: TaskIdentifier,
    journal: CompletionJournal,
    output: Option<std::io::Result<Output>>,
}

impl Drop for ParallelWorkerGuard {
    fn drop(&mut self) {
        if !self.sent {
            drop(self.sender.send((
                self.index,
                Err(std::io::Error::other("parallel dependency worker panicked")),
            )));
        }
    }
}

impl Drop for CompletionJournal {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0) {
            warn!("Unable to remove parallel completion journal: {}", error);
        }
    }
}

fn write_completion_journal(
    path: &Path,
    completed: &HashSet<String>,
) -> Result<(), CargoMakeError> {
    let data = serde_json::to_vec(completed).map_err(|error| {
        CargoMakeError::InvalidConfig(format!("parallel completion journal: {error}"))
    })?;
    fs::write(path, data)?;
    Ok(())
}

fn parallel_command(
    flow_info: &FlowInfo,
    dependency: &TaskIdentifier,
    completed: &HashSet<String>,
    ancestors: &[String],
    env_keys: &HashSet<String>,
    journal: &CompletionJournal,
) -> Result<Command, CargoMakeError> {
    let (makefile, cwd) = match &dependency.path {
        Some(path) => {
            let path = Path::new(path);
            if path.is_file() {
                (
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned()),
                    path.parent().map(Path::to_path_buf),
                )
            } else {
                (Some("Makefile.toml".to_string()), Some(path.to_path_buf()))
            }
        }
        None => (None, None),
    };
    let proxy = create_proxy_task(
        &dependency.name,
        true,
        dependency.path.is_none(),
        makefile,
        flow_info.cli_arguments.clone(),
    );
    let mut args = proxy.args.unwrap_or_default();
    args.insert(1, logger::get_log_output().name().to_string());
    args.insert(1, "--log-output".to_string());
    if dependency.path.is_none() {
        args.insert(1, "--no-workspace".to_string());
        if let Some(pattern) = &flow_info.skip_tasks_pattern {
            args.insert(1, pattern.as_str().to_string());
            args.insert(1, "--skip-tasks".to_string());
        }
    }
    let executable = std::env::current_exe()?;
    let executable_name = executable.file_stem().and_then(|name| name.to_str());
    let mut command = match executable_name {
        Some("cargo-make") => Command::new(executable),
        Some("makers") => {
            args.remove(0);
            Command::new(executable)
        }
        _ => Command::new(proxy.command.expect("proxy command")),
    };
    command.args(args).stdin(Stdio::inherit());
    if let Some(cwd) = cwd.filter(|path| !path.as_os_str().is_empty()) {
        command.current_dir(cwd);
    }
    command.env_clear().envs(std::env::vars_os());
    let initial = if dependency.path.is_none() {
        completed.clone()
    } else {
        HashSet::new()
    };
    command.env(
        PARALLEL_COMPLETED,
        serde_json::to_string(&initial)
            .map_err(|error| CargoMakeError::InvalidConfig(format!("parallel state: {error}")))?,
    );
    command.env(
        PARALLEL_ANCESTORS,
        serde_json::to_string(ancestors)
            .map_err(|error| CargoMakeError::InvalidConfig(format!("parallel state: {error}")))?,
    );
    command.env(
        PARALLEL_ENV_KEYS,
        serde_json::to_string(env_keys)
            .map_err(|error| CargoMakeError::InvalidConfig(format!("parallel state: {error}")))?,
    );
    command.env(PARALLEL_JOURNAL, &journal.0);
    Ok(command)
}

fn run_parallel_dependencies(
    flow_info: &FlowInfo,
    flow_state: &Rc<RefCell<FlowState>>,
    step: &Step,
    completed: &mut HashSet<String>,
    env_keys: &HashSet<String>,
) -> Result<(), CargoMakeError> {
    let Some(parallel) = step.config.parallel else {
        return Ok(());
    };
    let Some(dependencies) = &step.config.dependencies else {
        return Ok(());
    };
    let Some(limit) = parallel.concurrency(dependencies.len()) else {
        return Ok(());
    };
    let mut seen = HashSet::new();
    let mut pending = VecDeque::new();
    for dependency in dependencies {
        let identifier: TaskIdentifier = dependency.clone().into();
        let identity = identifier.to_string();
        let skipped = flow_info
            .skip_tasks_pattern
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(&identifier.name));
        if !skipped && !completed.contains(&identity) && seen.insert(identity) {
            pending.push_back(identifier);
        }
    }
    if pending.is_empty() {
        return Ok(());
    }

    let makefile = std::env::var("CARGO_MAKE_MAKEFILE_PATH").unwrap_or_default();
    let current = format!("{}:{}", makefile, step.name);
    let mut ancestors = flow_state.borrow().parallel_ancestors.clone();
    if ancestors.contains(&current) {
        return Err(CargoMakeError::CircularReference(step.name.clone()));
    }
    ancestors.push(current);

    let ignore_errors = step.config.should_ignore_errors();
    debug!(
        "Parallel dependencies of {}: limit {}, ignore errors {}",
        step.name, limit, ignore_errors
    );
    let mut prepared = VecDeque::new();
    for dependency in pending {
        let journal = CompletionJournal::new()?;
        let command = parallel_command(
            flow_info,
            &dependency,
            completed,
            &ancestors,
            env_keys,
            &journal,
        )?;
        prepared.push_back((dependency, journal, command));
    }
    let (sender, receiver) = mpsc::channel();
    let mut results: Vec<Option<ParallelResult>> = (0..prepared.len()).map(|_| None).collect();
    let mut running = 0;
    let mut next = 0;
    let mut failed = false;
    while running > 0 || (!prepared.is_empty() && (!failed || ignore_errors)) {
        while running < limit && !prepared.is_empty() && (!failed || ignore_errors) {
            let (dependency, journal, mut command) =
                prepared.pop_front().expect("pending dependency");
            let index = next;
            next += 1;
            results[index] = Some(ParallelResult {
                dependency,
                journal,
                output: None,
            });
            let sender = sender.clone();
            match thread::Builder::new().spawn(move || {
                let mut guard = ParallelWorkerGuard {
                    index,
                    sender,
                    sent: false,
                };
                let result = command.output();
                guard.sent = true;
                drop(guard.sender.send((index, result)));
            }) {
                Ok(_) => running += 1,
                Err(error) => {
                    failed = true;
                    results[index].as_mut().expect("started dependency").output = Some(Err(error));
                }
            }
        }
        if running == 0 {
            continue;
        }
        let mut event = receiver.recv().map_err(|error| {
            CargoMakeError::InvalidConfig(format!("parallel worker failed: {error}"))
        })?;
        loop {
            let (index, result) = event;
            running -= 1;
            if result
                .as_ref()
                .map_or(true, |output| !output.status.success())
            {
                failed = true;
            }
            results[index].as_mut().expect("started dependency").output = Some(result);
            match receiver.try_recv() {
                Ok(next_event) => event = next_event,
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
            }
        }
    }

    let mut failure = None;
    for result in results.into_iter().flatten() {
        let ParallelResult {
            dependency,
            journal,
            output,
        } = result;
        let result = output.expect("finished dependency");
        match result {
            Ok(output) => {
                std::io::stdout().write_all(&output.stdout)?;
                std::io::stdout().flush()?;
                std::io::stderr().write_all(&output.stderr)?;
                std::io::stderr().flush()?;
                if dependency.path.is_none() {
                    completed.extend(journal.read()?);
                }
                if output.status.success() {
                    completed.insert(dependency.to_string());
                } else {
                    warn!("Parallel dependency {} failed.", dependency);
                    if failure.is_none() {
                        failure = Some(CargoMakeError::ExitCodeError(
                            output.status.code().unwrap_or(-1),
                        ));
                    }
                }
            }
            Err(error) => {
                warn!(
                    "Unable to start parallel dependency {}: {}",
                    dependency, error
                );
                if failure.is_none() {
                    failure = Some(error.into());
                }
            }
        }
    }
    if !ignore_errors {
        if let Some(error) = failure {
            return Err(error);
        }
    }
    Ok(())
}

fn do_in_task_working_directory<F>(step: &Step, mut action: F) -> Result<(), CargoMakeError>
where
    F: FnMut() -> Result<bool, CargoMakeError>,
{
    let revert_directory = match step.config.cwd {
        Some(ref cwd) => {
            let expanded_cwd = environment::expand_value(cwd);

            if !expanded_cwd.is_empty() {
                let directory = envmnt::get_or("CARGO_MAKE_WORKING_DIRECTORY", "");

                environment::setup_cwd(Some(&expanded_cwd));

                directory
            } else {
                "".to_string()
            }
        }
        None => "".to_string(),
    };

    action()?;

    // revert to original cwd
    if step.config.cwd.is_some() {
        environment::setup_cwd(Some(&revert_directory));
    };
    Ok(())
}

pub(crate) fn validate_condition(
    flow_info: &FlowInfo,
    step: &Step,
) -> Result<bool, CargoMakeError> {
    let mut valid = true;

    let do_validate = || -> Result<bool, CargoMakeError> {
        valid = condition::validate_condition_for_step(flow_info, step)?;
        Ok(valid)
    };

    do_in_task_working_directory(step, do_validate)?;

    Ok(valid)
}

/// Sub task names, fork and parallel flags, and optional cleanup task name.
pub(crate) type SubTaskInfo = (Option<Vec<String>>, bool, bool, Option<String>);

pub(crate) fn get_sub_task_info_for_routing_info(
    flow_info: &FlowInfo,
    routing_info: &[RunTaskRoutingInfo],
) -> Result<SubTaskInfo, CargoMakeError> {
    let mut task_name = None;

    let mut fork = false;
    let mut parallel = false;
    let mut cleanup_task = None;
    for routing_step in routing_info {
        let invoke = condition::validate_conditions(
            flow_info,
            &routing_step.condition,
            &routing_step.condition_script,
            None,
            routing_step.condition_script_runner_args.clone(),
        )?;

        if invoke {
            let task_name_values = match routing_step.name.clone() {
                RunTaskName::Single(name) => vec![name],
                RunTaskName::Multiple(names) => names,
            };
            task_name = Some(task_name_values);
            fork = routing_step.fork.unwrap_or(false);
            parallel = routing_step.parallel.unwrap_or(false);
            cleanup_task = routing_step.cleanup_task.clone();
            break;
        }
    }

    Ok((task_name, fork, parallel, cleanup_task))
}

fn create_fork_step(flow_info: &FlowInfo) -> Step {
    let fork_task = create_proxy_task(
        &flow_info.task,
        true,
        true,
        None,
        flow_info.cli_arguments.clone(),
    );

    Step {
        name: "cargo_make_run_fork".to_string(),
        config: fork_task,
    }
}

fn run_cleanup_task(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    task: &str,
) -> Result<(), CargoMakeError> {
    match flow_info.config.tasks.get(task) {
        Some(cleanup_task_info) => run_task(
            flow_info,
            flow_state,
            &Step {
                name: task.to_string(),
                config: cleanup_task_info.clone(),
            },
        ),
        None => Err(CargoMakeError::NotFound(format!(
            "Cleanup task: {} not found.",
            task
        ))),
    }
}

fn run_forked_task(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    cleanup_task: &Option<String>,
) -> Result<(), CargoMakeError> {
    // run task as a sub process
    let step = create_fork_step(flow_info);

    match cleanup_task {
        Some(cleanup_task_name) => {
            // run the forked task (forked tasks only run a command + args)
            let exit_code =
                command::run_command(&step.config.command.unwrap(), &step.config.args, false)?;

            if exit_code != 0 {
                run_cleanup_task(flow_info, flow_state, cleanup_task_name)?;
                command::validate_exit_code(exit_code)
            } else {
                Ok(())
            }
        }
        None => run_task(flow_info, flow_state, &step),
    }
}

/// runs a sub task and returns true/false based if a sub task was actually invoked
fn run_sub_task_and_report(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    sub_task: &RunTaskInfo,
) -> Result<bool, CargoMakeError> {
    let (task_names, fork, parallel, cleanup_task) = match sub_task {
        RunTaskInfo::Name(ref name) => (Some(vec![name.to_string()]), false, false, None),
        RunTaskInfo::Details(ref details) => {
            let task_name_values = match details.name.clone() {
                RunTaskName::Single(name) => vec![name],
                RunTaskName::Multiple(names) => names,
            };
            (
                Some(task_name_values),
                details.fork.unwrap_or(false),
                details.parallel.unwrap_or(false),
                details.cleanup_task.clone(),
            )
        }
        RunTaskInfo::Routing(ref routing_info) => {
            get_sub_task_info_for_routing_info(flow_info, routing_info)?
        }
    };

    if let Some(names) = task_names {
        let mut threads = vec![];

        // clean up task only supported for forked tasks
        if !fork && cleanup_task.is_some() {
            error!("Invalid task, cannot use cleanup_task without fork.");
        }

        for name in names {
            let task_run_fn = move |flow_info: &FlowInfo,
                                    flow_state: Rc<RefCell<FlowState>>,
                                    fork: bool,
                                    cleanup_task: &Option<String>|
                  -> Result<(), CargoMakeError> {
                let mut sub_flow_info = flow_info.clone();
                sub_flow_info.task = name;

                if fork {
                    run_forked_task(&sub_flow_info, flow_state, cleanup_task)
                } else {
                    run_flow(&sub_flow_info, flow_state, true)
                }
            };

            if parallel {
                let run_flow_info = flow_info.clone();
                // we do not support merging changes back to parent
                let cloned_flow_state = flow_state.borrow().clone();
                let cloned_cleanup_task = cleanup_task.clone();
                threads.push(thread::spawn(move || -> Result<(), CargoMakeError> {
                    task_run_fn(
                        &run_flow_info,
                        Rc::new(RefCell::new(cloned_flow_state)),
                        fork,
                        &cloned_cleanup_task,
                    )
                }));
            } else {
                task_run_fn(flow_info, flow_state.clone(), fork, &cleanup_task)?;
            }
        }

        if !threads.is_empty() {
            for task_thread in threads {
                task_thread.join().unwrap()?;
            }
        }

        if let Some(cleanup_task_name) = cleanup_task {
            run_cleanup_task(flow_info, flow_state, &cleanup_task_name)?;
        }

        Ok(true)
    } else {
        Ok(false)
    }
}

fn run_sub_task(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    sub_task: &RunTaskInfo,
) -> Result<bool, CargoMakeError> {
    run_sub_task_and_report(flow_info, flow_state, sub_task)
}

fn create_watch_task_name(task: &str) -> String {
    let mut watch_task_name = "".to_string();
    watch_task_name.push_str(task);
    watch_task_name.push_str("-watch");

    watch_task_name
}

fn create_watch_step(task: &str, options: Option<TaskWatchOptions>, flow_info: &FlowInfo) -> Step {
    let watch_task = create_watch_task(task, options, flow_info);

    let watch_task_name = create_watch_task_name(task);

    Step {
        name: watch_task_name,
        config: watch_task,
    }
}

fn watch_task(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    task: &str,
    options: Option<TaskWatchOptions>,
) -> Result<(), CargoMakeError> {
    let step = create_watch_step(task, options, flow_info);

    run_task(flow_info, flow_state, &step)
}

fn is_watch_enabled() -> bool {
    !envmnt::is_or("CARGO_MAKE_DISABLE_WATCH", false)
}

fn should_watch(task: &Task) -> bool {
    match task.watch {
        Some(ref watch_value) => match watch_value {
            TaskWatchOptions::Boolean(watch_bool) => {
                if *watch_bool {
                    is_watch_enabled()
                } else {
                    false
                }
            }
            TaskWatchOptions::Options(_) => is_watch_enabled(),
        },
        None => false,
    }
}

fn matrix_env_name(key: &str) -> Result<String, CargoMakeError> {
    let mut name = String::from("CARGO_MAKE_MATRIX_");
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() {
            name.push(ch.to_ascii_uppercase());
        } else if ch == '_' || ch == '-' {
            name.push('_');
        } else {
            return Err(CargoMakeError::InvalidConfig(format!(
                "invalid matrix key: {}",
                key
            )));
        }
    }
    if name == "CARGO_MAKE_MATRIX_" {
        return Err(CargoMakeError::InvalidConfig(
            "matrix key must not be empty".to_string(),
        ));
    }
    Ok(name)
}

fn expand_matrix(
    matrix: &IndexMap<String, Vec<String>>,
) -> Result<Vec<Vec<(String, String)>>, CargoMakeError> {
    if matrix.is_empty() {
        return Err(CargoMakeError::InvalidConfig(
            "matrix must define at least one axis".to_string(),
        ));
    }
    let mut combinations: Vec<Vec<(String, String)>> = vec![Vec::new()];
    for (key, values) in matrix {
        if values.is_empty() {
            return Err(CargoMakeError::InvalidConfig(format!(
                "matrix axis {} must define at least one value",
                key
            )));
        }
        let env_name = matrix_env_name(key)?;
        let mut next = Vec::new();
        for combination in &combinations {
            for value in values {
                let mut expanded = combination.clone();
                expanded.push((env_name.clone(), value.clone()));
                next.push(expanded);
            }
        }
        combinations = next;
    }
    Ok(combinations)
}

pub(crate) fn run_task(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    step: &Step,
) -> Result<(), CargoMakeError> {
    let options = RunTaskOptions {
        plugins_enabled: true,
    };

    run_task_with_options(flow_info, flow_state, step, &options)
}

fn validate_assign_name(name: &str) -> Result<(), CargoMakeError> {
    let mut chars = name.chars();
    let valid = match chars.next() {
        Some(first) => {
            (first.is_ascii_alphabetic() || first == '_')
                && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        }
        None => false,
    };
    if valid {
        Ok(())
    } else {
        Err(CargoMakeError::InvalidConfig(format!(
            "invalid assign env var name: {}",
            name
        )))
    }
}

pub(crate) fn run_task_with_options(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    step: &Step,
    options: &RunTaskOptions,
) -> Result<(), CargoMakeError> {
    match &step.config.assign {
        Some(assign_name) => {
            validate_assign_name(assign_name)?;
            command::begin_output_capture();
            let result = run_task_with_options_inner(flow_info, flow_state, step, options);
            let captured = command::end_output_capture();
            if result.is_ok() {
                envmnt::set(assign_name, captured.trim_end_matches(['\r', '\n']));
            }
            result
        }
        None => run_task_with_options_inner(flow_info, flow_state, step, options),
    }
}

fn run_task_with_options_inner(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    step: &Step,
    options: &RunTaskOptions,
) -> Result<(), CargoMakeError> {
    if let Some(matrix) = &step.config.matrix {
        let combinations = expand_matrix(matrix)?;
        let mut previous: Vec<(String, Option<std::ffi::OsString>)> = Vec::new();
        for (env_name, _) in &combinations[0] {
            previous.push((env_name.clone(), std::env::var_os(env_name)));
        }
        let mut result = Ok(());
        for combination in &combinations {
            for (env_name, value) in combination {
                envmnt::set(env_name, value);
            }
            let mut matrix_step = step.clone();
            matrix_step.config.matrix = None;
            result = run_task_with_options(flow_info, flow_state.clone(), &matrix_step, options);
            if result.is_err() {
                break;
            }
        }
        for (env_name, value) in previous {
            match value {
                Some(value) => std::env::set_var(&env_name, value),
                None => envmnt::remove(&env_name),
            }
        }
        return result;
    }

    let start_time = SystemTime::now();

    // if a plugin is handling the task execution flow
    if run_task_plugin(flow_info, flow_state.clone(), step, options) {
        time_summary::add(
            &mut flow_state.borrow_mut().time_summary,
            &step.name,
            start_time,
        );
        return Ok(());
    }

    if step.config.is_actionable() {
        if let Some(ref env) = step.config.env {
            environment::set_current_task_meta_info_env(env.clone())
        };
        envmnt::set("CARGO_MAKE_CURRENT_TASK_NAME", &step.name);

        if validate_condition(
            flow_info,
            &environment::expand_condition_script_runner_arguments(step),
        )? {
            if logger::should_reduce_output(flow_info) && step.config.script.is_none() {
                debug!("Running Task: {}", step.name);
            } else {
                info!("Running Task: {}", step.name);
            }

            if !step.config.is_valid() {
                error!(
                    "Invalid task: {}, contains multiple actions.\n{:#?}",
                    step.name, step.config
                );
            }

            let deprecated_info = step.config.deprecated.clone();
            if let Some(deprecated) = deprecated_info {
                match deprecated {
                    DeprecationInfo::Boolean(value) => {
                        if value {
                            warn!("Task: {} is deprecated.", step.name);
                        }
                    }
                    DeprecationInfo::Message(ref message) => {
                        warn!("Task: {} is deprecated - {}", step.name, message);
                    }
                }
            };

            //get profile
            let profile_name = profile::get();

            if let Some(ref env_files) = step.config.env_files {
                environment::set_env_files(env_files.clone())
            };
            if let Some(ref env) = step.config.env {
                environment::set_env(env.clone())
            };

            //make sure profile env is not overwritten
            profile::set(&profile_name);

            // modify step using env and functions
            let mut updated_step = functions::run(step)?;
            updated_step = environment::expand_env(&updated_step);

            let watch = should_watch(&step.config);

            if watch {
                watch_task(flow_info, flow_state, &step.name, step.config.watch.clone())?;
            } else {
                do_in_task_working_directory(step, || -> Result<bool, CargoMakeError> {
                    installer::install(&updated_step.config, flow_info, flow_state.clone())?;
                    Ok(true)
                })?;

                match step.config.run_task {
                    Some(ref sub_task) => {
                        time_summary::add(
                            &mut flow_state.borrow_mut().time_summary,
                            &step.name,
                            start_time,
                        );

                        run_sub_task(flow_info, flow_state, sub_task)?;
                    }
                    None => {
                        do_in_task_working_directory(step, || -> Result<bool, CargoMakeError> {
                            // run script
                            let script_runner_done = scriptengine::invoke(
                                &updated_step.config,
                                flow_info,
                                flow_state.clone(),
                            )?;

                            // run command
                            if !script_runner_done {
                                command::run(&updated_step)?;
                            };
                            Ok(true)
                        })?;

                        time_summary::add(
                            &mut flow_state.borrow_mut().time_summary,
                            &step.name,
                            start_time,
                        );
                    }
                };
            }
        } else {
            let fail_message = match step.config.condition {
                Some(ref condition) => match condition.fail_message {
                    Some(ref value) => value.to_string(),
                    None => "".to_string(),
                },
                None => "".to_string(),
            };

            if logger::should_reduce_output(flow_info) && !step.config.is_actionable() {
                debug!("Skipping Task: {} {}", step.name, fail_message);
            } else {
                info!("Skipping Task: {} {}", step.name, fail_message);
            }
        }
    } else {
        debug!("Ignoring Empty Task: {}", step.name);
    }

    Ok(())
}

fn resolve_hook(task_hook: &Option<TaskHook>, global_hook: &Option<String>) -> Option<String> {
    match task_hook {
        Some(hook) => hook.resolve(global_hook),
        None => global_hook.clone(),
    }
}

fn is_hook_excluded(
    flow_info: &FlowInfo,
    step: &Step,
    before_hook: &Option<String>,
    after_hook: &Option<String>,
) -> bool {
    if step.config.private.unwrap_or(false) || step.config.disabled.unwrap_or(false) {
        return true;
    }

    // hooks themselves (including any sub flow they trigger) are not wrapped
    if envmnt::is_equal("CARGO_MAKE_IN_TASK_HOOK", "true") {
        return true;
    }

    let config = &flow_info.config.config;
    let excluded_names = [
        &config.init_task,
        &config.end_task,
        &config.on_error_task,
        &config.before_each_task,
        &config.after_each_task,
        before_hook,
        after_hook,
    ];

    excluded_names
        .iter()
        .any(|name| name.as_deref() == Some(step.name.as_str()))
}

fn run_hook(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    hook_name: &str,
    caller: &str,
) -> Result<(), CargoMakeError> {
    let config = get_normalized_task(&flow_info.config, hook_name, true)?;
    let step = Step {
        name: hook_name.to_string(),
        config,
    };

    let previous_caller = std::env::var("CARGO_MAKE_HOOK_CALLER").ok();
    let previous_in_hook = std::env::var("CARGO_MAKE_IN_TASK_HOOK").ok();
    envmnt::set("CARGO_MAKE_HOOK_CALLER", caller);
    envmnt::set("CARGO_MAKE_IN_TASK_HOOK", "true");

    let result = run_task(flow_info, flow_state, &step);

    match previous_caller {
        Some(value) => envmnt::set("CARGO_MAKE_HOOK_CALLER", &value),
        None => std::env::remove_var("CARGO_MAKE_HOOK_CALLER"),
    }
    match previous_in_hook {
        Some(value) => envmnt::set("CARGO_MAKE_IN_TASK_HOOK", &value),
        None => std::env::remove_var("CARGO_MAKE_IN_TASK_HOOK"),
    }

    result
}

fn run_task_flow(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    execution_plan: &ExecutionPlan,
    identities: &[Option<String>],
) -> Result<(), CargoMakeError> {
    let (mut completed, journal) = {
        let mut state = flow_state.borrow_mut();
        (
            state.parallel_initial_completed.take().unwrap_or_default(),
            state.parallel_journal.take(),
        )
    };
    let mut parallel_completed = completed.clone();
    let baseline = {
        let mut state = flow_state.borrow_mut();
        state
            .parallel_env_baseline
            .get_or_insert_with(|| ParallelEnvSnapshot(std::env::vars_os().collect()))
            .0
            .clone()
    };
    let mut env_keys = flow_state.borrow().parallel_env_keys.clone();
    for (step, identity) in execution_plan.steps.iter().zip(identities) {
        if identity
            .as_ref()
            .is_some_and(|name| parallel_completed.contains(name))
        {
            continue;
        }
        if identity.is_some() {
            if step
                .config
                .parallel
                .and_then(|value| value.concurrency(1))
                .is_some()
                && step
                    .config
                    .dependencies
                    .as_ref()
                    .is_some_and(|dependencies| !dependencies.is_empty())
            {
                if let Some(dependencies) = &step.config.dependencies {
                    for dependency in dependencies {
                        let identity = TaskIdentifier::from(dependency.clone()).to_string();
                        if completed.contains(&identity) {
                            parallel_completed.insert(identity);
                        }
                    }
                }
                let current: HashMap<OsString, OsString> = std::env::vars_os().collect();
                for key in baseline.keys().chain(current.keys()) {
                    if baseline.get(key) != current.get(key) {
                        let name = key.to_str().ok_or_else(|| CargoMakeError::InvalidConfig(
                            "cannot propagate a changed environment variable with a non-Unicode name".to_string()
                        ))?;
                        if !name.starts_with("CARGO_MAKE_CURRENT_TASK_")
                            && !matches!(
                                name,
                                "CARGO_MAKE_WORKING_DIRECTORY"
                                    | "CARGO_MAKE_TASK"
                                    | "CARGO_MAKE_TASK_ARGS"
                                    | "CARGO_MAKE_COMMAND"
                                    | "CARGO_MAKE_MAKEFILE_PATH"
                            )
                        {
                            env_keys.insert(name.to_string());
                        }
                    }
                }
            }
            let previous = completed.clone();
            let dependencies_result =
                run_parallel_dependencies(flow_info, &flow_state, step, &mut completed, &env_keys);
            parallel_completed.extend(completed.difference(&previous).cloned());
            if let Some(path) = &journal {
                write_completion_journal(path, &completed)?;
            }
            dependencies_result?;
        }

        let config = &flow_info.config.config;
        let before_hook = resolve_hook(&step.config.before_each_task, &config.before_each_task);
        let after_hook = resolve_hook(&step.config.after_each_task, &config.after_each_task);

        if (before_hook.is_none() && after_hook.is_none())
            || is_hook_excluded(flow_info, step, &before_hook, &after_hook)
        {
            run_task(flow_info, flow_state.clone(), step)?;
            if let Some(identity) = identity {
                completed.insert(identity.clone());
                if let Some(path) = &journal {
                    write_completion_journal(path, &completed)?;
                }
            }
            continue;
        }

        let mut result = match &before_hook {
            Some(hook_name) => run_hook(flow_info, flow_state.clone(), hook_name, &step.name),
            None => Ok(()),
        };

        if result.is_ok() {
            result = run_task(flow_info, flow_state.clone(), step);
        }

        // the after hook always runs (also on failure, to close the
        // section opened by the before hook), but the original
        // error is preserved
        if let Some(hook_name) = &after_hook {
            let after_result = run_hook(flow_info, flow_state.clone(), hook_name, &step.name);
            if result.is_ok() {
                result = after_result;
            }
        }

        result?;
        if let Some(identity) = identity {
            completed.insert(identity.clone());
            if let Some(path) = &journal {
                write_completion_journal(path, &completed)?;
            }
        }
    }

    Ok(())
}

fn create_watch_task(task: &str, options: Option<TaskWatchOptions>, flow_info: &FlowInfo) -> Task {
    let mut task_config =
        create_proxy_task(task, true, true, None, flow_info.cli_arguments.clone());

    let mut env_map = task_config.env.unwrap_or_default();
    env_map.insert(
        "CARGO_MAKE_DISABLE_WATCH".to_string(),
        EnvValue::Value("true".to_string()),
    );
    task_config.env = Some(env_map);

    let make_args = task_config.args.unwrap();
    let mut make_command = String::new();
    for make_arg in make_args {
        if make_arg.contains(" ") {
            make_command.push('"');
            make_command.push_str(&make_arg);
            make_command.push('"');
        } else {
            make_command.push_str(&make_arg);
        }

        make_command.push(' ');
    }
    make_command = make_command.trim().to_string();

    let mut watch_args = vec!["watch".to_string()];

    match options {
        Some(TaskWatchOptions::Options(watch_options)) => {
            let watch_version = match watch_options.version {
                Some(value) => value.to_string(),
                _ => "8.4.1".to_string(), // current version
            };
            task_config.install_crate_args = Some(vec!["--version".to_string(), watch_version]);

            match watch_options.why {
                Some(option_value) => {
                    if option_value {
                        watch_args.push("--why".to_string());
                    } else {
                        watch_args.push("-q".to_string());
                    }
                }
                None => watch_args.push("-q".to_string()),
            }

            if let Some(option_value) = watch_options.postpone {
                if option_value {
                    watch_args.push("--postpone".to_string());
                }
            }

            match watch_options.ignore_pattern {
                Some(MaybeArray::Single(value)) => {
                    watch_args.extend_from_slice(&["-i".to_string(), value])
                }
                Some(MaybeArray::Multiple(values)) => watch_args.extend(
                    values
                        .iter()
                        .flat_map(|value| ["-i".to_string(), value.to_string()])
                        .collect::<Vec<String>>(),
                ),
                _ => (),
            };

            if let Some(option_value) = watch_options.no_git_ignore {
                if option_value {
                    watch_args.push("--no-gitignore".to_string());
                }
            }

            if let Some(paths) = watch_options.watch {
                for watch_path in paths {
                    watch_args.extend_from_slice(&["-w".to_string(), watch_path])
                }
            };
        }
        _ => watch_args.push("-q".to_string()),
    }

    watch_args.extend_from_slice(&["-x".to_string(), make_command.to_string()]);

    task_config.args = Some(watch_args);

    task_config
}

pub(crate) fn run_flow(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    sub_flow: bool,
) -> Result<(), CargoMakeError> {
    let allow_private = sub_flow || flow_info.allow_private;

    let initial_completed = flow_state.borrow().parallel_initial_completed.clone();
    let (execution_plan, identities) = ExecutionPlanBuilder {
        crate_info: Some(&flow_info.env_info.crate_info),
        disable_workspace: flow_info.disable_workspace,
        allow_private,
        sub_flow,
        skip_tasks_pattern: flow_info.skip_tasks_pattern.as_ref(),
        skip_init_end_tasks: flow_info.skip_init_end_tasks,
        completed: initial_completed.as_ref(),
        ..ExecutionPlanBuilder::new(&flow_info.config, &flow_info.task)
    }
    .build_with_identities()?;
    debug!("Created execution plan: {:#?}", execution_plan);

    run_task_flow(flow_info, flow_state, &execution_plan, &identities)?;

    Ok(())
}

fn run_protected_flow(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
) -> Result<(), CargoMakeError> {
    let proxy_task = create_proxy_task(
        &flow_info.task,
        flow_info.allow_private,
        flow_info.skip_init_end_tasks,
        None,
        flow_info.cli_arguments.clone(),
    );

    let exit_code = command::run_command(&proxy_task.command.unwrap(), &proxy_task.args, false)?;

    if exit_code != 0 {
        if let Some(ref on_error_task) = flow_info.config.config.on_error_task {
            let mut error_flow_info = flow_info.clone();
            error_flow_info.disable_on_error = true;
            error_flow_info.task = on_error_task.clone();

            run_flow(&error_flow_info, flow_state, false)?;
        };

        error!("Task error detected, exit code: {}", exit_code);
    }
    Ok(())
}

/// Runs the requested tasks.<br>
/// The flow is as follows:
///
/// * Create an execution plan based on the requested task and its dependencies
/// * Run all tasks defined in the execution plan
pub fn run(
    config: Config,
    task: &str,
    env_info: EnvInfo,
    cli_args: &CliArgs,
    start_time: SystemTime,
    time_summary_vec: Vec<(String, u128)>,
) -> Result<(), CargoMakeError> {
    run_with_parallel(
        config,
        task,
        env_info,
        cli_args,
        start_time,
        time_summary_vec,
        None,
    )
}

pub(crate) fn run_with_parallel(
    config: Config,
    task: &str,
    env_info: EnvInfo,
    cli_args: &CliArgs,
    start_time: SystemTime,
    time_summary_vec: Vec<(String, u128)>,
    parallel_context: Option<ParallelContext>,
) -> Result<(), CargoMakeError> {
    time_summary::init(&config, cli_args);

    let skip_tasks_pattern = match cli_args.skip_tasks_pattern {
        Some(ref pattern) => match Regex::new(pattern) {
            Ok(reg) => Some(reg),
            Err(_) => {
                warn!("Invalid skip tasks pattern provided: {}", pattern);
                None
            }
        },
        None => None,
    };

    let flow_info = FlowInfo {
        config,
        task: task.to_string(),
        env_info,
        disable_workspace: cli_args.disable_workspace,
        disable_on_error: cli_args.disable_on_error,
        allow_private: cli_args.allow_private,
        skip_init_end_tasks: cli_args.skip_init_end_tasks,
        skip_tasks_pattern,
        cli_arguments: cli_args.arguments.clone(),
    };
    let mut flow_state = FlowState::new();
    flow_state.time_summary = time_summary_vec;
    if let Some(context) = parallel_context {
        flow_state.parallel_initial_completed = Some(context.completed);
        flow_state.parallel_ancestors = context.ancestors;
        flow_state.parallel_journal = Some(context.journal);
        flow_state.parallel_env_keys = context
            .environment
            .into_iter()
            .map(|(key, _)| key)
            .collect();
    }

    let flow_state_rc = Rc::new(RefCell::new(flow_state));

    if flow_info.disable_on_error || flow_info.config.config.on_error_task.is_none() {
        run_flow(&flow_info, flow_state_rc.clone(), false)?;
    } else {
        run_protected_flow(&flow_info, flow_state_rc.clone())?;
    }

    let time_string = match start_time.elapsed() {
        Ok(elapsed) => {
            let time_millies = elapsed.as_millis() as f64 / 1000.0;
            format!(" in {:.2} seconds", time_millies)
        }
        _ => "".to_string(),
    };

    time_summary::print(&flow_state_rc.borrow().time_summary);

    info!("Build Done{}.", time_string);

    Ok(())
}

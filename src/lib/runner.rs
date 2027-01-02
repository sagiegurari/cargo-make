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
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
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
    MatrixParallel, MaybeArray, RunTaskInfo, RunTaskName, RunTaskOptions, RunTaskRoutingInfo, Step,
    Task, TaskHook, TaskWatchOptions,
};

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
    let step = create_fork_step(flow_info);
    let options = RunTaskOptions {
        plugins_enabled: true,
        command_override: None,
    };
    run_forked_step(flow_info, flow_state, cleanup_task, &step, &options)
}

fn run_forked_step(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    cleanup_task: &Option<String>,
    step: &Step,
    options: &RunTaskOptions,
) -> Result<(), CargoMakeError> {
    match cleanup_task {
        Some(cleanup_task_name) => {
            // run the forked task (forked tasks only run a command + args)
            let command_string =
                step.config.command.as_deref().ok_or_else(|| {
                    CargoMakeError::InvalidConfig("missing fork command".to_string())
                })?;
            let program = options
                .command_override
                .as_deref()
                .unwrap_or_else(|| std::ffi::OsStr::new(command_string));
            let exit_code = command::run_command_for_program(program, &step.config.args, false)?;

            if exit_code != 0 {
                run_cleanup_task(flow_info, flow_state, cleanup_task_name)?;
                command::validate_exit_code(exit_code)
            } else {
                Ok(())
            }
        }
        None => run_task_with_options(flow_info, flow_state, step, options),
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

#[derive(Serialize, Deserialize)]
struct MatrixChild {
    config: Config,
    task: String,
    env_info: EnvInfo,
    disable_workspace: bool,
    disable_on_error: bool,
    allow_private: bool,
    skip_init_end_tasks: bool,
    skip_tasks_pattern: Option<String>,
    cli_arguments: Option<Vec<String>>,
    flow_state: FlowState,
    plugins_enabled: bool,
    step: Step,
    previous_child_config: Option<std::ffi::OsString>,
    log_level: String,
    color: bool,
}

const MATRIX_CHILD_CONFIG_ENV: &str = "CARGO_MAKE_INTERNAL_MATRIX_CONFIG";

struct MatrixChildFile(PathBuf);

impl Drop for MatrixChildFile {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.0) {
            error!("Unable to remove matrix child configuration: {}", error);
        }
    }
}

fn matrix_child_file(child: &MatrixChild) -> Result<MatrixChildFile, CargoMakeError> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    loop {
        let path = std::env::temp_dir().join(format!(
            "cargo-make-matrix-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };
        let guard = MatrixChildFile(path);
        serde_json::to_writer(&mut file, child)
            .map_err(|error| CargoMakeError::InvalidConfig(format!("matrix child: {}", error)))?;
        file.flush()?;
        return Ok(guard);
    }
}

fn read_matrix_child(path: &std::path::Path) -> Result<MatrixChild, CargoMakeError> {
    let file = std::fs::File::open(path)?;
    serde_json::from_reader(file)
        .map_err(|error| CargoMakeError::InvalidConfig(format!("matrix child: {}", error)))
}

fn matrix_child_flow(child: &MatrixChild) -> Result<FlowInfo, CargoMakeError> {
    logger::init(&logger::LoggerOptions {
        name: "cargo-make".to_string(),
        level: child.log_level.clone(),
        color: child.color,
    });
    let skip_tasks_pattern = child
        .skip_tasks_pattern
        .as_ref()
        .map(|pattern| Regex::new(pattern))
        .transpose()
        .map_err(|error| CargoMakeError::InvalidConfig(error.to_string()))?;
    Ok(FlowInfo {
        config: child.config.clone(),
        task: child.task.clone(),
        env_info: child.env_info.clone(),
        disable_workspace: child.disable_workspace,
        disable_on_error: child.disable_on_error,
        allow_private: child.allow_private,
        skip_init_end_tasks: child.skip_init_end_tasks,
        skip_tasks_pattern,
        cli_arguments: child.cli_arguments.clone(),
    })
}

pub(crate) fn run_matrix_child(path: &std::path::Path) -> Result<(), CargoMakeError> {
    let child = read_matrix_child(path)?;
    let flow_info = matrix_child_flow(&child)?;
    let mut fork_step = create_fork_step(&flow_info);
    let args =
        fork_step.config.args.as_mut().ok_or_else(|| {
            CargoMakeError::InvalidConfig("missing fork proxy arguments".to_string())
        })?;
    args.insert(0, "--cargo-make-internal-matrix-body".to_string());
    std::env::set_var(MATRIX_CHILD_CONFIG_ENV, path);
    run_forked_step(
        &flow_info,
        Rc::new(RefCell::new(FlowState::new())),
        &None,
        &fork_step,
        &RunTaskOptions {
            plugins_enabled: false,
            command_override: Some(std::env::current_exe()?.into_os_string()),
        },
    )
}

pub(crate) fn run_matrix_body() -> Result<(), CargoMakeError> {
    let path = std::env::var_os(MATRIX_CHILD_CONFIG_ENV).ok_or_else(|| {
        CargoMakeError::InvalidConfig("missing matrix child configuration".to_string())
    })?;
    let child = read_matrix_child(std::path::Path::new(&path))?;
    match &child.previous_child_config {
        Some(value) => std::env::set_var(MATRIX_CHILD_CONFIG_ENV, value),
        None => std::env::remove_var(MATRIX_CHILD_CONFIG_ENV),
    }
    let flow_info = matrix_child_flow(&child)?;
    run_task_with_options(
        &flow_info,
        Rc::new(RefCell::new(child.flow_state)),
        &child.step,
        &RunTaskOptions {
            plugins_enabled: child.plugins_enabled,
            command_override: None,
        },
    )
}

fn parallel_matrix_concurrency(
    parallel: MatrixParallel,
    available: usize,
    combinations: usize,
) -> usize {
    let limit = match parallel {
        MatrixParallel::Boolean(true) => available.max(1),
        MatrixParallel::Boolean(false) => unreachable!("sequential matrix cannot be forked"),
        MatrixParallel::Limit(limit) => limit,
    };
    limit.min(combinations)
}

fn run_parallel_matrix(
    flow_info: &FlowInfo,
    flow_state: &FlowState,
    step: &Step,
    combinations: &[Vec<(String, String)>],
    options: &RunTaskOptions,
) -> Result<(), CargoMakeError> {
    let mut child_step = step.clone();
    child_step.config.matrix = None;
    child_step.config.parallel = None;
    let child = MatrixChild {
        config: flow_info.config.clone(),
        task: flow_info.task.clone(),
        env_info: flow_info.env_info.clone(),
        disable_workspace: flow_info.disable_workspace,
        disable_on_error: flow_info.disable_on_error,
        allow_private: flow_info.allow_private,
        skip_init_end_tasks: flow_info.skip_init_end_tasks,
        skip_tasks_pattern: flow_info
            .skip_tasks_pattern
            .as_ref()
            .map(ToString::to_string),
        cli_arguments: flow_info.cli_arguments.clone(),
        flow_state: flow_state.clone(),
        plugins_enabled: options.plugins_enabled,
        step: child_step,
        previous_child_config: std::env::var_os(MATRIX_CHILD_CONFIG_ENV),
        log_level: logger::get_log_level(),
        color: !envmnt::is("CARGO_MAKE_DISABLE_COLOR"),
    };
    let file = matrix_child_file(&child)?;
    let executable = std::env::current_exe()?;
    let concurrency = parallel_matrix_concurrency(
        step.config.parallel.expect("parallel matrix setting"),
        thread::available_parallelism().map_or(1, |count| count.get()),
        combinations.len(),
    );
    let ignore_errors = step.config.ignore_errors.unwrap_or(false);
    type WorkerResult = Option<std::io::Result<Output>>;
    let (sender, receiver) = mpsc::channel::<(usize, usize, WorkerResult)>();
    let failed = Arc::new(Mutex::new(false));
    let mut next = 0;
    let mut running = 0;
    let mut replay = 0;
    let mut stopped = false;
    let mut results: Vec<Option<WorkerResult>> = (0..combinations.len()).map(|_| None).collect();
    let mut first_error = None;

    thread::scope(|scope| {
        let mut workers = Vec::new();
        for worker in 0..concurrency {
            let (work_sender, work_receiver) = mpsc::channel::<usize>();
            workers.push(work_sender);
            let sender = sender.clone();
            let executable = &executable;
            let path = &file.0;
            let failed = Arc::clone(&failed);
            scope.spawn(move || {
                while let Ok(index) = work_receiver.recv() {
                    let process = {
                        let stopped = failed.lock().expect("matrix scheduler lock poisoned");
                        if *stopped {
                            None
                        } else {
                            Some(
                                Command::new(executable)
                                    .arg("--cargo-make-internal-matrix")
                                    .arg(path)
                                    .envs(
                                        combinations[index].iter().map(|(key, value)| (key, value)),
                                    )
                                    .stdin(Stdio::inherit())
                                    .stdout(Stdio::piped())
                                    .stderr(Stdio::piped())
                                    .spawn(),
                            )
                        }
                    };
                    let result =
                        process.map(|process| process.and_then(|child| child.wait_with_output()));
                    if matches!(&result, Some(Err(_)))
                        || (!ignore_errors
                            && matches!(&result, Some(Ok(output)) if !output.status.success()))
                    {
                        *failed.lock().expect("matrix scheduler lock poisoned") = true;
                    }
                    if sender.send((worker, index, result)).is_err() {
                        break;
                    }
                }
            });
        }
        for worker in &workers {
            worker.send(next).expect("matrix worker terminated");
            next += 1;
            running += 1;
        }
        while running > 0 || (!stopped && next < combinations.len()) {
            if running == 0 {
                break;
            }
            let (worker, index, result) = receiver.recv().expect("matrix worker terminated");
            running -= 1;
            if matches!(&result, Some(Err(_)))
                || (!ignore_errors
                    && matches!(&result, Some(Ok(output)) if !output.status.success()))
            {
                stopped = true;
            }
            results[index] = Some(result);
            while replay < next {
                let Some(result) = results[replay].take() else {
                    break;
                };
                match result {
                    None => {}
                    Some(Ok(output)) => {
                        if let Err(error) = std::io::stdout().write_all(&output.stdout) {
                            first_error.get_or_insert(CargoMakeError::from(error));
                            stopped = true;
                        }
                        if let Err(error) = std::io::stderr().write_all(&output.stderr) {
                            first_error.get_or_insert(CargoMakeError::from(error));
                            stopped = true;
                        }
                        if !output.status.success() && !ignore_errors {
                            first_error.get_or_insert(CargoMakeError::ExitCodeError(
                                output.status.code().unwrap_or(-1),
                            ));
                        }
                    }
                    Some(Err(error)) => {
                        first_error.get_or_insert(CargoMakeError::from(error));
                        stopped = true;
                    }
                }
                replay += 1;
            }
            if !stopped
                && !*failed.lock().expect("matrix scheduler lock poisoned")
                && next < combinations.len()
            {
                workers[worker]
                    .send(next)
                    .expect("matrix worker terminated");
                next += 1;
                running += 1;
            }
        }
        drop(workers);
    });
    first_error.map_or(Ok(()), Err)
}

pub(crate) fn run_task(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    step: &Step,
) -> Result<(), CargoMakeError> {
    let options = RunTaskOptions {
        plugins_enabled: true,
        command_override: None,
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
    if matches!(step.config.parallel, Some(MatrixParallel::Limit(0))) {
        return Err(CargoMakeError::InvalidConfig(
            "parallel must be at least 1".to_string(),
        ));
    }
    let parallel = matches!(
        step.config.parallel,
        Some(MatrixParallel::Boolean(true) | MatrixParallel::Limit(_))
    );
    if parallel && step.config.matrix.is_none() {
        return Err(CargoMakeError::InvalidConfig(
            "parallel requires a matrix".to_string(),
        ));
    }
    if parallel && step.config.assign.is_some() {
        return Err(CargoMakeError::InvalidConfig(
            "assign cannot be used with a parallel matrix".to_string(),
        ));
    }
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
        if matches!(
            step.config.parallel,
            Some(MatrixParallel::Boolean(true) | MatrixParallel::Limit(_))
        ) {
            return run_parallel_matrix(
                flow_info,
                &flow_state.borrow(),
                step,
                &combinations,
                options,
            );
        }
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
                                command::run(&updated_step, options.command_override.as_deref())?;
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
) -> Result<(), CargoMakeError> {
    for step in &execution_plan.steps {
        let config = &flow_info.config.config;
        let before_hook = resolve_hook(&step.config.before_each_task, &config.before_each_task);
        let after_hook = resolve_hook(&step.config.after_each_task, &config.after_each_task);

        if (before_hook.is_none() && after_hook.is_none())
            || is_hook_excluded(flow_info, step, &before_hook, &after_hook)
        {
            run_task(flow_info, flow_state.clone(), step)?;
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

    let execution_plan = ExecutionPlanBuilder {
        crate_info: Some(&flow_info.env_info.crate_info),
        disable_workspace: flow_info.disable_workspace,
        allow_private,
        sub_flow,
        skip_tasks_pattern: flow_info.skip_tasks_pattern.as_ref(),
        skip_init_end_tasks: flow_info.skip_init_end_tasks,
        ..ExecutionPlanBuilder::new(&flow_info.config, &flow_info.task)
    }
    .build()?;
    debug!("Created execution plan: {:#?}", execution_plan);

    run_task_flow(flow_info, flow_state, &execution_plan)?;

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

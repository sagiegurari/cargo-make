//! # execution_plan
//!
//! Creates execution plan for a given task and makefile.
//!

#[cfg(test)]
#[path = "execution_plan_test.rs"]
mod execution_plan_test;

use crate::environment;
use crate::error::CargoMakeError;
use crate::logger;
use crate::profile;
use crate::proxy_task::create_proxy_task;
use crate::types::{
    Config, CrateInfo, EnvValue, ExecutionPlan, RunTaskInfo, RunTaskName, ScriptValue, Step, Task,
    TaskIdentifier,
};
use fsio::path::{get_basename, get_parent_directory};
use glob::Pattern;
use indexmap::IndexMap;
use regex::Regex;
use std::collections::HashSet;
use std::env;
use std::path::Path;

/// Resolve aliases recursively until a task without alias is found.
fn get_task_name_recursive(
    config: &Config,
    name: &str,
    seen: &mut Vec<String>,
) -> Result<String, CargoMakeError> {
    seen.push(name.to_string());

    match config.tasks.get(name) {
        Some(task_config) => {
            let alias = task_config.get_alias();

            match alias {
                Some(ref alias) if seen.contains(alias) => {
                    let chain = seen.join(" -> ");
                    error!("Detected cycle while resolving alias {}: {}", name, chain);
                    Err(CargoMakeError::AliasCycle(name.to_string(), chain))
                }
                Some(ref alias) => get_task_name_recursive(config, alias, seen),
                None => Ok(name.to_string()),
            }
        }
        None => Err(CargoMakeError::NotFound(format!(
            "Task {:#?} not found",
            name
        ))),
    }
}

/// Returns the actual task name to invoke as tasks may have aliases.
///
/// # Panics
/// if there is a cycle in the alias chain.
pub(crate) fn get_actual_task_name(config: &Config, name: &str) -> Result<String, CargoMakeError> {
    let mut seen = Vec::new();

    get_task_name_recursive(config, name, &mut seen)
}

/// Resolves alias and normalizes task.
///
/// # Panics
/// if task is not found or there is a cycle in the alias chain.
pub(crate) fn get_normalized_task(
    config: &Config,
    name: &str,
    support_alias: bool,
) -> Result<Task, CargoMakeError> {
    get_optional_normalized_task(config, name, support_alias)
}

/// Resolves alias and normalizes task.
///
/// # Panics
/// if there is a cycle in the alias chain.
fn get_optional_normalized_task(
    config: &Config,
    name: &str,
    support_alias: bool,
) -> Result<Task, CargoMakeError> {
    get_optional_normalized_task_recursive(config, name, support_alias, &mut Vec::new())
}

fn get_optional_normalized_task_recursive(
    config: &Config,
    name: &str,
    support_alias: bool,
    seen: &mut Vec<String>,
) -> Result<Task, CargoMakeError> {
    let actual_task_name = if support_alias {
        get_actual_task_name(config, name)
    } else {
        Ok(name.to_string())
    }?;

    // #965: guard against task extending itself (directly or via a chain)
    if seen.contains(&actual_task_name) {
        let chain = seen.join(" -> ");
        return Err(CargoMakeError::CircularReference(format!(
            "{} ({})",
            actual_task_name, chain
        )));
    }
    seen.push(actual_task_name.clone());

    match config.tasks.get(&actual_task_name) {
        Some(task_config) => {
            let mut clone_task = task_config.clone();
            let mut normalized_task = clone_task.get_normalized_task();

            normalized_task = match normalized_task.extend {
                Some(ref extended_task_name) => {
                    let mut extended_task = get_optional_normalized_task_recursive(
                        config,
                        extended_task_name,
                        support_alias,
                        seen,
                    )?;

                    if let Some(ref env) = normalized_task.env {
                        if env.len() == 2
                            && env.contains_key("CARGO_MAKE_CURRENT_TASK_INITIAL_MAKEFILE")
                            && env
                                .contains_key("CARGO_MAKE_CURRENT_TASK_INITIAL_MAKEFILE_DIRECTORY")
                        {
                            normalized_task.env = None;
                        }
                    }
                    // #1326: clear only wipes the base definition of the same
                    // task (already done during descriptor merge); it must not
                    // wipe properties inherited via extend
                    normalized_task.clear = None;
                    extended_task.extend(&normalized_task);

                    extended_task
                }
                None => normalized_task,
            };

            seen.pop();
            Ok(normalized_task)
        }
        None => {
            seen.pop();
            Err(CargoMakeError::NotFound(format!(
                "Task {:#?} not found",
                name
            )))
        }
    }
}

fn get_workspace_members_config(members_config: String) -> HashSet<String> {
    let mut members = HashSet::new();

    let members_list: Vec<&str> = members_config.split(';').collect();

    for member in members_list.iter() {
        if !member.is_empty() {
            members.insert(member.to_string());
        }
    }

    members
}

fn is_workspace_member_found(member: &str, members_map: &HashSet<String>) -> bool {
    if members_map.contains(member) {
        true
    } else {
        // search for globs
        let mut found = false;

        for member_iter in members_map {
            if member_iter.contains("*") {
                found = match Pattern::new(member_iter) {
                    Ok(pattern) => pattern.matches(member),
                    _ => false,
                };

                if found {
                    break;
                }
            }
        }

        found
    }
}

fn should_skip_workspace_member(member: &str, skipped_members: &HashSet<String>) -> bool {
    is_workspace_member_found(member, skipped_members)
}

fn should_include_workspace_member(member: &str, include_members: &HashSet<String>) -> bool {
    if include_members.is_empty() {
        true
    } else {
        is_workspace_member_found(member, include_members)
    }
}

fn filter_workspace_members(members: &Vec<String>) -> Vec<String> {
    let skip_members_config = envmnt::get_or("CARGO_MAKE_WORKSPACE_SKIP_MEMBERS", "");
    let skip_members = get_workspace_members_config(skip_members_config);

    let include_members_config = envmnt::get_or("CARGO_MAKE_WORKSPACE_INCLUDE_MEMBERS", "");
    let include_members = get_workspace_members_config(include_members_config);

    let mut filtered_members = vec![];
    for member in members {
        if !should_skip_workspace_member(member, &skip_members)
            && should_include_workspace_member(member, &include_members)
        {
            filtered_members.push(member.to_string());
        } else {
            debug!("Skipping Member: {}.", member);
        }
    }

    filtered_members
}

/// Quote a task argument for embedding in the generated duckscript
/// workspace script, so arguments with whitespace or special characters
/// reach the child cargo-make process as a single argument (#1301).
fn quote_duckscript_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\\' | '#' | '$' | '%'));
    if !needs_quotes {
        return arg.to_string();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut chars = arg.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            // prevent duckscript variable expansion of ${...} / %{...}
            '$' | '%' if chars.peek() == Some(&'{') => {
                quoted.push('\\');
                quoted.push(c);
            }
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

fn create_workspace_task(crate_info: &CrateInfo, task: &str) -> Task {
    let set_workspace_emulation = crate_info.workspace.is_none()
        && envmnt::is("CARGO_MAKE_WORKSPACE_EMULATION")
        && !envmnt::exists("CARGO_MAKE_WORKSPACE_EMULATION_ROOT_DIRECTORY");
    if set_workspace_emulation {
        environment::search_and_set_workspace_cwd();
        let root_directory = envmnt::get_or_panic("CARGO_MAKE_WORKSPACE_WORKING_DIRECTORY");
        envmnt::set(
            "CARGO_MAKE_WORKSPACE_EMULATION_ROOT_DIRECTORY",
            &root_directory,
        );
    }

    let members = if let Some(workspace) = crate_info.workspace.clone() {
        workspace.members.unwrap_or(vec![])
    } else {
        envmnt::get_list("CARGO_MAKE_CRATE_WORKSPACE_MEMBERS").unwrap_or(vec![])
    };

    let log_level = logger::get_log_level();

    let profile_name = if envmnt::is_or("CARGO_MAKE_USE_WORKSPACE_PROFILE", true) {
        profile::get()
    } else {
        profile::default_profile()
    };

    let filtered_members = filter_workspace_members(&members);
    let mut script_lines = vec![];

    if !filtered_members.is_empty() {
        let cargo_make_command = "cargo make";

        script_lines.push("workspace_directory = pwd".to_string());
        for member in &filtered_members {
            script_lines.push(format!("cd ./{}", member.replace("\\", "/")));

            //get member name
            let member_name = match Path::new(&member).file_name() {
                Some(name) => String::from(name.to_string_lossy()),
                None => member.clone(),
            };

            debug!("Adding Member: {} Path: {}", member_name, member);

            let mut make_line = "exec --fail-on-error ".to_string();
            make_line.push_str(cargo_make_command);
            make_line
                .push_str(" --disable-check-for-updates --allow-private --no-on-error --loglevel=");
            make_line.push_str(&log_level);
            make_line.push_str(" --env CARGO_MAKE_CRATE_CURRENT_WORKSPACE_MEMBER=");
            make_line.push_str(&member_name);
            make_line.push_str(" --profile ");
            make_line.push_str(&profile_name);
            make_line.push_str(" -- ");
            make_line.push_str(task);

            if let Some(args) = envmnt::get_list("CARGO_MAKE_TASK_ARGS") {
                for arg in args {
                    make_line.push(' ');
                    make_line.push_str(&quote_duckscript_arg(&arg));
                }
            }

            script_lines.push(make_line);

            script_lines.push("cd ${workspace_directory}".to_string());
        }
    }

    //only if environment variable is set
    let task_env = if envmnt::is_or("CARGO_MAKE_EXTEND_WORKSPACE_MAKEFILE", false) {
        match env::var("CARGO_MAKE_MAKEFILE_PATH") {
            Ok(makefile) => {
                let mut env_map = IndexMap::new();
                env_map.insert(
                    "CARGO_MAKE_WORKSPACE_MAKEFILE".to_string(),
                    EnvValue::Value(makefile.to_string()),
                );

                Some(env_map)
            }
            _ => None,
        }
    } else {
        None
    };

    debug!("Workspace Task Script: {:#?}", script_lines);

    let mut workspace_task = Task::new();
    workspace_task.script_runner = Some("@duckscript".to_string());
    workspace_task.script = Some(ScriptValue::Text(script_lines));
    workspace_task.env = task_env;

    workspace_task
}

fn is_workspace_flow(
    config: &Config,
    task: &str,
    disable_workspace: bool,
    crate_info: &CrateInfo,
    sub_flow: bool,
) -> bool {
    // determine if workspace flow is explicitly set and enabled in the requested task
    let (task_set_workspace, task_enable_workspace) = {
        // #1330: if the requested task has no explicit workspace flag but
        // delegates via run_task, honour the delegate's explicit flag
        let mut current_task = task.to_string();
        let mut seen = HashSet::new();
        let mut result = (false, false);
        loop {
            if !seen.insert(current_task.clone()) {
                break;
            }
            match get_optional_normalized_task(config, &current_task, true) {
                Ok(normalized_task) => {
                    // explicit workspace=false anywhere in the delegation
                    // chain disables fan-out; otherwise any explicit true wins
                    match normalized_task.workspace {
                        Some(false) => {
                            result = (true, false);
                            break;
                        }
                        Some(true) => result = (true, true),
                        None => {}
                    }
                    match normalized_task.run_task {
                        Some(RunTaskInfo::Name(ref next)) => {
                            current_task = next.clone();
                        }
                        Some(RunTaskInfo::Details(ref details)) => match details.name {
                            RunTaskName::Single(ref next) => {
                                current_task = next.clone();
                            }
                            RunTaskName::Multiple(_) => break,
                        },
                        _ => break,
                    }
                }
                Err(_) => break,
            }
        }
        result
    };

    // if project is not a workspace or if workspace is disabled via cli, return no workspace flow
    if disable_workspace
        || (sub_flow && !task_enable_workspace)
        || (crate_info.workspace.is_none() && !envmnt::is("CARGO_MAKE_WORKSPACE_EMULATION"))
        || envmnt::exists("CARGO_MAKE_CRATE_CURRENT_WORKSPACE_MEMBER")
    {
        false
    } else {
        // project is a workspace and wasn't disabled via cli, need to check requested task

        // use requested task's workspace flag if set
        if task_set_workspace {
            task_enable_workspace
        } else {
            // use configured default workspace flag if set
            config.config.default_to_workspace.unwrap_or(true)
        }
    }
}

struct PlanTraversal<'a> {
    config: &'a Config,
    steps: &'a mut Vec<Step>,
    identities: &'a mut Vec<Option<String>>,
    task_names: &'a mut HashSet<String>,
    completed: Option<&'a HashSet<String>>,
    skip_tasks_pattern: Option<&'a Regex>,
    active: HashSet<String>,
    expand_parallel: bool,
}

impl PlanTraversal<'_> {
    fn create_for_step(
        &mut self,
        task: &TaskIdentifier,
        root: bool,
        allow_private: bool,
    ) -> Result<(), CargoMakeError> {
        let identity = task.to_string();
        if self
            .completed
            .is_some_and(|names| names.contains(&identity))
        {
            return Ok(());
        }
        if self
            .skip_tasks_pattern
            .is_some_and(|pattern| pattern.is_match(&task.name))
        {
            debug!("Skipping task: {} due to skip pattern.", task.name);
            return Ok(());
        }
        if !self.active.insert(identity.clone()) {
            return Err(CargoMakeError::CircularReference(identity));
        }
        let result = self.create_for_step_inner(task, root, allow_private);
        self.active.remove(&identity);
        result
    }

    fn create_for_step_inner(
        &mut self,
        task: &TaskIdentifier,
        root: bool,
        allow_private: bool,
    ) -> Result<(), CargoMakeError> {
        if let Some(path) = &task.path {
            let proxy_name = format!("{}_proxy", task.name);
            let path_obj = Path::new(path);
            let (working_directory, makefile) = if path_obj.is_file() {
                (get_parent_directory(&path_obj), get_basename(&path_obj))
            } else {
                (Some(path.to_string()), Some("Makefile.toml".to_string()))
            };

            let mut proxy_task = create_proxy_task(&task.name, true, false, makefile, None);
            proxy_task.cwd = working_directory;
            let step = Step {
                name: proxy_name,
                config: proxy_task,
            };
            debug!("Created external dependency step: {:#?}", step);
            self.steps.push(step);
            self.identities.push(Some(task.to_string()));
            self.task_names.insert(task.to_string());
            return Ok(());
        }

        let task_config = get_normalized_task(self.config, &task.name, true)?;
        debug!("Normalized Task: {} config: {:#?}", task, task_config);

        let is_private = task_config.private.unwrap_or_default();
        if allow_private || !is_private {
            let add = !task_config.disabled.unwrap_or(false);

            if add {
                let parallel = !self.expand_parallel
                    && task_config
                        .parallel
                        .and_then(|value| value.concurrency(1))
                        .is_some();
                match task_config.dependencies {
                    Some(ref dependencies) if parallel && !dependencies.is_empty() => {
                        debug!("Dependencies of {} will run in forked processes.", task);
                    }
                    Some(ref dependencies) => {
                        for dependency in dependencies {
                            self.create_for_step(&dependency.to_owned().into(), false, true)?;
                        }
                    }
                    _ => debug!("No dependencies found for task: {}", task),
                };

                if !self.task_names.contains(&task.name) {
                    self.steps.push(Step {
                        name: task.to_string(),
                        config: task_config,
                    });
                    self.identities.push(Some(task.to_string()));
                    self.task_names.insert(task.to_string());
                } else if root {
                    return Err(CargoMakeError::CircularReference(format!("{}", task)));
                }
            }
            Ok(())
        } else {
            error!("Task {} is private", task);
            Err(CargoMakeError::TaskIs(format!("{}", task), "private"))
        }
    }
}

fn add_predefined_step(
    config: &Config,
    task: &str,
    steps: &mut Vec<Step>,
    identities: &mut Vec<Option<String>>,
) -> Result<(), CargoMakeError> {
    let task_config = get_normalized_task(config, task, false)?;
    let add = !task_config.disabled.unwrap_or(false);

    if add {
        steps.push(Step {
            name: task.to_string(),
            config: task_config,
        });
        identities.push(None);
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct ExecutionPlanBuilder<'a> {
    pub config: &'a Config,
    pub task: &'a str,
    pub crate_info: Option<&'a CrateInfo>,
    pub disable_workspace: bool,
    pub allow_private: bool,
    pub sub_flow: bool,
    pub skip_tasks_pattern: Option<&'a Regex>,
    pub skip_init_end_tasks: bool,
    pub completed: Option<&'a HashSet<String>>,
    pub expand_parallel: bool,
}

impl<'a> ExecutionPlanBuilder<'a> {
    pub fn new(config: &'a Config, task: &'a str) -> Self {
        Self {
            config,
            task,
            crate_info: None,
            disable_workspace: false,
            allow_private: false,
            sub_flow: false,
            skip_tasks_pattern: None,
            skip_init_end_tasks: false,
            completed: None,
            expand_parallel: false,
        }
    }

    pub fn build(&self) -> Result<ExecutionPlan, CargoMakeError> {
        self.build_with_identities().map(|(plan, _)| plan)
    }

    pub fn build_with_identities(
        &self,
    ) -> Result<(ExecutionPlan, Vec<Option<String>>), CargoMakeError> {
        let Self {
            config,
            task,
            crate_info,
            disable_workspace,
            allow_private,
            sub_flow,
            skip_tasks_pattern,
            skip_init_end_tasks,
            completed,
            expand_parallel,
        } = *self;
        let mut task_names = HashSet::new();
        let mut steps = Vec::new();
        let mut identities = Vec::new();
        let default_crate_info = CrateInfo::new();
        let crate_info = crate_info.unwrap_or(&default_crate_info);
        let skip_init_end_tasks = skip_init_end_tasks || sub_flow;

        if !skip_init_end_tasks {
            match config.config.legacy_migration_task {
                Some(ref task) => add_predefined_step(config, task, &mut steps, &mut identities)?,
                None => {
                    /* return Err(CargoMakeError::NotFound(String::from(
                        "Legacy migration task not defined.",
                    ))) */
                }
            };
            match config.config.init_task {
                Some(ref task) => add_predefined_step(config, task, &mut steps, &mut identities)?,
                None => {
                    /* return Err(CargoMakeError::NotFound(String::from(
                        "Init task not defined.",
                    ))) */
                }
            };
        }

        let skip = match skip_tasks_pattern {
            Some(pattern) => pattern.is_match(task),
            None => false,
        };

        if !skip {
            let workspace_flow =
                is_workspace_flow(config, task, disable_workspace, crate_info, sub_flow);

            if workspace_flow {
                let workspace_task = create_workspace_task(crate_info, task);

                steps.push(Step {
                    name: "workspace".to_string(),
                    config: workspace_task,
                });
                identities.push(None);
            } else {
                PlanTraversal {
                    config,
                    steps: &mut steps,
                    identities: &mut identities,
                    task_names: &mut task_names,
                    completed,
                    skip_tasks_pattern,
                    active: HashSet::new(),
                    expand_parallel,
                }
                .create_for_step(
                    &TaskIdentifier::from_name(task),
                    true,
                    allow_private,
                )?;
            }
        } else {
            debug!("Skipping task: {} due to skip pattern.", task);
        }

        if !skip_init_end_tasks {
            // always add end task even if already executed due to some dependency
            match config.config.end_task {
                Some(ref task) => add_predefined_step(config, task, &mut steps, &mut identities)?,
                None => {
                    /* return Err(CargoMakeError::NotFound(String::from(
                        "Ent task not defined.",
                    ))) */
                }
            };
        }

        Ok((ExecutionPlan { steps }, identities))
    }
}

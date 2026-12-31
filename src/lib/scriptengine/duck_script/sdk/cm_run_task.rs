//! # cm_run_task
//!
//! Enables to run cargo-make tasks from within duckscript.
//!

use crate::error::CargoMakeError;
use crate::runner;
use crate::types::{FlowInfo, FlowState};
use duckscript::types::command::{Command, CommandInvocationContext, CommandResult};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::thread;

/// Refreshes the duckscript context variables with the environment changes
/// made while running a task synchronously via `cm_run_task`.
///
/// Only variables which were added, changed or removed in the environment
/// during the task run are updated, so script-local variables (including
/// variables shadowing an unchanged environment variable) are preserved.
/// A script-local variable is only overwritten when the task changed the
/// environment variable with the same name, and only removed when it still
/// holds the value of the removed environment variable.
fn refresh_context_variables(
    variables: &mut HashMap<String, String>,
    env_before: &HashMap<String, String>,
    env_after: &HashMap<String, String>,
) {
    for (key, value) in env_after {
        if env_before.get(key) != Some(value) {
            variables.insert(key.clone(), value.clone());
        }
    }

    for (key, value) in env_before {
        if !env_after.contains_key(key) && variables.get(key) == Some(value) {
            variables.remove(key);
        }
    }
}

#[derive(Clone)]
pub(crate) struct CommandImpl {
    flow_info: FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
}

impl Command for CommandImpl {
    fn name(&self) -> String {
        "cm_run_task".to_string()
    }

    fn clone_and_box(&self) -> Box<dyn Command> {
        Box::new((*self).clone())
    }

    fn run(&self, context: CommandInvocationContext) -> CommandResult {
        if context.arguments.is_empty() {
            CommandResult::Error(
                CargoMakeError::NotFound(String::from("No task name provided.")).to_string(),
            )
        } else {
            let (task_name, async_run) =
                if !context.arguments.is_empty() && context.arguments[0] == "--async" {
                    (context.arguments[1].clone(), true)
                } else {
                    (context.arguments[0].clone(), false)
                };

            if self.flow_info.config.tasks.contains_key(&task_name) {
                let mut sub_flow_info = self.flow_info.clone();
                sub_flow_info.task = task_name.clone();

                if async_run {
                    let cloned_flow_state = self.flow_state.borrow().clone();

                    thread::spawn(move || -> Result<(), CargoMakeError> {
                        runner::run_flow(
                            &sub_flow_info,
                            Rc::new(RefCell::new(cloned_flow_state)),
                            true,
                        )
                    });
                } else {
                    let env_before: HashMap<String, String> =
                        envmnt::vars().into_iter().collect();

                    let result =
                        runner::run_flow(&sub_flow_info, self.flow_state.clone(), true);

                    let env_after: HashMap<String, String> =
                        envmnt::vars().into_iter().collect();
                    refresh_context_variables(context.variables, &env_before, &env_after);

                    if let Err(error) = result {
                        return CommandResult::Error(error.to_string());
                    }
                }

                CommandResult::Continue(Some("true".to_string()))
            } else {
                CommandResult::Error(
                    format!("Task: {} not found.", context.arguments[0]).to_string(),
                )
            }
        }
    }
}

pub(crate) fn create(flow_info: &FlowInfo, flow_state: Rc<RefCell<FlowState>>) -> Box<dyn Command> {
    Box::new(CommandImpl {
        flow_info: flow_info.clone(),
        flow_state,
    })
}

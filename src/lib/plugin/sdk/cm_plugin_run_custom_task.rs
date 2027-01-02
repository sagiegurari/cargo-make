//! # cm_run_task
//!
//! Enables to run cargo-make tasks from within duckscript.
//!

#[cfg(test)]
#[path = "cm_plugin_run_custom_task_test.rs"]
mod cm_plugin_run_custom_task_test;

use crate::runner;
use crate::types::{FlowInfo, FlowState, RunTaskOptions, Step, Task};
use duckscript::types::command::{Command, CommandInvocationContext, CommandResult};
use std::cell::RefCell;
use std::rc::Rc;

fn normalize_parallel_value(value: &mut serde_json::Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    if let Some(serde_json::Value::String(value)) = object.get_mut("parallel") {
        let parsed = match value.as_str() {
            "true" => Some(serde_json::Value::Bool(true)),
            "false" => Some(serde_json::Value::Bool(false)),
            _ => value.parse::<u64>().ok().map(serde_json::Value::from),
        };
        if let Some(parsed) = parsed {
            object.insert("parallel".to_string(), parsed);
        }
    }
}

#[derive(Clone)]
pub(crate) struct CommandImpl {
    flow_info: FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    step: Step,
}

impl Command for CommandImpl {
    fn name(&self) -> String {
        "cm_plugin_run_custom_task".to_string()
    }

    fn clone_and_box(&self) -> Box<dyn Command> {
        Box::new((*self).clone())
    }

    fn run(&self, context: CommandInvocationContext) -> CommandResult {
        if context.arguments.is_empty() {
            CommandResult::Error("No task data provided.".to_string())
        } else {
            let mut value: serde_json::Value = match serde_json::from_str(&context.arguments[0]) {
                Ok(value) => value,
                Err(error) => return CommandResult::Error(error.to_string()),
            };
            normalize_parallel_value(&mut value);
            for platform in [
                "linux",
                "windows",
                "mac",
                "freebsd",
                "openbsd",
                "netbsd",
                "dragonfly",
            ] {
                if let Some(override_task) = value.get_mut(platform) {
                    normalize_parallel_value(override_task);
                }
            }
            let task: Task = match serde_json::from_value(value) {
                Ok(value) => value,
                Err(error) => return CommandResult::Error(error.to_string()),
            };

            let custom_step = Step {
                name: self.step.name.clone(),
                config: task,
            };

            let options = RunTaskOptions {
                plugins_enabled: false,
            };

            if let Err(e) = runner::run_task_with_options(
                &self.flow_info,
                self.flow_state.clone(),
                &custom_step,
                &options,
            ) {
                return CommandResult::Error(e.to_string());
            }

            CommandResult::Continue(Some("true".to_string()))
        }
    }
}

pub(crate) fn create(
    flow_info: &FlowInfo,
    flow_state: Rc<RefCell<FlowState>>,
    step: &Step,
) -> Box<dyn Command> {
    Box::new(CommandImpl {
        flow_info: flow_info.clone(),
        flow_state,
        step: step.clone(),
    })
}

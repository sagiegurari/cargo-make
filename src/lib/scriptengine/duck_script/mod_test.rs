use super::*;
use crate::test;
use crate::types::{EnvValue, ScriptValue, Task};

#[test]
fn execute_duckscript() {
    let valid = execute(
        &["echo test".to_string()],
        &[],
        Some(&test::create_empty_flow_info()),
        Some(Rc::new(RefCell::new(FlowState::new()))),
        true,
    )
    .unwrap();
    assert!(valid);
}

#[test]
fn execute_duckscript_error_no_validate() {
    let valid = execute(
        &["badcommand".to_string()],
        &[],
        Some(&test::create_empty_flow_info()),
        Some(Rc::new(RefCell::new(FlowState::new()))),
        false,
    )
    .unwrap();
    assert!(!valid);
}

#[test]
#[should_panic]
fn execute_duckscript_error_with_validate() {
    execute(
        &["badcommand".to_string()],
        &[],
        Some(&test::create_empty_flow_info()),
        Some(Rc::new(RefCell::new(FlowState::new()))),
        true,
    )
    .unwrap();
}

#[test]
fn execute_duckscript_cli_arguments() {
    let valid = execute(
        &["assert ${1}".to_string()],
        &["true".to_string()],
        Some(&test::create_empty_flow_info()),
        Some(Rc::new(RefCell::new(FlowState::new()))),
        true,
    )
    .unwrap();
    assert!(valid);
}

#[test]
#[should_panic]
fn execute_duckscript_cli_arguments2() {
    execute(
        &["assert ${1}".to_string()],
        &["false".to_string()],
        Some(&test::create_empty_flow_info()),
        Some(Rc::new(RefCell::new(FlowState::new()))),
        true,
    )
    .unwrap();
}

#[test]
#[should_panic]
fn execute_duckscript_crash() {
    execute(
        &["function test".to_string()],
        &[],
        Some(&test::create_empty_flow_info()),
        Some(Rc::new(RefCell::new(FlowState::new()))),
        true,
    )
    .unwrap();
}

#[test]
#[should_panic]
fn execute_duckscript_crash2() {
    execute(
        &["assert false".to_string()],
        &[],
        Some(&test::create_empty_flow_info()),
        Some(Rc::new(RefCell::new(FlowState::new()))),
        true,
    )
    .unwrap();
}

#[test]
fn cm_run_task_valid() {
    envmnt::set("CM_RUN_TASK_VALID_TEST", "0");

    let mut flow_info = test::create_empty_flow_info();

    let mut task = Task::new();
    task.script_runner = Some("@duckscript".to_string());
    task.script = Some(ScriptValue::Text(vec![r#"
    value = get_env CM_RUN_TASK_VALID_TEST
    value = calc ${value} + 1
    set_env CM_RUN_TASK_VALID_TEST ${value}
    "#
    .to_string()]));
    flow_info.config.tasks.insert("increment".to_string(), task);

    assert!(envmnt::is_equal("CM_RUN_TASK_VALID_TEST", "0"));

    execute(
        &[r#"
    cm_run_task increment
    cm_run_task increment
    cm_run_task increment
    "#
        .to_string()],
        &[],
        Some(&flow_info),
        Some(Rc::new(RefCell::new(FlowState::new()))),
        true,
    )
    .unwrap();

    assert!(envmnt::is_equal("CM_RUN_TASK_VALID_TEST", "3"));
}

#[test]
#[should_panic]
fn cm_run_task_error() {
    let flow_info = test::create_empty_flow_info();

    execute(
        &[r#"
    cm_run_task increment
    cm_run_task increment
    cm_run_task increment
    "#
        .to_string()],
        &[],
        Some(&flow_info),
        Some(Rc::new(RefCell::new(FlowState::new()))),
        true,
    )
    .unwrap();
}


#[test]
fn cm_run_task_refresh_context_variables() {
    envmnt::remove("CM_RUN_TASK_REFRESH_NEW");
    envmnt::set("CM_RUN_TASK_REFRESH_CHANGED", "before");
    envmnt::set("CM_RUN_TASK_REFRESH_REMOVED", "removed");
    envmnt::set("CM_RUN_TASK_REFRESH_UNCHANGED", "env");

    let mut flow_info = test::create_empty_flow_info();

    let mut task = Task::new();
    let mut env = task.env.clone().unwrap_or_default();
    env.insert(
        "CM_RUN_TASK_REFRESH_NEW".to_string(),
        EnvValue::Value("new".to_string()),
    );
    env.insert(
        "CM_RUN_TASK_REFRESH_CHANGED".to_string(),
        EnvValue::Value("after".to_string()),
    );
    task.env = Some(env);
    task.script_runner = Some("@duckscript".to_string());
    task.script = Some(ScriptValue::Text(vec![
        "unset_env CM_RUN_TASK_REFRESH_REMOVED".to_string(),
    ]));
    flow_info
        .config
        .tasks
        .insert("bootstrap".to_string(), task);

    let valid = execute(
        &[r#"
local = set local_value
CM_RUN_TASK_REFRESH_UNCHANGED = set shadow
cm_run_task bootstrap
assert_eq ${CM_RUN_TASK_REFRESH_NEW} new
assert_eq ${CM_RUN_TASK_REFRESH_CHANGED} after
assert_eq ${local} local_value
assert_eq ${CM_RUN_TASK_REFRESH_UNCHANGED} shadow
removed = set "${CM_RUN_TASK_REFRESH_REMOVED}"
assert_eq "${removed}" ""
"#
        .to_string()],
        &[],
        Some(&flow_info),
        Some(Rc::new(RefCell::new(FlowState::new()))),
        true,
    )
    .unwrap();

    envmnt::remove("CM_RUN_TASK_REFRESH_NEW");
    envmnt::remove("CM_RUN_TASK_REFRESH_CHANGED");
    envmnt::remove("CM_RUN_TASK_REFRESH_UNCHANGED");

    assert!(valid);
}

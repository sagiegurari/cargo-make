use super::*;
use crate::test;

#[test]
fn execute_shell() {
    execute(&["exit 0".to_string()], None, &[], true).unwrap();
}

#[test]
fn execute_shell_with_runner() {
    let valid = execute(
        &["exit 0".to_string()],
        Some(test::get_os_runner()),
        &[],
        true,
    )
    .unwrap();
    assert!(valid);
}

#[test]
#[should_panic]
fn execute_shell_error() {
    execute(&["exit 1".to_string()], None, &[], true).unwrap();
}

#[test]
fn execute_shell_error_no_validate() {
    let valid = execute(&["exit 1".to_string()], None, &[], false).unwrap();
    assert!(!valid);
}

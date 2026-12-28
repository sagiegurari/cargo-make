use super::*;

#[test]
fn execute_valid() {
    let valid = execute(&["echo test".to_string()], &["test".to_string()], true).unwrap();

    assert!(valid);
}

#[test]
#[should_panic]
fn execute_error() {
    execute(&["exit 1".to_string()], &[], true).unwrap();
}

#[test]
fn execute_error_no_validate() {
    let valid = execute(&["exit 1".to_string()], &[], false).unwrap();
    assert!(!valid);
}

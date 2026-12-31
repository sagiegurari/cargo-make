use std::fs;
use std::path::Path;

#[cfg(target_os = "linux")]
use crate::completion::generate_completion_zsh;

#[cfg(target_os = "linux")]
use std::io::Cursor;

// Function to clean up test environment by removing the completion file
fn cleanup() {
    if let Ok(home_dir) = std::env::var("HOME") {
        let completion_file = format!("{}/.zfunc/_cargo-make", home_dir);
        println!("\n\n\n\n{}\n\n\n\n", completion_file);

        if Path::new(&completion_file).exists() {
            fs::remove_file(&completion_file).expect("Failed to clean up test file");
        }
    }
}

#[test]
#[ignore]
fn test_generate_completion_zsh_empty_test() {
    cleanup();
}

#[test]
#[ignore]
#[cfg(target_os = "linux")]
fn test_generate_completion_zsh_overwrite_prompt_yes() {
    cleanup(); // Clean up before the test

    let input = b"y\n"; // Simulate user input of 'y'
    let mut reader = Cursor::new(input);

    let result = generate_completion_zsh(Some(&mut reader));
    assert!(result.is_ok());
}

#[test]
#[ignore]
#[cfg(target_os = "linux")]
fn test_generate_completion_zsh_overwrite_prompt_no() {
    cleanup(); // Clean up before the test
    let input = b"n\n"; // Simulate user input of 'n'
    let mut reader = Cursor::new(input);

    let result = generate_completion_zsh(Some(&mut reader));
    assert!(result.is_ok());
}

#[test]
#[ignore]
#[cfg(target_os = "linux")]
fn test_generate_completion_zsh_creates_directory() {
    cleanup(); // Clean up before the test

    let input = b"y\n"; // Simulate user input of 'y'
    let mut reader = Cursor::new(input);

    let result = generate_completion_zsh(Some(&mut reader));
    assert!(result.is_ok(), "Should succeed in generating completions");

    // Check if the directory was created
    let home_dir = std::env::var("HOME").expect("Failed to get HOME");
    let zfunc_dir = format!("{}/.zfunc", home_dir);
    assert!(
        Path::new(&zfunc_dir).exists(),
        "The zfunc directory should exist"
    );
}

#[test]
#[ignore]
#[cfg(target_os = "linux")]
fn test_generate_completion_zsh_creates_file() {
    cleanup(); // Clean up before the test

    let input = b"y\n"; // Simulate user input of 'y'
    let mut reader = Cursor::new(input);

    let result = generate_completion_zsh(Some(&mut reader));
    assert!(result.is_ok(), "Should succeed in generating completions");

    // Check if the completion file was created
    let home_dir = std::env::var("HOME").expect("Failed to get HOME");
    let completion_file = format!("{}/.zfunc/_cargo-make", home_dir);
    assert!(
        Path::new(&completion_file).exists(),
        "The completion file should exist"
    );
}

#[test]
#[ignore]
#[cfg(target_os = "linux")]
fn test_generate_completion_zsh_overwrite_prompt() {
    cleanup(); // Clean up before the test

    // Create the directory and file first
    let input = b"y\n"; // Simulate user input of 'y'
    let mut reader = Cursor::new(input);

    generate_completion_zsh(Some(&mut reader)).expect("Should succeed in generating completions");

    // Simulate user input for overwrite.
    let input = b"y\n"; // Simulate user input of 'y' again
    let mut reader = Cursor::new(input);

    let result = generate_completion_zsh(Some(&mut reader));
    assert!(result.is_ok(), "Should handle overwrite prompt gracefully");
}

#[test]
fn test_fish_completion_script_per_command() {
    // Fish loads the file named after the command, so each script must
    // register only its own command.
    let script = crate::completion::fish_completion_script("cargo-make");
    assert!(script.contains("complete -c cargo-make -f"));
    assert!(!script.contains("complete -c makers"));
    assert!(!script.contains("complete -c cargo "));
    assert!(script.contains("--list-all-steps"));
    assert!(script.contains("--output-format autocomplete"));

    let script = crate::completion::fish_completion_script("makers");
    assert!(script.contains("complete -c makers -f"));
    assert!(!script.contains("complete -c cargo-make"));
    assert!(!script.contains("complete -c cargo "));
}

#[test]
fn test_fish_cargo_completion_block() {
    let block = crate::completion::fish_cargo_completion_block();
    assert!(block.starts_with(crate::completion::FISH_CARGO_MAKE_BLOCK_START));
    assert!(block.contains("complete -c cargo -n '__fish_seen_subcommand_from make'"));
    assert!(block
        .trim_end()
        .ends_with(crate::completion::FISH_CARGO_MAKE_BLOCK_END));
}

#[test]
fn test_merge_cargo_fish_completion_create() {
    let merged = crate::completion::merge_cargo_fish_completion(None);
    assert_eq!(merged, crate::completion::fish_cargo_completion_block());
}

#[test]
fn test_merge_cargo_fish_completion_appends_without_overwriting() {
    let existing = "# my cargo completions\ncomplete -c cargo -f -a build\n";
    let merged = crate::completion::merge_cargo_fish_completion(Some(existing));
    assert!(merged.starts_with(existing));
    assert!(merged.contains(crate::completion::FISH_CARGO_MAKE_BLOCK_START));
    assert!(merged.contains("complete -c cargo -n '__fish_seen_subcommand_from make'"));
    // Merging again is a no-op (idempotent).
    assert_eq!(
        crate::completion::merge_cargo_fish_completion(Some(&merged)),
        merged
    );
}

#[test]
fn test_merge_cargo_fish_completion_appends_after_missing_newline() {
    let merged = crate::completion::merge_cargo_fish_completion(Some("# mine"));
    assert!(merged.starts_with("# mine\n\n# >>>"));
}

#[test]
fn test_merge_cargo_fish_completion_replaces_stale_block() {
    let existing = format!(
        "# before\n{}\nold block\n{}\n# after\n",
        crate::completion::FISH_CARGO_MAKE_BLOCK_START,
        crate::completion::FISH_CARGO_MAKE_BLOCK_END
    );
    let merged = crate::completion::merge_cargo_fish_completion(Some(&existing));
    assert!(merged.starts_with("# before\n"));
    assert!(merged.ends_with("# after\n"));
    assert!(!merged.contains("old block"));
    assert_eq!(
        merged
            .matches(crate::completion::FISH_CARGO_MAKE_BLOCK_START)
            .count(),
        1
    );
}

#[test]
fn test_zsh_completion_script_keeps_cargo_make() {
    // #1276 regression guard: cargo make invocation must stay
    let script = crate::completion::zsh_completion_script();
    assert!(script.contains("#compdef cargo make cargo-make"));
}

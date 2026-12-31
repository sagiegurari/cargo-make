//! # Completions Module
//!
//! This module handles the generation of shell completion scripts for the `cargo-make` tool.
//!
//! ## Functionality
//! - `generate_completion_zsh`: Generates a Zsh completion script, creates the necessary directory,
//!   and prompts for overwriting existing files.
//!
//! ## Improvements to Consider
//! 1. **Modularity**: Separate the completion logic into different modules for different shells
//!    (e.g., Zsh, Bash, Fish) to improve code organization.
//! 2. **Cross-Platform Support**: Abstract the completion generation into a trait or interface
//!    to facilitate adding support for other shell types.
//! 3. **Enhanced Error Handling**: Provide more informative error messages for file operations.
//! 4. **User Input Handling**: Ensure user input is trimmed and handled correctly.
//! 5. **Testing**: Implement unit tests to verify the correct behavior of completion generation functions.

use log::{error, info};
use std::io::BufRead;
use std::path::Path;
use std::{fs, io};

#[cfg(test)]
#[path = "completion_test.rs"]
mod completion_test;

pub fn generate_completions(shell: &str) -> Result<(), Box<dyn std::error::Error>> {
    match shell {
        "zsh" => {
            generate_completion_zsh(None)?;
            Ok(())
        }
        "fish" => {
            generate_completion_fish(None)?;
            Ok(())
        }
        _ => {
            // Return an error for unsupported shell
            Err(Box::from(format!(
                "Unsupported shell for completion: {}",
                shell
            )))
        }
    }
}

// Modify the function to accept an optional input stream
fn generate_completion_zsh(
    input: Option<&mut dyn io::Read>,
) -> Result<(), Box<dyn std::error::Error>> {
    let home_dir = std::env::var("HOME")?;
    let zfunc_dir = format!("{}/.zfunc", home_dir);
    let completion_file = format!("{}/_cargo-make", zfunc_dir);

    if !Path::new(&zfunc_dir).exists() {
        if let Err(e) = fs::create_dir_all(&zfunc_dir) {
            error!("Failed to create directory {}: {}", zfunc_dir, e);
            return Err(Box::new(e));
        }
        info!("Created directory: {}", zfunc_dir);
    }

    if Path::new(&completion_file).exists() {
        let mut input_str = String::new();
        let reader: Box<dyn io::Read> = match input {
            Some(input) => Box::new(input),
            None => Box::new(io::stdin()),
        };

        // Create a BufReader to read from the provided input or stdin
        let mut buf_reader = io::BufReader::new(reader);
        println!(
            "File {} already exists. Overwrite? (y/n): ",
            completion_file
        );
        buf_reader.read_line(&mut input_str)?;

        if input_str.trim().to_lowercase() != "y" {
            println!("Aborted overwriting the file.");
            return Ok(());
        }
    }

    let completion_script = zsh_completion_script();

    fs::write(&completion_file, completion_script)?;
    println!("\nWrote tasks completion script to: {}", completion_file);

    println!("To enable Zsh completion, add the following lines to your ~/.zshrc:\n");
    println!("    fpath=(~/.zfunc $fpath)");
    println!("    autoload -Uz compinit && compinit");
    println!("\nThen, restart your terminal or run 'source ~/.zshrc'.");

    Ok(())
}

pub(crate) fn zsh_completion_script() -> &'static str {
    r#"
#compdef cargo make cargo-make makers

_cargo_make() {
    local -a tasks
    tasks=(${(f)"$(cargo make --loglevel error --list-all-steps --output-format autocomplete 2>/dev/null)"})
    _describe -t tasks 'cargo-make tasks' tasks
}

_cargo_make "$@"
"#
}

pub(crate) const FISH_CARGO_MAKE_BLOCK_START: &str = "# >>> cargo-make fish completion >>>";
pub(crate) const FISH_CARGO_MAKE_BLOCK_END: &str = "# <<< cargo-make fish completion <<<";

fn fish_tasks_function() -> &'static str {
    "function __cargo_make_tasks\n    cargo make --loglevel error --list-all-steps --output-format autocomplete 2>/dev/null\nend\n"
}

// Fish loads completions from a file named after the command being
// completed, so each command needs its own file/script: a single
// cargo-make.fish registering makers/cargo completions is never loaded
// when completing those commands.
pub(crate) fn fish_completion_script(command: &str) -> String {
    format!(
        "# Fish completion for {command}\n{}\ncomplete -c {command} -f -a '(__cargo_make_tasks)'\n",
        fish_tasks_function()
    )
}

pub(crate) fn fish_cargo_completion_block() -> String {
    format!(
        "{FISH_CARGO_MAKE_BLOCK_START}\n# Fish completion for cargo make\n{}\ncomplete -c cargo -n '__fish_seen_subcommand_from make' -f -a '(__cargo_make_tasks)'\n{FISH_CARGO_MAKE_BLOCK_END}\n",
        fish_tasks_function()
    )
}

// Merge the cargo-make block into an existing cargo.fish without losing
// any existing cargo completions. A previously installed block (between
// the markers) is replaced in place, otherwise the block is appended.
pub(crate) fn merge_cargo_fish_completion(existing: Option<&str>) -> String {
    let block = fish_cargo_completion_block();
    let Some(content) = existing else {
        return block;
    };

    if let (Some(start), Some(end)) = (
        content.find(FISH_CARGO_MAKE_BLOCK_START),
        content.find(FISH_CARGO_MAKE_BLOCK_END),
    ) {
        if start < end {
            let end = end + FISH_CARGO_MAKE_BLOCK_END.len();
            let mut merged = String::with_capacity(content.len() + block.len());
            merged.push_str(&content[..start]);
            merged.push_str(block.trim_end_matches('\n'));
            merged.push_str(&content[end..]);
            if !merged.ends_with('\n') {
                merged.push('\n');
            }
            return merged;
        }
    }

    let mut merged = content.to_string();
    if !merged.is_empty() {
        if !merged.ends_with('\n') {
            merged.push('\n');
        }
        merged.push('\n');
    }
    merged.push_str(&block);
    merged
}

fn prompt_yes(reader: &mut dyn BufRead, message: &str) -> Result<bool, Box<dyn std::error::Error>> {
    println!("{message} (y/n): ");
    let mut input_str = String::new();
    reader.read_line(&mut input_str)?;
    Ok(input_str.trim().eq_ignore_ascii_case("y"))
}

// Write a completion file, prompting before changing an existing file
// whose content differs. Identical files are left untouched (no prompt),
// and declining a prompt skips only this file.
fn write_fish_completion_file(
    path: &Path,
    content: &str,
    prompt: Option<&str>,
    reader: &mut dyn BufRead,
) -> Result<(), Box<dyn std::error::Error>> {
    if path.exists() {
        if fs::read_to_string(path)? == content {
            println!("{} is already up to date.", path.display());
            return Ok(());
        }
        if let Some(prompt) = prompt {
            if !prompt_yes(reader, &format!("{prompt} {}?", path.display()))? {
                println!("Skipped {}.", path.display());
                return Ok(());
            }
        }
    }

    fs::write(path, content)?;
    println!("Wrote tasks completion script to: {}", path.display());
    Ok(())
}

fn generate_completion_fish(
    input: Option<&mut dyn io::Read>,
) -> Result<(), Box<dyn std::error::Error>> {
    let home_dir = std::env::var("HOME")?;
    let completions_dir = format!("{home_dir}/.config/fish/completions");

    if !Path::new(&completions_dir).exists() {
        fs::create_dir_all(&completions_dir)?;
    }

    let reader: Box<dyn io::Read> = match input {
        Some(input) => Box::new(input),
        None => Box::new(io::stdin()),
    };
    let mut buf_reader = io::BufReader::new(reader);

    for command in ["cargo-make", "makers"] {
        let completion_file = format!("{completions_dir}/{command}.fish");
        write_fish_completion_file(
            Path::new(&completion_file),
            &fish_completion_script(command),
            Some("File already exists. Overwrite"),
            &mut buf_reader,
        )?;
    }

    // cargo.fish may already contain the user's own cargo completions,
    // so never overwrite it: append (or update) only our marker block.
    let cargo_file = format!("{completions_dir}/cargo.fish");
    let existing = if Path::new(&cargo_file).exists() {
        Some(fs::read_to_string(&cargo_file)?)
    } else {
        None
    };
    let merged = merge_cargo_fish_completion(existing.as_deref());
    let prompt = existing
        .as_ref()
        .map(|_| "Update cargo-make completion in existing file");
    write_fish_completion_file(Path::new(&cargo_file), &merged, prompt, &mut buf_reader)?;

    println!("Restart fish to enable the completions.");
    Ok(())
}

use std::env;
use std::path::Path;

use crate::{logger, profile, types::Task};

#[cfg(test)]
#[path = "proxy_task_test.rs"]
mod proxy_task_test;

fn proxy_command(executable: Option<&Path>) -> (String, bool) {
    if let Some(path) = executable {
        if let (Some(name), Some(command)) =
            (path.file_name().and_then(|v| v.to_str()), path.to_str())
        {
            match name {
                "cargo-make" | "cargo-make.exe" => return (command.to_string(), true),
                "makers" | "makers.exe" => return (command.to_string(), false),
                _ => {}
            }
        }
    }
    ("cargo".to_string(), true)
}

pub(crate) fn create_proxy_task(
    task: &str,
    allow_private: bool,
    skip_init_end_tasks: bool,
    makefile: Option<String>,
    cli_args: Option<Vec<String>>,
) -> Task {
    //get log level name
    let log_level = logger::get_log_level();

    let mut log_level_arg = "--loglevel=".to_string();
    log_level_arg.push_str(&log_level);

    //get profile
    let profile_name = profile::get();

    let mut profile_arg = "--profile=".to_string();
    profile_arg.push_str(&profile_name);

    //setup common args
    let executable = env::current_exe().ok();
    let (command, cargo_subcommand) = proxy_command(executable.as_deref());
    let mut args = vec![
        "--disable-check-for-updates".to_string(),
        "--no-on-error".to_string(),
        log_level_arg.to_string(),
        profile_arg.to_string(),
    ];
    if cargo_subcommand {
        args.insert(0, "make".to_string());
    }

    if allow_private {
        args.push("--allow-private".to_string());
    }

    if skip_init_end_tasks {
        args.push("--skip-init-end-tasks".to_string());
    }

    //get makefile location
    let makefile_path_option = match makefile {
        Some(makefile_path) => Some(makefile_path),
        None => env::var("CARGO_MAKE_MAKEFILE_PATH").ok(),
    };
    if let Some(makefile_path) = makefile_path_option {
        if !makefile_path.is_empty() {
            args.push("--makefile".to_string());
            args.push(makefile_path);
        }
    };

    args.push(task.to_string());

    if let Some(cli_args_vec) = cli_args {
        if !cli_args_vec.is_empty() {
            args.append(&mut cli_args_vec.to_owned());
        }
    }

    let mut proxy_task = Task::new();
    proxy_task.command = Some(command);
    proxy_task.args = Some(args);

    proxy_task.get_normalized_task()
}

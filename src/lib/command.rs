//! # command
//!
//! Runs task commands/scripts.
//!

#[cfg(test)]
#[path = "command_test.rs"]
mod command_test;

use crate::error::CargoMakeError;
use crate::logger;
use crate::toolchain;
use crate::types::{CommandSpec, Step, UnstableFeature};
use run_script::{IoOptions, ScriptError, ScriptOptions};
use std::cell::RefCell;
use std::io;
use std::io::Write as _;
use std::io::{Error, Read};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Once;

thread_local! {
    static OUTPUT_CAPTURE_STACK: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn begin_output_capture() {
    OUTPUT_CAPTURE_STACK.with(|stack| stack.borrow_mut().push(String::new()));
}

pub(crate) fn end_output_capture() -> String {
    OUTPUT_CAPTURE_STACK.with(|stack| stack.borrow_mut().pop().unwrap_or_default())
}

fn output_capture_active() -> bool {
    OUTPUT_CAPTURE_STACK.with(|stack| !stack.borrow().is_empty())
}

fn record_captured_output(stdout: &str, stderr: &str, print_output: bool) {
    if print_output {
        print!("{}", stdout);
        eprint!("{}", stderr);
        drop(io::stdout().flush());
        drop(io::stderr().flush());
    }
    OUTPUT_CAPTURE_STACK.with(|stack| {
        if let Some(buffer) = stack.borrow_mut().last_mut() {
            buffer.push_str(stdout);
        }
    });
}

// Returns the exit code (-1 if no exit code found)
pub(crate) fn get_exit_code(exit_status: Result<ExitStatus, Error>, force: bool) -> i32 {
    match exit_status {
        Ok(code) => {
            if !code.success() {
                code.code().unwrap_or(-1)
            } else {
                0
            }
        }
        Err(error) => {
            if !force {
                error!("Error while executing command, error: {:#?}", error);
            }

            -1
        }
    }
}

pub(crate) fn get_exit_code_from_output(output: &io::Result<Output>, force: bool) -> i32 {
    match output {
        Ok(output_struct) => get_exit_code(Ok(output_struct.status), force),
        Err(error) => {
            if !force {
                error!("Error while executing command, error: {:#?}", error);
            }

            -1
        }
    }
}

/// Validates the exit code and if not 0 or unable to validate it, err
pub(crate) fn validate_exit_code(code: i32) -> Result<(), CargoMakeError> {
    if code == -1 {
        Err(CargoMakeError::ExitCodeValidation)
    } else if code != 0 {
        Err(CargoMakeError::ExitCodeError(code))
    } else {
        Ok(())
    }
}

fn is_silent() -> bool {
    let log_level = logger::get_log_level();
    is_silent_for_level(log_level)
}

fn is_silent_for_level(log_level: String) -> bool {
    let level = logger::get_level(&log_level);

    matches!(level, logger::LogLevel::ERROR | logger::LogLevel::OFF)
}

fn should_print_commands_by_default() -> bool {
    let log_level = logger::get_log_level();
    let level = logger::get_level(&log_level);

    match level {
        logger::LogLevel::OFF => false,
        _ => {
            if should_print_commands_for_level(log_level) {
                true
            } else {
                // if log level defaults to not printing the script commands
                // we also check if we are running in a CI env.
                // Users will not see the commands while CI builds will have the commands printed out.
                envmnt::is("CARGO_MAKE_CI")
            }
        }
    }
}

fn should_print_commands_for_level(log_level: String) -> bool {
    let level = logger::get_level(&log_level);

    matches!(level, logger::LogLevel::VERBOSE)
}

/// Runs the requested script text and returns its output.
pub(crate) fn run_script_get_output(
    script_lines: &[String],
    script_runner: Option<String>,
    cli_arguments: &[String],
    capture_output: bool,
    print_commands: Option<bool>,
) -> Result<(i32, String, String), ScriptError> {
    let silent = is_silent();
    let capture_assign = output_capture_active();
    let capture_output = capture_output || capture_assign;
    let mut options = ScriptOptions::new();
    options.runner = script_runner.clone();
    options.output_redirection = if silent {
        IoOptions::Null
    } else if capture_output {
        IoOptions::Pipe
    } else {
        IoOptions::Inherit
    };
    options.exit_on_error = true;
    options.print_commands = match print_commands {
        Some(bool_value) => bool_value,
        None => should_print_commands_by_default(),
    };

    if is_silent() {
        options.output_redirection = IoOptions::Pipe;
        options.print_commands = false;
    } else if !capture_output && envmnt::is("CARGO_MAKE_SCRIPT_FORCE_PIPE_STDIN") {
        options.input_redirection = IoOptions::Pipe;
    }

    let result = run_script::run(script_lines.join("\n").as_str(), cli_arguments, &options);
    if capture_assign {
        if let Ok((_, stdout, stderr)) = &result {
            record_captured_output(stdout, stderr, !silent);
        }
    }
    result
}

/// Runs the requested script text and panics in case of any script error.
pub(crate) fn run_script_get_exit_code(
    script_lines: &[String],
    script_runner: Option<String>,
    cli_arguments: &[String],
    validate: bool,
) -> Result<i32, CargoMakeError> {
    let output = run_script_get_output(script_lines, script_runner, cli_arguments, false, None);

    let exit_code = match output {
        Ok(output_struct) => output_struct.0,
        _ => -1,
    };

    if validate {
        validate_exit_code(exit_code)?;
    }

    Ok(exit_code)
}

/// Runs the requested command and return its output.
pub(crate) fn run_command_get_output(
    command_string: &str,
    args: &Option<Vec<String>>,
    capture_output: bool,
) -> io::Result<Output> {
    run_command_get_output_for_program(std::ffi::OsStr::new(command_string), args, capture_output)
}

fn run_command_get_output_for_program(
    program: &std::ffi::OsStr,
    args: &Option<Vec<String>>,
    capture_output: bool,
) -> io::Result<Output> {
    let ctrl_c_handling = UnstableFeature::CtrlCHandling.is_env_set();
    let silent = is_silent();
    let capture_assign = output_capture_active();
    let capture_output = capture_output || capture_assign;

    debug!("Execute Command: {}", program.to_string_lossy());
    let mut command = Command::new(program);

    match *args {
        Some(ref args_vec) => {
            command.args(args_vec);
        }
        None => debug!("No command args defined."),
    };

    command.stdin(Stdio::inherit());

    if silent && !capture_assign && !envmnt::is("CARGO_MAKE_COMMAND_FORCE_OUTPUT") {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    } else if ctrl_c_handling {
        if capture_output {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
        }
    } else if !capture_output {
        command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    }

    info!("Execute Command: {:?}", command);

    let output = if ctrl_c_handling {
        spawn_command(command)
    } else {
        command.output()
    };

    debug!("Output: {:#?}", output);

    if capture_assign {
        if let Ok(output_value) = &output {
            record_captured_output(
                &String::from_utf8_lossy(&output_value.stdout),
                &String::from_utf8_lossy(&output_value.stderr),
                !silent,
            );
        }
    }

    output
}

fn spawn_command(mut command: Command) -> io::Result<Output> {
    static CTRL_C_COUNT: AtomicU32 = AtomicU32::new(0);
    static SET_CTRL_C_HANDLER_ONCE: Once = Once::new();

    SET_CTRL_C_HANDLER_ONCE.call_once(|| {
        ctrlc::set_handler(|| {
            if CTRL_C_COUNT.fetch_add(1, Ordering::SeqCst) == 0 {
                info!("Shutting down...");
            }
        })
        .expect("Failed to set Ctrl+C handler.");
    });

    if CTRL_C_COUNT.load(Ordering::Relaxed) != 0 {
        Err(Error::other("Shutting down - cannot run the command."))?;
    }

    let mut process = command.spawn()?;
    let process_stdout = process.stdout.take();
    let process_stderr = process.stderr.take();

    let mut killing_process = false;

    Ok(loop {
        if !killing_process && CTRL_C_COUNT.load(Ordering::Relaxed) >= 2 {
            process.kill()?;
            killing_process = true;
        }

        if let Some(status) = process.try_wait()? {
            let mut stdout = Vec::new();
            if let Some(mut process_stdout) = process_stdout {
                process_stdout.read_to_end(&mut stdout)?;
            }

            let mut stderr = Vec::new();
            if let Some(mut process_stderr) = process_stderr {
                process_stderr.read_to_end(&mut stderr)?;
            }

            break Output {
                status,
                stdout,
                stderr,
            };
        } else {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    })
}

/// Runs the requested command and panics in case of any error.
pub(crate) fn run_command(
    command_string: &str,
    args: &Option<Vec<String>>,
    validate: bool,
) -> Result<i32, CargoMakeError> {
    run_command_for_program(std::ffi::OsStr::new(command_string), args, validate)
}

pub(crate) fn run_command_for_program(
    program: &std::ffi::OsStr,
    args: &Option<Vec<String>>,
    validate: bool,
) -> Result<i32, CargoMakeError> {
    let output = run_command_get_output_for_program(program, args, false);
    let exit_code = get_exit_code_from_output(&output, !validate);

    if validate {
        validate_exit_code(exit_code)?;
    }

    Ok(exit_code)
}

/// Runs the requested command and returns the stdout if exit code is valid.
pub(crate) fn run_command_get_output_string(
    command_string: &str,
    args: &Option<Vec<String>>,
) -> Option<String> {
    let output = run_command_get_output(command_string, args, true);

    let exit_code = get_exit_code_from_output(&output, true);

    if exit_code == 0 {
        match output {
            Ok(output_struct) => {
                let stdout = String::from_utf8_lossy(&output_struct.stdout).into_owned();
                Some(stdout)
            }
            Err(_) => None,
        }
    } else {
        None
    }
}

/// Runs the given task command.
pub(crate) fn run(
    step: &Step,
    command_override: Option<&std::ffi::OsStr>,
) -> Result<(), CargoMakeError> {
    let validate = !step.config.should_ignore_errors();

    match step.config.command {
        Some(ref command_string) => {
            let command_spec = match step.config.toolchain {
                Some(ref toolchain) => {
                    toolchain::wrap_command(toolchain, command_string, &step.config.args)
                }
                None => CommandSpec {
                    command: command_string.to_string(),
                    args: step.config.args.clone(),
                },
            };

            match command_override {
                Some(program) => {
                    run_command_for_program(program, &command_spec.args, validate)?;
                }
                None => {
                    run_command(&command_spec.command, &command_spec.args, validate)?;
                }
            }
        }
        None => debug!("No command defined."),
    };
    Ok(())
}

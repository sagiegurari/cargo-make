//! # log
//!
//! Initializes the global logger.
//!

#[cfg(test)]
#[path = "logger_test.rs"]
mod logger_test;

use crate::recursion_level;
use crate::types::FlowInfo;
use colored::{ColoredString, Colorize};
use log::{Level, LevelFilter};
use std::io::{stderr, stdout, Write};
use std::process::exit;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, PartialEq)]
/// The log levels
// Variant names intentionally match the conventional uppercase log-level
// names (verbose/info/error/off) used throughout the crate.
#[allow(clippy::upper_case_acronyms)]
pub(crate) enum LogLevel {
    VERBOSE,
    INFO,
    ERROR,
    OFF,
}

/// The logger options used to initialize the logger
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// The stream cargo-make log messages are written to
pub enum LogOutput {
    /// Standard output (legacy behavior)
    Stdout,
    /// Standard error (default)
    Stderr,
}

impl LogOutput {
    /// Parses stdout/stderr (case insensitive), None for any other value
    pub(crate) fn parse(value: &str) -> Option<LogOutput> {
        match value.trim().to_lowercase().as_str() {
            "stdout" => Some(LogOutput::Stdout),
            "stderr" => Some(LogOutput::Stderr),
            _ => None,
        }
    }
    /// Returns the stream name
    pub(crate) fn name(&self) -> &'static str {
        match self {
            LogOutput::Stdout => "stdout",
            LogOutput::Stderr => "stderr",
        }
    }
}

static LOG_TO_STDOUT: AtomicBool = AtomicBool::new(false);

/// Sets the stream used by subsequent log messages
pub(crate) fn set_log_output(output: LogOutput) {
    LOG_TO_STDOUT.store(matches!(output, LogOutput::Stdout), Ordering::Relaxed);
    envmnt::set("CARGO_MAKE_LOG_OUTPUT", output.name());
}

/// Returns the stream currently used by log messages
pub(crate) fn get_log_output() -> LogOutput {
    if LOG_TO_STDOUT.load(Ordering::Relaxed) {
        LogOutput::Stdout
    } else {
        LogOutput::Stderr
    }
}

/// Resolves log output by precedence: CLI, env, makefile config, global config, stderr.
/// Invalid values are ignored and resolution continues to the next source.
pub(crate) fn resolve_log_output(
    cli: Option<&str>,
    env: Option<&str>,
    makefile: Option<&str>,
    global: Option<&str>,
) -> LogOutput {
    for value in [cli, env, makefile, global].into_iter().flatten() {
        if let Some(output) = LogOutput::parse(value) {
            return output;
        }
    }
    LogOutput::Stderr
}

pub struct LoggerOptions {
    /// Name to prefix each log message
    pub name: String,
    /// The logger level name (verbose, info, error, off)
    pub level: String,
    /// True to printout colorful output
    pub color: bool,
    /// The stream to write log messages to
    pub output: LogOutput,
}

pub(crate) fn get_level(level_name: &str) -> LogLevel {
    match level_name {
        "verbose" => LogLevel::VERBOSE,
        "error" => LogLevel::ERROR,
        "off" => LogLevel::OFF,
        _ => LogLevel::INFO,
    }
}

/// Returns the current logger level name
pub(crate) fn get_log_level() -> String {
    if envmnt::is_equal("CARGO_MAKE_LOG_LEVEL", "off") {
        "off"
    } else if log_enabled!(Level::Debug) {
        "verbose"
    } else if log_enabled!(Level::Info) {
        "info"
    } else {
        "error"
    }
    .to_string()
}

fn get_name_for_filter(filter: &LevelFilter) -> String {
    let level = match filter {
        LevelFilter::Off => return "off".to_string(),
        LevelFilter::Debug => Level::Debug,
        LevelFilter::Warn => Level::Warn,
        LevelFilter::Error => Level::Error,
        _ => Level::Info,
    };

    get_name_for_level(&level)
}

fn get_name_for_level(level: &Level) -> String {
    match level {
        Level::Debug => "verbose".to_string(),
        Level::Warn => "warn".to_string(),
        Level::Error => "error".to_string(),
        _ => "info".to_string(),
    }
}

fn get_formatted_name(name: &str, use_color: bool) -> ColoredString {
    if use_color {
        name.bold()
    } else {
        name.normal()
    }
}

fn get_formatted_log_level(level: &Level, use_color: bool) -> ColoredString {
    let mut level_name = get_name_for_level(level);
    level_name = level_name.to_uppercase();

    if use_color {
        let fmt_value = match level {
            Level::Debug => level_name.cyan(),
            Level::Info => level_name.green(),
            Level::Warn => level_name.yellow(),
            Level::Error => level_name.red(),
            _ => level_name.normal(),
        };

        fmt_value.bold()
    } else {
        level_name.normal()
    }
}

pub(crate) fn should_reduce_output(flow_info: &FlowInfo) -> bool {
    match flow_info.config.config.reduce_output {
        Some(value) => value,
        None => !envmnt::is("CARGO_MAKE_CI"),
    }
}

/// Initializes the global logger.
///
/// # Arguments
///
/// * `level_name` - The log level name ('verbose', 'info', 'error', 'off')
pub(crate) fn init(options: &LoggerOptions) {
    set_log_output(options.output);
    let level_name = &options.level;
    let color = options.color;

    let level = get_level(level_name);

    let log_level = match level {
        LogLevel::VERBOSE => LevelFilter::Debug,
        LogLevel::INFO => LevelFilter::Info,
        LogLevel::ERROR => LevelFilter::Error,
        LogLevel::OFF => LevelFilter::Off,
    };
    let level_name_value = get_name_for_filter(&log_level);

    envmnt::set("CARGO_MAKE_LOG_LEVEL", &level_name_value);
    envmnt::set_bool("CARGO_MAKE_DISABLE_COLOR", !color);

    let recursion_lvl = recursion_level::get();
    let recursion_level_log = if recursion_lvl == 0 {
        "".to_string()
    } else {
        format!("[{}]", recursion_lvl)
    };

    let name_fmt = get_formatted_name(&options.name, color);

    let result = fern::Dispatch::new()
        .format(move |out, message, record| {
            let record_level = record.level();

            if cfg!(test) && record_level == LevelFilter::Error {
                panic!("test error flow: {}", message);
            }

            let record_level_fmt = get_formatted_log_level(&record_level, color);

            out.finish(format_args!(
                "[{}]{} {} - {}",
                name_fmt, recursion_level_log, record_level_fmt, message
            ));

            if record_level == Level::Error {
                warn!("Build Failed.");

                exit(1);
            }
        })
        .level(log_level)
        .chain(fern::Output::call(|record| {
            let text = record.args().to_string();
            if matches!(get_log_output(), LogOutput::Stdout) {
                let _unused = writeln!(stdout(), "{text}");
            } else {
                let _unused = writeln!(stderr(), "{text}");
            }
        }))
        .apply();

    if result.is_err() {
        eprintln!("Unable to setup logger.");
    }
}

//! Argument validation and process option parsing.

use super::*;

pub(crate) use levitas_std_util::{bytes_arg, integer_arg, string_arg, timeout_arg};
use levitas_std_util::{validate_name, validate_no_nul, validate_value};

pub(crate) fn program_arg<'a>(value: &'a Value, func: &str, what: &str) -> Result<&'a str, HostError> {
    let program = string_arg(value, func, what)?;
    if program.is_empty() {
        return Err(HostError::value(format!(
            "{}() {} must not be empty",
            func, what
        )));
    }
    validate_no_nul(program, func, what)?;
    Ok(program)
}

pub(crate) fn validate_env_name(name: &str, func: &str) -> Result<(), HostError> {
    validate_name(name, func, "option 'env' name")
}

pub(crate) fn validate_env_value(value: &str, func: &str) -> Result<(), HostError> {
    validate_value(value, func, "option 'env' value")
}

#[derive(Debug, Default)]
pub(crate) struct CommonOptions {
    pub(crate) cwd: Option<String>,
    pub(crate) env: Option<Vec<(String, String)>>,
    pub(crate) clear_env: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StdioMode {
    Pipe,
    Inherit,
    Null,
}

#[derive(Debug)]
pub(crate) struct ParsedOptions {
    pub(crate) args: Vec<String>,
    pub(crate) common: CommonOptions,
    pub(crate) stdin_data: Option<Vec<u8>>,
    pub(crate) timeout_ms: Option<u64>,
    pub(crate) check: bool,
    pub(crate) stdin_mode: StdioMode,
    pub(crate) stdout_mode: StdioMode,
    pub(crate) stderr_mode: StdioMode,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OptMode {
    Run,
    Shell,
    Spawn,
}

pub(crate) fn map_pairs<'a>(
    value: &'a Value,
    func: &str,
    what: &str,
) -> Result<&'a Vec<(Value, Value)>, HostError> {
    match value {
        Value::Map(_) => value
            .map_pairs()
            .map_err(|e| HostError::type_error(e)),
        other => Err(HostError::type_error(format!(
            "{}() {} must be a map, got {}",
            func,
            what,
            other.type_name()
        ))),
    }
}

pub(crate) fn parse_args(func: &str, value: &Value) -> Result<Vec<String>, HostError> {
    match value {
        Value::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                let text: &str = match item {
                    Value::Str(s) => s,
                    other => {
                        return Err(HostError::type_error(format!(
                            "{}() args[{}] must be a string, got {}",
                            func,
                            i,
                            other.type_name()
                        )));
                    }
                };
                validate_no_nul(text, func, &format!("args[{}]", i))?;
                out.push(text.to_owned());
            }
            Ok(out)
        }
        other => Err(HostError::type_error(format!(
            "{}() args must be a list, got {}",
            func,
            other.type_name()
        ))),
    }
}

pub(crate) fn parse_stdio_mode(func: &str, key: &str, value: &Value) -> Result<StdioMode, HostError> {
    let text: &str = match value {
        Value::Str(s) => s,
        other => {
            return Err(HostError::type_error(format!(
                "{}() option '{}' must be a string, got {}",
                func,
                key,
                other.type_name()
            )));
        }
    };
    match text {
        "pipe" => Ok(StdioMode::Pipe),
        "inherit" => Ok(StdioMode::Inherit),
        "null" => Ok(StdioMode::Null),
        _ => Err(HostError::value(format!(
            "{}() option '{}' must be \"pipe\", \"inherit\", or \"null\"",
            func, key
        ))),
    }
}

pub(crate) fn parse_options(
    func: &str,
    options: Option<&Value>,
    mode: OptMode,
    positional_args: bool,
) -> Result<ParsedOptions, HostError> {
    let mut parsed = ParsedOptions {
        args: Vec::new(),
        common: CommonOptions::default(),
        stdin_data: None,
        timeout_ms: None,
        check: false,
        stdin_mode: StdioMode::Pipe,
        stdout_mode: StdioMode::Pipe,
        stderr_mode: StdioMode::Pipe,
    };
    let Some(options) = options else {
        return Ok(parsed);
    };
    let pairs = map_pairs(options, func, "options")?;
    for (key_value, value) in pairs {
        let key: &str = match key_value {
            Value::Str(s) => s,
            other => {
                return Err(HostError::type_error(format!(
                    "{}() option names must be strings, got {}",
                    func,
                    other.type_name()
                )));
            }
        };
        match key {
            "args" if mode != OptMode::Shell => {
                if positional_args {
                    return Err(HostError::value(format!(
                        "{}() args cannot be given both positionally and in options",
                        func
                    )));
                }
                parsed.args = parse_args(func, value)?;
            }
            "cwd" => {
                let cwd = string_arg(value, func, "option 'cwd'")?;
                if cwd.is_empty() {
                    return Err(HostError::value(format!(
                        "{}() option 'cwd' must not be empty",
                        func
                    )));
                }
                validate_no_nul(cwd, func, "option 'cwd'")?;
                parsed.common.cwd = Some(cwd.to_owned());
            }
            "env" => {
                let pairs = map_pairs(value, func, "option 'env'")?;
                let mut env = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    let name: &str = match k {
                        Value::Str(s) => s,
                        other => {
                            return Err(HostError::type_error(format!(
                                "{}() option 'env' keys must be strings, got {}",
                                func,
                                other.type_name()
                            )));
                        }
                    };
                    validate_env_name(name, func)?;
                    let text: &str = match v {
                        Value::Str(s) => s,
                        other => {
                            return Err(HostError::type_error(format!(
                                "{}() option 'env' value for '{}' must be a string, got {}",
                                func,
                                name,
                                other.type_name()
                            )));
                        }
                    };
                    validate_env_value(text, func)?;
                    env.push((name.to_owned(), text.to_owned()));
                }
                parsed.common.env = Some(env);
            }
            "clear_env" => match value {
                Value::Bool(flag) => parsed.common.clear_env = *flag,
                other => {
                    return Err(HostError::type_error(format!(
                        "{}() option 'clear_env' must be a bool, got {}",
                        func,
                        other.type_name()
                    )));
                }
            },
            "stdin" => match mode {
                OptMode::Run | OptMode::Shell => {
                    parsed.stdin_data = match value {
                        Value::None => None,
                        Value::Str(s) => Some(s.as_bytes().to_vec()),
                        Value::Bytes(data) => Some(data.as_slice().to_vec()),
                        other => {
                            return Err(HostError::type_error(format!(
                                "{}() option 'stdin' must be a string, bytes, or none, got {}",
                                func,
                                other.type_name()
                            )));
                        }
                    };
                }
                OptMode::Spawn => {
                    parsed.stdin_mode = parse_stdio_mode(func, "stdin", value)?;
                }
            },
            "stdout" if mode == OptMode::Spawn => {
                parsed.stdout_mode = parse_stdio_mode(func, "stdout", value)?;
            }
            "stderr" if mode == OptMode::Spawn => {
                parsed.stderr_mode = parse_stdio_mode(func, "stderr", value)?;
            }
            "timeout_ms" if mode != OptMode::Spawn => {
                parsed.timeout_ms = Some(timeout_arg(value, func)?);
            }
            "check" if mode != OptMode::Spawn => match value {
                Value::Bool(flag) => parsed.check = *flag,
                other => {
                    return Err(HostError::type_error(format!(
                        "{}() option 'check' must be a bool, got {}",
                        func,
                        other.type_name()
                    )));
                }
            },
            _ => {
                return Err(HostError::value(format!(
                    "{}() unknown option '{}'",
                    func, key
                )));
            }
        }
    }
    Ok(parsed)
}

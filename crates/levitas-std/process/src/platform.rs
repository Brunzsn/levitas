//! Command configuration, process-group/tree termination, executable discovery, and platform helpers.

use super::*;

/// Run `f` while holding the process-wide environment lock shared with
/// `std.env`.
///
/// Every read of a process environment variable and every child spawn in this
/// crate must run inside this guard (or via `spawn_command`) so concurrent
/// script mutations across isolate threads cannot race them.
pub(crate) fn with_env_lock<R>(f: impl FnOnce() -> R) -> R {
    let _guard = levitas_std_util::lock_environment();
    f()
}

/// Spawn `command` while holding the shared process-wide environment lock.
///
/// `Command::spawn` snapshots the inherited environment and resolves the
/// program through `PATH`; guarding it prevents concurrent `std.env.set`/
/// `std.env.remove` calls from racing that snapshot on Unix.
pub(crate) fn spawn_command(command: &mut Command) -> std::io::Result<Child> {
    with_env_lock(|| command.spawn())
}

pub(crate) fn configure_command(command: &mut Command, common: &CommonOptions) {
    if let Some(cwd) = &common.cwd {
        command.current_dir(cwd);
    }
    if common.clear_env {
        command.env_clear();
    }
    if let Some(env) = &common.env {
        for (name, value) in env {
            command.env(name, value);
        }
    }
}

/// Put a Unix child in its own process group so a timeout or kill can take
/// down the whole process tree (including grandchildren such as the
/// `sleep` spawned by `sh -c`). No-op on Windows.
pub(crate) fn isolate_process_group(_command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        _command.process_group(0);
    }
}

/// Ask the OS to terminate the child's process tree. This is best-effort and
/// deliberately avoids a third-party dependency; direct `kill` via `Child`
/// remains the authoritative fallback. On Unix the child was started with
/// `process_group(0)`, so its PID is the process-group id. On Windows
/// `taskkill /T` walks the descendant tree. Without this, killing a shell
/// would leave grandchildren alive holding stdout/stderr pipes open and make
/// reader threads hang.
pub(crate) fn kill_process_tree(child: &mut Child) -> std::io::Result<()> {
    let pid = child.id();
    #[cfg(windows)]
    let tree_killed = {
        // SystemRoot is read under the same lock that guards spawning the
        // taskkill child, so concurrent std.env mutations cannot race either.
        let spawned = with_env_lock(|| {
            let taskkill = std::env::var_os("SystemRoot")
                .map(|root| PathBuf::from(root).join("System32").join("taskkill.exe"))
                .filter(|path| path.is_file())
                .unwrap_or_else(|| PathBuf::from("taskkill"));
            Command::new(taskkill)
                .arg("/F")
                .arg("/T")
                .arg("/PID")
                .arg(pid.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
        });
        spawned
            .and_then(|mut child| child.wait())
            .map(|status| status.success())
            .unwrap_or(false)
    };
    #[cfg(unix)]
    let tree_killed = {
        let kill_path = if Path::new("/bin/kill").is_file() {
            Some(PathBuf::from("/bin/kill"))
        } else if Path::new("/usr/bin/kill").is_file() {
            Some(PathBuf::from("/usr/bin/kill"))
        } else {
            None
        };
        let spawned = kill_path.and_then(|kill| {
            with_env_lock(|| {
                Command::new(kill)
                    .arg("-KILL")
                    .arg("--")
                    .arg(format!("-{}", pid))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
            })
            .ok()
        });
        spawned
            .and_then(|mut child| child.wait().ok())
            .map(|status| status.success())
            .unwrap_or(false)
    };
    #[cfg(not(any(windows, unix)))]
    let tree_killed = false;
    match child.kill() {
        Ok(()) => Ok(()),
        Err(_) if tree_killed => Ok(()),
        Err(e) => Err(e),
    }
}

/// Kill the child's process tree and reap the direct child. Reports an OS
/// error instead of blocking in `wait` when termination could not be
/// requested (the caller may still observe a natural exit via `try_wait`).
pub(crate) fn kill_and_wait(child: &mut Child, program: &str) -> Result<ExitStatus, HostError> {
    if let Err(e) = kill_process_tree(child) {
        if let Ok(Some(status)) = child.try_wait() {
            return Ok(status);
        }
        return Err(HostError::io(format!(
            "cannot kill '{}': {}",
            program, e
        )));
    }
    child
        .wait()
        .map_err(|e| HostError::io(format!("cannot wait for '{}': {}", program, e)))
}

pub(crate) fn stdio_for(mode: StdioMode) -> Stdio {
    match mode {
        StdioMode::Pipe => Stdio::piped(),
        StdioMode::Inherit => Stdio::inherit(),
        StdioMode::Null => Stdio::null(),
    }
}

pub(crate) fn candidate_is_executable(path: &Path) -> bool {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return false,
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(crate) fn path_has_separator(program: &str) -> bool {
    if program.contains('/') {
        return true;
    }
    #[cfg(windows)]
    {
        program.contains('\\') || program.contains(':')
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(windows)]
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

#[cfg(windows)]
fn parse_windows_extensions(raw: Option<std::ffi::OsString>) -> Vec<String> {
    let raw = raw
        .and_then(|value| value.into_string().ok())
        .unwrap_or_else(|| DEFAULT_PATHEXT.to_string());
    let mut extensions: Vec<String> = raw
        .split(';')
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part.starts_with('.') {
                part.to_string()
            } else {
                format!(".{}", part)
            }
        })
        .collect();
    if extensions.is_empty() {
        extensions = DEFAULT_PATHEXT.split(';').map(str::to_string).collect();
    }
    extensions
}

/// Environment inputs for one executable lookup, snapshotted while holding the
/// shared process-wide environment lock so lookups cannot race `std.env`
/// mutations and `PATH`/`PATHEXT` come from the same snapshot.
struct LookupEnvironment {
    path: Option<std::ffi::OsString>,
    #[cfg(windows)]
    extensions: Vec<String>,
}

#[cfg(windows)]
fn snapshot_lookup_environment() -> LookupEnvironment {
    with_env_lock(|| LookupEnvironment {
        path: std::env::var_os("PATH"),
        extensions: parse_windows_extensions(std::env::var_os("PATHEXT")),
    })
}

#[cfg(not(windows))]
fn snapshot_lookup_environment() -> LookupEnvironment {
    with_env_lock(|| LookupEnvironment {
        path: std::env::var_os("PATH"),
    })
}

fn find_executable_in_dir(
    dir: &Path,
    program: &str,
    env: &LookupEnvironment,
) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        // An explicit extension is tried verbatim; a bare name is resolved
        // through the PATHEXT snapshot (and also tried verbatim as a fallback).
        let has_extension = Path::new(program).extension().is_some();
        if has_extension {
            let path = dir.join(program);
            return candidate_is_executable(&path).then_some(path);
        }
        for extension in &env.extensions {
            let path = dir.join(format!("{}{}", program, extension));
            if candidate_is_executable(&path) {
                return Some(path);
            }
        }
        let path = dir.join(program);
        if candidate_is_executable(&path) {
            return Some(path);
        }
        None
    }
    #[cfg(not(windows))]
    {
        let _ = env;
        let path = dir.join(program);
        if candidate_is_executable(&path) {
            Some(path)
        } else {
            None
        }
    }
}

pub(crate) fn find_executable(program: &str) -> Option<PathBuf> {
    let env = snapshot_lookup_environment();
    if path_has_separator(program) {
        let path = Path::new(program);
        if candidate_is_executable(path) {
            return Some(path.to_path_buf());
        }
        #[cfg(windows)]
        if path.extension().is_none() {
            for extension in &env.extensions {
                let candidate = PathBuf::from(format!("{}{}", program, extension));
                if candidate_is_executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
        return None;
    }
    let path_var = env.path.as_ref()?;
    for dir in std::env::split_paths(path_var) {
        if let Some(found) = find_executable_in_dir(&dir, program, &env) {
            return Some(found);
        }
    }
    None
}

pub(crate) fn which_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let program = program_arg(&args[0], "which", "program")?;
    match find_executable(program) {
        None => Ok(Value::None),
        Some(path) => match path.into_os_string().into_string() {
            Ok(text) => Ok(Value::str_owned(text)),
            Err(_) => Err(HostError::io("executable path is not valid UTF-8")),
        },
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn explicit_extension_is_not_resolved_through_pathext() {
        let dir = std::env::temp_dir().join(format!(
            "levitas-which-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::fs::write(dir.join("foo.exe.bat"), b"@echo off\r\n").expect("write fixture");
        let env = snapshot_lookup_environment();
        assert_eq!(find_executable_in_dir(&dir, "foo.exe", &env), None);
        std::fs::remove_dir_all(&dir).expect("cleanup temp dir");
    }

    #[test]
    fn pathext_parse_handles_defaults_prefixes_and_empty_entries() {
        let defaults: Vec<String> = [".COM", ".EXE", ".BAT", ".CMD"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(parse_windows_extensions(None), defaults.clone());
        assert_eq!(
            parse_windows_extensions(Some(std::ffi::OsString::from(""))),
            defaults
        );
        assert_eq!(
            parse_windows_extensions(Some(std::ffi::OsString::from(" exe ; .BAT;;foo "))),
            vec![".exe".to_string(), ".BAT".to_string(), ".foo".to_string()]
        );
    }
}

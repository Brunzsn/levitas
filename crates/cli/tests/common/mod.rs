#![forbid(unsafe_code)]

// Shared integration-test harness. Each test binary compiles this module
// independently and uses a subset of the helpers, so helpers not exercised by
// every binary carry a targeted #[allow(dead_code)].

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct TempProject {
    pub dir: PathBuf,
}

impl TempProject {
    pub fn new(name: &str) -> TempProject {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "levitas-cli-{}-{}-{}",
            std::process::id(),
            name,
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp project");
        TempProject { dir }
    }

    pub fn write(&self, rel: &str, contents: &str) -> PathBuf {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&path, contents).expect("write file");
        path
    }

    #[allow(dead_code)] // Not every test binary uses the default entry helper.
    pub fn entry(&self) -> PathBuf {
        self.dir.join("main.lv")
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[allow(dead_code)] // Plugins tests spawn with a working directory; env tests set variables.
pub fn run_cli(args: &[&str], stdin_data: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lv"));
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    run_command(command, stdin_data)
}

#[allow(dead_code)] // Used by the plugin CLI tests to control the working directory.
pub fn run_cli_in(args: &[&str], cwd: &Path, stdin_data: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lv"));
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    run_command(command, stdin_data)
}

#[allow(dead_code)] // Used by env/process CLI tests that control child environment.
pub fn run_cli_with_env(args: &[&str], envs: &[(&str, &str)], removed: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lv"));
    command.args(args);
    for (key, value) in envs {
        command.env(key, value);
    }
    for key in removed {
        command.env_remove(key);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    run_command(command, None)
}

fn run_command(mut command: Command, stdin_data: Option<&str>) -> Output {
    let mut child = command.spawn().expect("spawn lv");
    if let Some(data) = stdin_data {
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(data.as_bytes())
            .expect("write stdin");
    }
    child.wait_with_output().expect("wait lv")
}

pub fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Escape arbitrary text as a Levitas string literal.
#[allow(dead_code)] // Used by process CLI tests; lv_path builds on it.
pub fn lv_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Render a filesystem path as a Levitas string literal.
#[allow(dead_code)] // Used by filesystem/process CLI tests.
pub fn lv_path(path: &Path) -> String {
    lv_string(&path.to_string_lossy())
}

use levitas_executor::Interpreter;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct TestOutcome {
    pub name: String,
    pub path: PathBuf,
    pub passed: bool,
    pub error: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct TestReport {
    pub outcomes: Vec<TestOutcome>,
}

impl TestReport {
    pub fn passed(&self) -> usize {
        self.outcomes.iter().filter(|o| o.passed).count()
    }

    pub fn failed(&self) -> usize {
        self.outcomes.iter().filter(|o| !o.passed).count()
    }

    pub fn total(&self) -> usize {
        self.outcomes.len()
    }

    pub fn all_passed(&self) -> bool {
        self.failed() == 0
    }
}

/// Run each test file in its own fresh interpreter environment.
pub fn run_files(files: &[PathBuf], filter: Option<&str>) -> TestReport {
    run_files_with_root(files, filter, None)
}

/// Run each test file with an explicit project root for imports
/// (SPEC 12.5: imports resolve from the project root).
pub fn run_files_with_root(files: &[PathBuf], filter: Option<&str>, root: Option<&Path>) -> TestReport {
    run_files_with_root_plugins(files, filter, root, true)
}

/// Run each test file with an explicit project root and dynamic native plugin
/// policy (SPEC 10.8: the official CLI enables plugins by default for `test`;
/// `--no-plugins` disables resolution against `<project-root>/src/`).
pub fn run_files_with_root_plugins(
    files: &[PathBuf],
    filter: Option<&str>,
    root: Option<&Path>,
    plugins_enabled: bool,
) -> TestReport {
    let mut outcomes = Vec::new();
    for path in files {
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("test")
            .to_string();
        if let Some(pattern) = filter {
            if !name.contains(pattern) {
                continue;
            }
        }
        outcomes.push(run_file_with_root_plugins(path, name, root, plugins_enabled));
    }
    TestReport { outcomes }
}

pub fn run_file(path: &Path, name: String) -> TestOutcome {
    run_file_with_root(path, name, None)
}

pub fn run_file_with_root(path: &Path, name: String, root: Option<&Path>) -> TestOutcome {
    run_file_with_root_plugins(path, name, root, true)
}

fn gate_test_file(
    path: &Path,
    root: Option<&Path>,
    plugins_enabled: bool,
) -> Result<levitas_types::CheckResult, String> {
    let effective_root = root
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let mut options = levitas_types::CheckOptions::new()
        .root(effective_root)
        .dynamic_plugins(plugins_enabled);
    if plugins_enabled {
        options = options.plugin_search_dir("src");
    }
    let result = levitas_types::check_file(path, &options);
    if !result.has_errors() {
        return Ok(result);
    }
    let diagnostics: Vec<String> = result
        .errors()
        .map(|diagnostic| diagnostic.render_with_notes())
        .collect();
    Err(diagnostics.join("\n"))
}

pub fn run_file_with_root_plugins(
    path: &Path,
    name: String,
    root: Option<&Path>,
    plugins_enabled: bool,
) -> TestOutcome {
    let result = (|| -> Result<(), String> {
        // Mandatory whole-graph compile gate (SPEC §4.13.7/§9.5/§12.5):
        // reject compile/type errors before any test file statement runs.
        // Execute the checked snapshot (entry statements and dependency
        // modules) rather than re-reading files from disk.
        let checked = gate_test_file(path, root, plugins_enabled)?;
        let entry = checked
            .entry_ids
            .first()
            .and_then(|id| checked.modules.get(*id))
            .ok_or_else(|| "internal error: compile gate returned no entry module".to_string())?;
        let stmts = entry.stmts.clone();
        let mut interp = Interpreter::new();
        if let Some(root) = root {
            interp.set_project_root(root.to_path_buf());
        }
        interp.set_host_async_driver(Some(std::sync::Arc::new(levitas_core::LazyTimerDriver::new())));
        interp.register_bundled_modules().map_err(|e| e)?;
        if plugins_enabled {
            interp.set_dynamic_plugin_loading(true);
            interp.add_plugin_search_dir(PathBuf::from("src"));
        }
        interp
            .run_with_snapshot(&stmts, checked.source_snapshot())
            .map_err(|e| e.to_string())?;
        Ok(())
    })();
    match result {
        Ok(()) => TestOutcome { name, path: path.to_path_buf(), passed: true, error: None },
        Err(error) => TestOutcome { name, path: path.to_path_buf(), passed: false, error: Some(error) },
    }
}

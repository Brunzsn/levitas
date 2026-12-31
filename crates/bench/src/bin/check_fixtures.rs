#![forbid(unsafe_code)]

//! Benchmark-side static checker for every checked-in Levitas fixture script.
//! Registers the bench-only `bench.host` native signature via
//! `CheckOptions::native_module` (it is intentionally not part of the compiler
//! catalog) and checks `crates/bench/fixtures/**` plus `lang-bench/**` with the
//! same project/plugin roots documented in `crates/bench/README.md`.

use levitas_bench::host::bench_host_signature;
use levitas_types::{check_file, CheckOptions};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/bench lives under the workspace root")
        .to_path_buf()
}

fn collect_lv(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_lv(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("lv") {
            out.push(path);
        }
    }
}

fn root_for(path: &Path, repo: &Path, plugin_root: &Path) -> PathBuf {
    let project_root = repo.join("crates").join("bench").join("fixtures").join("project");
    let scripts = repo.join("crates").join("bench").join("fixtures").join("scripts");
    if path.starts_with(&project_root)
        || path.starts_with(scripts.join("lang_modules"))
        || path == scripts.join("lang_isolate").join("spawn_module_function.lv")
    {
        return project_root;
    }
    if path.starts_with(scripts.join("lang_plugin")) {
        return plugin_root.to_path_buf();
    }
    repo.to_path_buf()
}

fn main() -> ExitCode {
    let repo = repo_root();
    let mut plugin_root = repo.join("target").join("lv-check-root");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--plugin-root" => {
                let Some(value) = args.next() else {
                    eprintln!("error: --plugin-root requires a directory");
                    return ExitCode::from(2);
                };
                plugin_root = PathBuf::from(value);
            }
            other => {
                eprintln!("error: unknown argument '{}'", other);
                return ExitCode::from(2);
            }
        }
    }

    let mut files = Vec::new();
    collect_lv(&repo.join("crates").join("bench").join("fixtures"), &mut files);
    collect_lv(&repo.join("lang-bench"), &mut files);
    files.sort();

    let mut failed = Vec::new();
    for path in &files {
        let root = root_for(path, &repo, &plugin_root);
        let options = CheckOptions::new()
            .root(root)
            .dynamic_plugins(true)
            .plugin_search_dir("src")
            .native_module(bench_host_signature());
        let result = check_file(path, &options);
        if result.has_errors() {
            let display = path.strip_prefix(&repo).unwrap_or(path).display();
            let diagnostics: Vec<String> = result
                .errors()
                .map(|d| d.render_with_notes())
                .collect();
            failed.push((display.to_string(), diagnostics));
        }
    }

    for (path, diagnostics) in &failed {
        println!("FAIL {}", path);
        for diagnostic in diagnostics {
            eprintln!("{}", diagnostic);
        }
    }
    println!(
        "checked {} fixture scripts: {} passed, {} failed",
        files.len(),
        files.len() - failed.len(),
        failed.len()
    );
    if failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

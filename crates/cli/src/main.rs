#![forbid(unsafe_code)]

#[cfg(feature = "lint")]
use levitas_diagnostics::Severity;
#[cfg(any(feature = "fmt", feature = "lint"))]
use levitas_diagnostics::SourceMap;
use levitas_executor::vm::disasm::DisasmStage;
use std::path::{Path, PathBuf};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        #[cfg(feature = "repl")]
        {
            return levitas_repl::run(VERSION);
        }
        #[cfg(not(feature = "repl"))]
        {
            return unavailable_command("repl");
        }
    }
    match args[0].as_str() {
        "--help" | "-h" | "help" => {
            if args.len() > 1 {
                usage_error();
                2
            } else {
                print_help();
                0
            }
        }
        "--version" | "-V" | "version" => {
            if args.len() > 1 {
                usage_error();
                2
            } else {
                println!("lv {}", VERSION);
                0
            }
        }
        "check" => cmd_check(&args[1..]),
        "build" => cmd_build(&args[1..]),
        "run" => cmd_run(&args[1..]),
        #[cfg(feature = "repl")]
        "repl" => cmd_repl(&args[1..]),
        #[cfg(not(feature = "repl"))]
        "repl" => unavailable_command("repl"),
        #[cfg(feature = "lint")]
        "lint" => cmd_lint(&args[1..]),
        #[cfg(not(feature = "lint"))]
        "lint" => unavailable_command("lint"),
        #[cfg(feature = "test")]
        "test" => cmd_test(&args[1..]),
        #[cfg(not(feature = "test"))]
        "test" => unavailable_command("test"),
        #[cfg(feature = "fmt")]
        "fmt" => cmd_fmt(&args[1..]),
        #[cfg(not(feature = "fmt"))]
        "fmt" => unavailable_command("fmt"),
        "disasm" => cmd_disasm(&args[1..]),
        first if !first.starts_with('-') => cmd_run(&args),
        _ => {
            usage_error();
            2
        }
    }
}

fn print_help() {
    println!("lv {} - a small interpreted language (value semantics, copy-on-write)\n", VERSION);
    println!("Usage:");
    #[cfg(feature = "repl")]
    println!("  lv                                   start the interactive REPL");
    println!("  lv check [--root DIR] [--no-plugins] [paths...]");
    println!("  lv build [--root DIR] [--no-plugins] [paths...]");
    println!("  lv run [--root DIR] [--no-plugins] [--] <file.lv> [args...]");
    println!("  lv <file.lv> [args...]               shorthand for 'lv run <file.lv> [args...]'");
    #[cfg(feature = "repl")]
    println!("  lv repl [--root DIR] [--no-plugins]");
    #[cfg(feature = "lint")]
    println!("  lv lint [--root DIR] [--deny-warnings] [paths...]");
    #[cfg(feature = "test")]
    println!("  lv test [--root DIR] [--no-plugins] [paths...] [--filter PATTERN]");
    #[cfg(feature = "fmt")]
    println!("  lv fmt [--root DIR] [--check] [paths...]");
    println!("  lv disasm [--root DIR] [--stage hir|ssa|lir|bytecode] <paths...> (diagnostic IR/bytecode dump)");
    println!("  lv --help | -h");
    println!("  lv --version | -V");
}

#[cfg(not(all(feature = "fmt", feature = "lint", feature = "repl", feature = "test")))]
fn unavailable_command(name: &str) -> i32 {
    eprintln!("error: '{}' is not available in this build", name);
    2
}

fn usage_error() {
    eprintln!(
        "usage: lv [check|build|run|repl|lint|test|fmt|disasm] ... | --help | --version"
    );
}

fn missing_value(flag: &str) -> i32 {
    eprintln!("error: missing value for '{}'", flag);
    usage_error();
    2
}

fn unknown_option(option: &str) -> i32 {
    eprintln!("error: unknown option '{}'", option);
    usage_error();
    2
}

fn run_file(path: &Path, script_args: Vec<String>, root_override: Option<PathBuf>, plugins_enabled: bool) -> i32 {
    // The CLI is an embedder of the public 'levitas' crate: it enables
    // every bundled module (via the stdlib bundled registry), passes
    // script arguments and the project root through
    // the builder, and renders uncaught errors as in SPEC 11.1 via the
    // embedding error report.
    let mut builder = levitas::Interpreter::builder()
        .enable_all_bundled_modules()
        // Lazy std timer driver (SPEC 10.5/13.3): creates its thread only
        // when a std.time.sleep (or other timer wakeup) is scheduled.
        .host_async_driver(std::sync::Arc::new(levitas::LazyTimerDriver::new()))
        .args(script_args);
    if plugins_enabled {
        // Official CLI default (SPEC 10.8): dynamic plugins resolve from
        // <project-root>/src/ (relative search dir resolved at lookup time).
        builder = builder.plugin_search_dir("src");
    } else {
        builder = builder.disable_dynamic_plugins();
    }
    if let Some(root) = root_override {
        builder = builder.project_root(root);
    }
    let mut interp = match builder.build() {
        Ok(interp) => interp,
        Err(e) => {
            eprintln!("error: {}", e);
            return 1;
        }
    };
    match interp.run_file(path) {
        Ok(()) => 0,
        Err(report) => {
            eprintln!("{}", report);
            1
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Run,
    Check,
    Build,
    Repl,
    Disasm,
    Lint,
    Test,
    Fmt,
}

struct ParsedCommand {
    root: Option<PathBuf>,
    plugins_enabled: bool,
    deny_warnings: bool,
    filter: Option<String>,
    check_only: bool,
    disasm_stage: Option<DisasmStage>,
    paths: Vec<String>,
    file: Option<String>,
    script_args: Vec<String>,
}

impl Default for ParsedCommand {
    fn default() -> Self {
        ParsedCommand {
            root: None,
            plugins_enabled: true,
            deny_warnings: false,
            filter: None,
            check_only: false,
            disasm_stage: None,
            paths: Vec::new(),
            file: None,
            script_args: Vec::new(),
        }
    }
}

fn parse_command_args(command: Command, rest: &[String]) -> Result<ParsedCommand, i32> {
    let mut parsed = ParsedCommand::default();
    let takes_paths = matches!(command, Command::Disasm | Command::Lint | Command::Test | Command::Fmt | Command::Check | Command::Build);
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        match arg {
            "--root" => {
                i += 1;
                let Some(value) = rest.get(i) else {
                    return Err(missing_value("--root"));
                };
                parsed.root = Some(PathBuf::from(value));
            }
            "--no-plugins" if matches!(command, Command::Run | Command::Repl | Command::Test | Command::Check | Command::Build) => {
                parsed.plugins_enabled = false;
            }
            "--deny-warnings" if command == Command::Lint => parsed.deny_warnings = true,
            "--check" if command == Command::Fmt => parsed.check_only = true,
            "--filter" if command == Command::Test => {
                i += 1;
                let Some(value) = rest.get(i) else {
                    return Err(missing_value("--filter"));
                };
                parsed.filter = Some(value.clone());
            }
            "--stage" if command == Command::Disasm => {
                i += 1;
                let Some(value) = rest.get(i) else {
                    return Err(missing_value("--stage"));
                };
                let Some(stage) = DisasmStage::parse(value) else {
                    eprintln!(
                        "error: unknown disasm stage '{}' (expected hir, ssa, lir, or bytecode)",
                        value
                    );
                    usage_error();
                    return Err(2);
                };
                parsed.disasm_stage = Some(stage);
            }
            "--" if command == Command::Run => {
                i += 1;
                let Some(value) = rest.get(i) else {
                    usage_error();
                    return Err(2);
                };
                parsed.file = Some(value.clone());
                parsed.script_args = rest[i + 1..].to_vec();
                break;
            }
            "--" if takes_paths => {
                parsed.paths.extend(rest[i + 1..].iter().cloned());
                break;
            }
            arg if arg.starts_with('-') => return Err(unknown_option(arg)),
            arg if command == Command::Run => {
                parsed.file = Some(arg.to_string());
                parsed.script_args = rest[i + 1..].to_vec();
                break;
            }
            arg if takes_paths => parsed.paths.push(arg.to_string()),
            arg => return Err(unknown_option(arg)),
        }
        i += 1;
    }
    Ok(parsed)
}

fn resolve_tool_root(explicit: Option<PathBuf>, paths: &[String]) -> PathBuf {
    if let Some(root) = explicit {
        return root;
    }
    if let Some(first) = paths.first() {
        let path = PathBuf::from(first);
        let abs = if path.is_absolute() {
            path
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(path)
        };
        let mut dir = if abs.is_dir() { abs.clone() } else { abs.parent().unwrap_or(std::path::Path::new(".")).to_path_buf() };
        loop {
            if dir.join("levitas.toml").is_file() {
                return dir;
            }
            let Some(parent) = dir.parent() else { break };
            if parent == dir {
                break;
            }
            dir = parent.to_path_buf();
        }
    }
    resolve_root(None)
}

fn print_type_diagnostics(result: &levitas_types::CheckResult) {
    for diagnostic in &result.diagnostics {
        eprintln!("{}", diagnostic.render_with_notes());
    }
}

fn cmd_check(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Check, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let root = resolve_tool_root(parsed.root, &parsed.paths);
    let files = match gather_files(&parsed.paths, &root, false) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let options = levitas_types::CheckOptions::new()
        .root(root)
        .dynamic_plugins(parsed.plugins_enabled)
        .plugin_search_dirs(if parsed.plugins_enabled {
            vec![PathBuf::from("src")]
        } else {
            Vec::new()
        })
        .native_modules(levitas::bundled_modules());
    let result = levitas_types::check_files(&files, &options);
    print_type_diagnostics(&result);
    if result.has_errors() { 1 } else { 0 }
}

fn checked_module_slot_map(
    names: &[String],
    table: &str,
    module: &levitas_types::CheckedModule,
) -> Result<std::collections::HashMap<String, u32>, String> {
    let mut slots = std::collections::HashMap::with_capacity(names.len());
    for (i, name) in names.iter().enumerate() {
        let Some(slot) = levitas_executor::vm::ir::module_slot_from_index(i) else {
            return Err(format!(
                "module '{}' has too many {} bindings to encode (32-bit module slot limit exceeded)",
                module.dotted, table
            ));
        };
        slots.insert(name.clone(), slot);
    }
    Ok(slots)
}

fn cmd_build(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Build, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let root = resolve_tool_root(parsed.root, &parsed.paths);
    let files = match gather_files(&parsed.paths, &root, false) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let options = levitas_types::CheckOptions::new()
        .root(root)
        .dynamic_plugins(parsed.plugins_enabled)
        .plugin_search_dirs(if parsed.plugins_enabled {
            vec![PathBuf::from("src")]
        } else {
            Vec::new()
        })
        .native_modules(levitas::bundled_modules());
    let result = levitas_types::check_files(&files, &options);
    print_type_diagnostics(&result);
    if result.has_errors() {
        return 1;
    }
    // Full front end plus HIR -> SSA -> LIR -> verified CoreProto pipeline.
    // No artifacts are written in this pivot release (SPEC §12.1).
    for module in &result.modules {
        if module.kind != levitas_types::ModuleKind::Source {
            continue;
        }
        let display = module
            .path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<source>".to_string());
        let globals = match checked_module_slot_map(&module.own_bindings, "global", module) {
            Ok(slots) => slots,
            Err(message) => {
                eprintln!("{}:1:1: error: {}", display, message);
                return 1;
            }
        };
        let import_slots =
            match checked_module_slot_map(&module.import_bindings, "import", module) {
                Ok(slots) => slots,
                Err(message) => {
                    eprintln!("{}:1:1: error: {}", display, message);
                    return 1;
                }
            };
        let imports: std::collections::HashSet<String> =
            module.import_bindings.iter().cloned().collect();
        let mut namespace_imports: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for (binding, dep) in &module.namespace_imports {
            namespace_imports.insert(binding.clone(), *dep);
        }
        let mut module_export_slots: std::collections::HashMap<usize, std::collections::HashMap<String, u32>> =
            std::collections::HashMap::new();
        for (_, dep) in &module.namespace_imports {
            if let Some(dep_module) = result.modules.get(*dep) {
                let slots = match checked_module_slot_map(
                    &dep_module.export_names,
                    "export",
                    dep_module,
                ) {
                    Ok(slots) => slots,
                    Err(message) => {
                        eprintln!("{}:1:1: error: {}", display, message);
                        return 1;
                    }
                };
                module_export_slots.insert(*dep, slots);
            }
        }
        let ctx = levitas_executor::vm::ModuleContext {
            module_identity: module.dotted.clone(),
            globals,
            imports,
            import_slots,
            namespace_imports,
            module_export_slots,
            dynamic: false,
            mutable_globals: false,
        };
        let options = levitas_executor::vm::RootOptions::default();
        if let Err(error) = levitas_executor::vm::ir::compile::compile_program_at(
            &module.stmts,
            &ctx,
            options,
            0,
        ) {
            eprintln!(
                "{}:1:1: error: internal compile error: {}",
                display,
                error.msg()
            );
            return 1;
        }
    }
    0
}

fn cmd_run(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Run, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let Some(file) = parsed.file else {
        usage_error();
        return 2;
    };
    run_file(Path::new(&file), parsed.script_args, parsed.root, parsed.plugins_enabled)
}

#[cfg(feature = "repl")]
fn cmd_repl(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Repl, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    levitas_repl::run_with_root_plugins(VERSION, parsed.root, parsed.plugins_enabled)
}

fn resolve_root(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(root) = explicit {
        return root;
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut dir = Some(cwd.as_path());
        while let Some(d) = dir {
            if d.join("levitas.toml").is_file() {
                return d.to_path_buf();
            }
            dir = d.parent();
        }
        return cwd;
    }
    PathBuf::from(".")
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>, wanted: fn(&Path, &str) -> bool) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if name.starts_with('.') || name == "target" {
                continue;
            }
            collect_files(&path, out, wanted);
        } else if wanted(&path, &name) {
            out.push(path);
        }
    }
}

fn is_lv_file(path: &Path, _name: &str) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("lv")
}

fn is_test_file(_path: &Path, name: &str) -> bool {
    name.ends_with("_test.lv")
}

fn gather_files(paths: &[String], root: &Path, test_only: bool) -> Result<Vec<PathBuf>, String> {
    let wanted: fn(&Path, &str) -> bool = if test_only { is_test_file } else { is_lv_file };
    let mut out = Vec::new();
    if paths.is_empty() {
        let base = if test_only && root.join("tests").is_dir() {
            root.join("tests")
        } else {
            root.to_path_buf()
        };
        collect_files(&base, &mut out, wanted);
    } else {
        for raw in paths {
            let path = PathBuf::from(raw);
            if !path.exists() {
                return Err(format!("path does not exist: '{}'", raw));
            }
            if path.is_dir() {
                collect_files(&path, &mut out, wanted);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn cmd_disasm(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Disasm, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    if parsed.paths.is_empty() {
        eprintln!("error: disasm needs at least one file");
        usage_error();
        return 2;
    }
    let stage = parsed.disasm_stage.unwrap_or(DisasmStage::Bytecode);
    let root = resolve_tool_root(parsed.root, &parsed.paths);
    let files = match gather_files(&parsed.paths, &root, false) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    // Diagnostic disassembly still runs the compile gate first (SPEC §12.1).
    let check_options = levitas_types::CheckOptions::new()
        .root(root.clone())
        .dynamic_plugins(true)
        .plugin_search_dirs(vec![PathBuf::from("src")])
        .native_modules(levitas::bundled_modules());
    let checked = levitas_types::check_files(&files, &check_options);
    print_type_diagnostics(&checked);
    if checked.has_errors() {
        return 1;
    }
    let mut failed = false;
    for (file_idx, file) in files.iter().enumerate() {
        let display = file.display().to_string();
        let source = match std::fs::read_to_string(file) {
            Ok(source) => source,
            Err(e) => {
                eprintln!("error: cannot read '{}': {}", display, e);
                failed = true;
                continue;
            }
        };
        let stmts = match levitas_syntax::parse_source(&source) {
            Ok(stmts) => stmts,
            Err(e) => {
                eprintln!("error: {}:{}", display, e);
                failed = true;
                continue;
            }
        };
        let rendered =
            match levitas_executor::vm::disasm::disassemble_for_source(&stmts, stage) {
                Ok(text) => text,
                Err(e) => {
                    eprintln!("error: {}: {}", display, e);
                    failed = true;
                    continue;
                }
            };
        if files.len() > 1 {
            if file_idx > 0 {
                println!();
            }
            println!("// ==== {} ====", display);
        }
        print!("{}", rendered);
    }
    if failed { 1 } else { 0 }
}

#[cfg(feature = "lint")]
fn cmd_lint(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Lint, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let root = resolve_root(parsed.root.clone());
    let files = match gather_files(&parsed.paths, &root, false) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let mut failed = false;
    let mut syntax_ok_files = Vec::new();
    for file in &files {
        let display = file.display().to_string();
        let source = match std::fs::read_to_string(file) {
            Ok(source) => source,
            Err(e) => {
                eprintln!("error: cannot read '{}': {}", display, e);
                failed = true;
                continue;
            }
        };
        let source_map = SourceMap::new(&source);
        let diagnostics = levitas_lint::lint_source(&source);
        let has_syntax_error = diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error);
        if !has_syntax_error {
            syntax_ok_files.push(file.clone());
        }
        for diagnostic in &diagnostics {
            eprintln!("{}", diagnostic.render(&display, &source_map));
            if diagnostic.severity == Severity::Error
                || (parsed.deny_warnings && diagnostic.severity == Severity::Warning)
            {
                failed = true;
            }
        }
    }
    // Lint only owns syntax and style/quality findings. When the underlying
    // program has compile-gate errors, point the user at `lv check` instead
    // of claiming full verification here. Dynamic plugins stay disabled so
    // lint never loads them.
    if !syntax_ok_files.is_empty() {
        let mut options = levitas_types::CheckOptions::new().dynamic_plugins(false);
        if let Some(root) = parsed.root.clone() {
            options = options.root(root);
        }
        let checked = levitas_types::check_files(&syntax_ok_files, &options);
        if checked.has_errors() {
            eprintln!(
                "note: lint checks syntax and style only; run 'lv check' for full type verification"
            );
        }
    }
    if failed { 1 } else { 0 }
}

#[cfg(feature = "test")]
fn cmd_test(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Test, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let root = resolve_root(parsed.root);
    let files = match gather_files(&parsed.paths, &root, true) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    if files.is_empty() {
        eprintln!("error: no tests found");
        return 1;
    }
    let report = levitas_test::run_files_with_root_plugins(
        &files,
        parsed.filter.as_deref(),
        Some(&root),
        parsed.plugins_enabled,
    );
    for outcome in &report.outcomes {
        if outcome.passed {
            println!("ok   {}", outcome.name);
        } else {
            println!("FAIL {}", outcome.name);
            if let Some(error) = &outcome.error {
                eprintln!("     {}", error);
            }
        }
    }
    println!();
    println!("{} passed, {} failed", report.passed(), report.failed());
    if report.total() == 0 || !report.all_passed() { 1 } else { 0 }
}

#[cfg(feature = "fmt")]
fn cmd_fmt(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Fmt, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let root = resolve_root(parsed.root);
    let files = match gather_files(&parsed.paths, &root, false) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let mut failed = false;
    let mut would_change = false;
    for file in files {
        let display = file.display().to_string();
        let source = match std::fs::read_to_string(&file) {
            Ok(source) => source,
            Err(e) => {
                eprintln!("error: cannot read '{}': {}", display, e);
                failed = true;
                continue;
            }
        };
        let source_map = SourceMap::new(&source);
        match levitas_fmt::format_source(&source) {
            Ok(formatted) => {
                if formatted != source {
                    if parsed.check_only {
                        println!("{}", display);
                        would_change = true;
                    } else if let Err(e) = std::fs::write(&file, formatted) {
                        eprintln!("error: cannot write '{}': {}", display, e);
                        failed = true;
                    }
                }
            }
            Err(diagnostic) => {
                eprintln!("{}", diagnostic.render(&display, &source_map));
                failed = true;
            }
        }
    }
    if failed || (parsed.check_only && would_change) { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_module_slot_map_preserves_slots_beyond_u16() {
        let result = levitas_types::check_source(
            "function f() -> none { print(1) }\n",
            &levitas_types::CheckOptions::new(),
        );
        assert!(!result.has_errors());
        let module = &result.modules[0];
        let names: Vec<String> = (0..=65_536usize).map(|i| format!("g{i:06}")).collect();
        let slots = checked_module_slot_map(&names, "global", module).expect("slot map");
        assert_eq!(slots.get("g000000"), Some(&0));
        assert_eq!(slots.get("g065536"), Some(&65_536));
    }
}

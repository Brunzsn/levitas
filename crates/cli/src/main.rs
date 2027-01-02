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
        "add" => cmd_add(&args[1..]),
        "remove" => cmd_remove(&args[1..]),
        "install" => cmd_install(&args[1..]),
        "update" => cmd_update(&args[1..]),
        "publish" => cmd_publish(&args[1..]),
        "yank" => cmd_yank(&args[1..]),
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
    println!("  lv check [--root DIR] [--no-native] [paths...]");
    println!("  lv build [--root DIR] [--no-native] [entry.lv | paths...]");
    println!("  lv run [--root DIR] [--no-native] [--] <file.lv> [args...]");
    println!("  lv <file.lv> [args...]               shorthand for 'lv run <file.lv> [args...]'");
    #[cfg(feature = "repl")]
    println!("  lv repl [--root DIR] [--no-native]");
    #[cfg(feature = "lint")]
    println!("  lv lint [--root DIR] [--deny-warnings] [paths...]");
    #[cfg(feature = "test")]
    println!("  lv test [--root DIR] [--no-native] [paths...] [--filter PATTERN]");
    #[cfg(feature = "fmt")]
    println!("  lv fmt [--root DIR] [--check] [paths...]");
    println!("  lv disasm [--root DIR] [--stage hir|ssa|lir|bytecode] <paths...> (diagnostic IR/bytecode dump)");
    println!("  lv add [--root DIR] [--registry NAME] <plugin>[@REQ | --path DIR]");
    println!("  lv remove [--root DIR] <alias>");
    println!("  lv install [--root DIR] [--offline] [--locked | --frozen]");
    println!("  lv update [--root DIR] [plugin...]");
    println!("  lv publish [--root DIR] [--registry NAME] [--dry-run]");
    println!("  lv yank [--root DIR] [--registry NAME] <name>@<version>");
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
        "usage: lv [check|build|run|repl|lint|test|fmt|disasm|add|remove|install|update|publish|yank] ... | --help | --version"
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
        // Official CLI default (SPEC 10.8/§14): compiled plugin modules are
        // loaded lazily when imported through manifest-declared dependencies;
        // there are no implicit plugin search directories.
        builder = builder.dynamic_plugins(true);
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
    Add,
    Remove,
    Install,
    Update,
    Publish,
    Yank,
}

struct ParsedCommand {
    root: Option<PathBuf>,
    plugins_enabled: bool,
    deny_warnings: bool,
    filter: Option<String>,
    check_only: bool,
    disasm_stage: Option<DisasmStage>,
    registry: Option<String>,
    dep_path: Option<String>,
    offline: bool,
    locked: bool,
    frozen: bool,
    dry_run: bool,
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
            registry: None,
            dep_path: None,
            offline: false,
            locked: false,
            frozen: false,
            dry_run: false,
            paths: Vec::new(),
            file: None,
            script_args: Vec::new(),
        }
    }
}

fn parse_command_args(command: Command, rest: &[String]) -> Result<ParsedCommand, i32> {
    let mut parsed = ParsedCommand::default();
    let takes_paths = matches!(
        command,
        Command::Disasm
            | Command::Lint
            | Command::Test
            | Command::Fmt
            | Command::Check
            | Command::Build
            | Command::Add
            | Command::Remove
            | Command::Update
            | Command::Yank
    );
    let is_dep_command = matches!(
        command,
        Command::Add
            | Command::Remove
            | Command::Install
            | Command::Update
            | Command::Publish
            | Command::Yank
    );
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
            "--no-native" | "--no-plugins"
                if matches!(command, Command::Run | Command::Repl | Command::Test | Command::Check | Command::Build) =>
            {
                parsed.plugins_enabled = false;
            }
            "--offline" if is_dep_command => parsed.offline = true,
            "--locked" if is_dep_command => parsed.locked = true,
            "--frozen" if is_dep_command => {
                parsed.frozen = true;
                parsed.offline = true;
                parsed.locked = true;
            }
            "--registry" if matches!(command, Command::Add | Command::Publish | Command::Yank) => {
                i += 1;
                let Some(value) = rest.get(i) else {
                    return Err(missing_value("--registry"));
                };
                parsed.registry = Some(value.clone());
            }
            "--path" if command == Command::Add => {
                i += 1;
                let Some(value) = rest.get(i) else {
                    return Err(missing_value("--path"));
                };
                parsed.dep_path = Some(value.clone());
            }
            "--dry-run" if command == Command::Publish => parsed.dry_run = true,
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
    if let Err(message) = validate_root_manifest(&root) {
        eprintln!("error: {}", message);
        return 1;
    }
    let options = levitas_types::CheckOptions::new()
        .root(root)
        .dynamic_plugins(parsed.plugins_enabled)
        .native_modules(levitas::bundled_modules());
    let result = levitas_types::check_files(&files, &options);
    print_type_diagnostics(&result);
    if result.has_errors() { 1 } else { 0 }
}

#[allow(dead_code)]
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

fn load_root_manifest(root: &Path) -> Result<Option<levitas_project::Manifest>, String> {
    let manifest_path = root.join("levitas.toml");
    if !manifest_path.is_file() {
        return Ok(None);
    }
    let manifest = levitas_project::Manifest::load(root)?;
    if let Some(info) = manifest.plugin() {
        levitas_project::check_plugin_manifest_compat(
            info,
            &levitas_project::compiler_version(),
        )?;
    }
    Ok(Some(manifest))
}

fn validate_root_manifest(root: &Path) -> Result<(), String> {
    load_root_manifest(root).map(|_| ())
}

fn plugin_compile_gate(root: &Path, native_enabled: bool) -> Result<(), String> {
    let files = gather_files(&[], root, false)?;
    let options = levitas_types::CheckOptions::new()
        .root(root.to_path_buf())
        .dynamic_plugins(native_enabled)
        .native_modules(levitas::bundled_modules());
    let result = levitas_types::check_files(&files, &options);
    if result.has_errors() {
        let rendered: Vec<String> = result
            .errors()
            .map(|d| d.render_with_notes())
            .collect();
        return Err(rendered.join("\n"));
    }
    Ok(())
}

fn validate_plugin_native(
    manifest: &levitas_project::Manifest,
    info: &levitas_project::PluginInfo,
    native_enabled: bool,
) -> Result<(), String> {
    if !native_enabled {
        return Ok(());
    }
    let root = &manifest.dir;
    let prebuilt_host = root
        .join("prebuilt")
        .join(levitas_project::host_target_triple());
    let mut libraries: Vec<PathBuf> = Vec::new();
    if prebuilt_host.is_dir() {
        libraries = levitas_project::list_plugin_libraries(&prebuilt_host);
    }
    if libraries.is_empty() {
        if root.join("native").join("Cargo.toml").is_file() {
            return Err(format!(
                "native crate compilation during lv build is under construction; place prebuilt artifacts under prebuilt/{}/",
                levitas_project::host_target_triple()
            ));
        }
        return Ok(());
    }
    for library in libraries {
        let module = levitas_plugin_loader::PluginModule::load_with_display(
            &library,
            &info.name,
        )
        .map_err(|e| e.message().to_string())?;
        let declared = module.name().to_string();
        let rel_segments: Vec<String> = if declared == info.name {
            Vec::new()
        } else if let Some(rest) = declared.strip_prefix(&format!("{}.", info.name)) {
            rest.split('.').map(str::to_string).collect()
        } else {
            vec![declared.clone()]
        };
        let display = if rel_segments.is_empty() {
            info.name.clone()
        } else {
            format!("{}.{}", info.name, rel_segments.join("."))
        };
        let source_path = if rel_segments.is_empty() {
            root.join(info.root_file())
        } else {
            let mut p = root.clone();
            for seg in &rel_segments[..rel_segments.len() - 1] {
                p.push(seg);
            }
            p.push(format!("{}.lv", rel_segments.last().unwrap()));
            p
        };
        if source_path.is_file() {
            return Err(format!(
                "native module '{}' collides with source module in each plugin namespace",
                display
            ));
        }
        let public = rel_segments.iter().all(|seg| !seg.starts_with('_'));
        levitas_project::validate_public_native_exports(&module, &display, public)?;
    }
    Ok(())
}

fn prepare_plugin_build(
    root: &Path,
    native_enabled: bool,
) -> Result<(levitas_project::Manifest, levitas_project::PluginInfo, Vec<u8>, String, String), String> {
    let manifest = levitas_project::Manifest::load(root)?;
    let Some(info) = manifest.plugin().cloned() else {
        return Err("project is not a plugin project".to_string());
    };
    levitas_project::check_plugin_manifest_compat(
        &info,
        &levitas_project::compiler_version(),
    )?;
    levitas_project::ResolvedProject::load(root, &levitas_project::compiler_version())?;
    plugin_compile_gate(root, native_enabled)?;
    validate_plugin_native(&manifest, &info, native_enabled)?;
    let (bytes, filename, checksum) =
        levitas_project::build_plugin_tarball(root, &info)?;
    Ok((manifest, info, bytes, filename, checksum))
}

fn cmd_build(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Build, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let root = resolve_tool_root(parsed.root, &parsed.paths);
    let manifest = match load_root_manifest(&root) {
        Ok(manifest) => manifest,
        Err(message) => {
            eprintln!("error: {}", message);
            return 1;
        }
    };
    if manifest.as_ref().is_some_and(|m| m.is_plugin()) {
        let plugin_root = manifest
            .as_ref()
            .map(|m| m.dir.clone())
            .unwrap_or_else(|| root.clone());
        match prepare_plugin_build(&plugin_root, parsed.plugins_enabled) {
            Ok((_, _, bytes, filename, _)) => {
                let target_dir = plugin_root.join("target");
                if let Err(e) = std::fs::create_dir_all(&target_dir) {
                    eprintln!("error: cannot create '{}': {}", target_dir.display(), e);
                    return 1;
                }
                let artifact = target_dir.join(&filename);
                if let Err(e) = std::fs::write(&artifact, &bytes) {
                    eprintln!("error: cannot write '{}': {}", artifact.display(), e);
                    return 1;
                }
                0
            }
            Err(message) => {
                eprintln!("{}", message);
                1
            }
        }
    } else {
        // Runnable project: the compile gate and full bytecode pipeline run
        // first, but standalone executable emission is under construction.
        let files = if parsed.paths.is_empty() {
            let entry_rel = manifest
                .as_ref()
                .map(|m| m.entry_file())
                .unwrap_or_else(|| "main.lv".to_string());
            let entry = root.join(&entry_rel);
            if !entry.is_file() {
                eprintln!(
                    "error: runnable entry file '{}' not found",
                    entry.display()
                );
                return 1;
            }
            vec![entry]
        } else {
            match gather_files(&parsed.paths, &root, false) {
                Ok(files) => files,
                Err(e) => {
                    eprintln!("error: {}", e);
                    return 2;
                }
            }
        };
        let options = levitas_types::CheckOptions::new()
            .root(root)
            .dynamic_plugins(parsed.plugins_enabled)
            .native_modules(levitas::bundled_modules());
        let result = levitas_types::check_files(&files, &options);
        print_type_diagnostics(&result);
        if result.has_errors() {
            return 1;
        }
        eprintln!(
            "error: standalone runnable builds (lv build) are under construction"
        );
        1
    }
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

fn load_dependency_manifest(root: &Path) -> Result<levitas_project::Manifest, i32> {
    if !root.join("levitas.toml").is_file() {
        eprintln!("error: no levitas.toml found in '{}'", root.display());
        return Err(1);
    }
    match levitas_project::Manifest::load(root) {
        Ok(manifest) => Ok(manifest),
        Err(message) => {
            eprintln!("error: {}", message);
            Err(1)
        }
    }
}

fn canonical_alias_name(
    root: &Path,
    manifest: &levitas_project::Manifest,
    name: &str,
) -> Result<String, String> {
    if let Some(dep) = manifest.dependencies.get(name) {
        return Ok(match &dep.source {
            levitas_project::DependencySource::Registry { plugin, .. } => plugin.clone(),
            levitas_project::DependencySource::Path { path, .. } => {
                let dir = root.join(path);
                let plugin_manifest = levitas_project::Manifest::load(&dir)?;
                plugin_manifest
                    .plugin()
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| name.to_string())
            }
        });
    }
    Ok(name.to_string())
}

fn cmd_install(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Install, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let root = resolve_root(parsed.root);
    let manifest = match load_dependency_manifest(&root) {
        Ok(manifest) => manifest,
        Err(code) => return code,
    };
    let compiler = levitas_project::compiler_version();
    let old_lock = match levitas_project::Lockfile::load(&root) {
        Ok(lock) => lock,
        Err(message) => {
            eprintln!("error: {}", message);
            return 1;
        }
    };
    let lock_valid = old_lock.as_ref().is_some_and(|lock| {
        levitas_project::lock_satisfies_manifest(&root, &manifest, lock, &compiler).is_ok()
    });
    if lock_valid {
        let lock = old_lock.expect("checked");
        if let Err(message) =
            levitas_project::resolve_for_install_locked(&root, &lock, parsed.offline)
        {
            eprintln!("error: {}", message);
            return 1;
        }
        return 0;
    }
    if parsed.locked {
        eprintln!("error: levitas.lock is missing or out of date (--locked)");
        return 1;
    }
    let options = levitas_project::ResolveOptions {
        offline: parsed.offline,
        locked: false,
        update_only: Some(Vec::new()),
    };
    if let Err(message) =
        levitas_project::resolve_and_install(&root, &manifest, &options, &compiler)
    {
        eprintln!("error: {}", message);
        return 1;
    }
    0
}

fn cmd_add(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Add, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let root = resolve_root(parsed.root);
    let mut manifest = match load_dependency_manifest(&root) {
        Ok(manifest) => manifest,
        Err(code) => return code,
    };
    let compiler = levitas_project::compiler_version();
    let update_target: String;
    let (alias, dependency) = if let Some(dir) = &parsed.dep_path {
        if !parsed.paths.is_empty() || parsed.registry.is_some() {
            usage_error();
            return 2;
        }
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let dep_dir = if Path::new(dir).is_absolute() {
            PathBuf::from(dir)
        } else {
            base.join(dir)
        };
        let dep_dir = std::fs::canonicalize(&dep_dir).unwrap_or(dep_dir);
        let plugin_manifest = match levitas_project::Manifest::load(&dep_dir) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("error: {}", e);
                return 1;
            }
        };
        let Some(info) = plugin_manifest.plugin() else {
            eprintln!("error: '{}' is not a plugin project", dir);
            return 1;
        };
        let canonical = info.name.clone();
        let relative = levitas_project::relative_path_string(&root, &dep_dir);
        let alias = canonical.clone();
        update_target = canonical;
        let dependency = levitas_project::Dependency {
            alias: alias.clone(),
            source: levitas_project::DependencySource::Path {
                path: relative,
                requirement: None,
            },
        };
        (alias, dependency)
    } else {
        if parsed.paths.len() != 1 {
            usage_error();
            return 2;
        }
        let spec = &parsed.paths[0];
        let (plugin, req_text) = match spec.split_once('@') {
            Some((p, r)) => (p.to_string(), r.to_string()),
            None => (spec.clone(), ">=0.0.0".to_string()),
        };
        if !levitas_project::is_valid_plugin_name(&plugin) {
            eprintln!("error: invalid plugin name '{}'", plugin);
            return 2;
        }
        let requirement = match levitas_project::VersionReq::parse(&req_text) {
            Ok(req) => req,
            Err(e) => {
                eprintln!("error: {}", e);
                return 2;
            }
        };
        let alias = plugin.clone();
        update_target = plugin.clone();
        let dependency = levitas_project::Dependency {
            alias: alias.clone(),
            source: levitas_project::DependencySource::Registry {
                plugin,
                requirement,
                registry: parsed.registry.clone(),
            },
        };
        (alias, dependency)
    };
    manifest.dependencies.insert(alias, dependency);
    let options = levitas_project::ResolveOptions {
        offline: parsed.offline,
        locked: parsed.locked,
        update_only: Some(vec![update_target]),
    };
    if let Err(message) =
        levitas_project::resolve_and_install(&root, &manifest, &options, &compiler)
    {
        eprintln!("error: {}", message);
        return 1;
    }
    if let Err(message) = manifest.write() {
        eprintln!("error: {}", message);
        return 1;
    }
    0
}

fn cmd_remove(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Remove, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    if parsed.paths.len() != 1 {
        usage_error();
        return 2;
    }
    let root = resolve_root(parsed.root);
    let mut manifest = match load_dependency_manifest(&root) {
        Ok(manifest) => manifest,
        Err(code) => return code,
    };
    let alias = parsed.paths[0].clone();
    if manifest.dependencies.remove(&alias).is_none() {
        eprintln!("error: dependency '{}' is not declared in levitas.toml", alias);
        return 1;
    }
    let compiler = levitas_project::compiler_version();
    let options = levitas_project::ResolveOptions {
        offline: parsed.offline,
        locked: parsed.locked,
        update_only: Some(Vec::new()),
    };
    if let Err(message) =
        levitas_project::resolve_and_install(&root, &manifest, &options, &compiler)
    {
        eprintln!("error: {}", message);
        return 1;
    }
    if let Err(message) = manifest.write() {
        eprintln!("error: {}", message);
        return 1;
    }
    0
}

fn cmd_update(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Update, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let root = resolve_root(parsed.root);
    let manifest = match load_dependency_manifest(&root) {
        Ok(manifest) => manifest,
        Err(code) => return code,
    };
    let compiler = levitas_project::compiler_version();
    let old_lock = levitas_project::Lockfile::load(&root).unwrap_or(None);
    let update_only = if parsed.paths.is_empty() {
        None
    } else {
        let mut targets = Vec::new();
        for name in &parsed.paths {
            match canonical_alias_name(&root, &manifest, name) {
                Ok(canonical) => {
                    let known = manifest.dependencies.contains_key(name)
                        || manifest.dependencies.values().any(|d| {
                            d.registry_plugin_name() == Some(canonical.as_str())
                        })
                        || old_lock
                            .as_ref()
                            .is_some_and(|lock| lock.entries.contains_key(&canonical));
                    if !known {
                        eprintln!("error: plugin '{}' is not in the dependency graph", canonical);
                        return 1;
                    }
                    targets.push(canonical);
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    return 1;
                }
            }
        }
        Some(targets)
    };
    let options = levitas_project::ResolveOptions {
        offline: parsed.offline,
        locked: parsed.locked,
        update_only,
    };
    if let Err(message) =
        levitas_project::resolve_and_install(&root, &manifest, &options, &compiler)
    {
        eprintln!("error: {}", message);
        return 1;
    }
    0
}

fn cmd_publish(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Publish, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let root = resolve_root(parsed.root);
    let (manifest, info, bytes, filename, checksum) =
        match prepare_plugin_build(&root, true) {
            Ok(value) => value,
            Err(message) => {
                eprintln!("{}", message);
                return 1;
            }
        };
    let target_dir = root.join("target");
    if let Err(e) = std::fs::create_dir_all(&target_dir) {
        eprintln!("error: cannot create '{}': {}", target_dir.display(), e);
        return 1;
    }
    let artifact = target_dir.join(&filename);
    if let Err(e) = std::fs::write(&artifact, &bytes) {
        eprintln!("error: cannot write '{}': {}", artifact.display(), e);
        return 1;
    }
    if parsed.dry_run {
        println!("{}", artifact.display());
        return 0;
    }
    let location = match levitas_project::resolve_registry(parsed.registry.as_deref()) {
        Ok(location) => location,
        Err(message) => {
            eprintln!("error: {}", message);
            return 1;
        }
    };
    let mut dependencies = Vec::new();
    for dep in manifest.dependencies.values() {
        match &dep.source {
            levitas_project::DependencySource::Registry { plugin, requirement, registry } => {
                dependencies.push(levitas_project::IndexDependency {
                    plugin: plugin.clone(),
                    requirement: requirement.clone(),
                    registry: registry.clone(),
                });
            }
            levitas_project::DependencySource::Path { path, requirement } => {
                let dep_dir = root.join(path);
                let name = levitas_project::Manifest::load(&dep_dir)
                    .ok()
                    .and_then(|m| m.plugin().map(|p| p.name.clone()))
                    .unwrap_or_else(|| dep.alias.clone());
                dependencies.push(levitas_project::IndexDependency {
                    plugin: name,
                    requirement: requirement.clone().unwrap_or_else(|| {
                        levitas_project::VersionReq::parse(">=0.0.0").unwrap()
                    }),
                    registry: None,
                });
            }
        }
    }
    let mut targets = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root.join("prebuilt")) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                targets.push(entry.file_name().to_string_lossy().to_string());
            }
        }
    }
    targets.sort();
    let entry = levitas_project::IndexVersion {
        name: info.name.clone(),
        version: info.version.clone(),
        dependencies,
        levitas: info.levitas.clone(),
        checksum: format!("sha256:{}", checksum),
        targets,
        yanked: false,
        tarball: None,
    };
    match levitas_project::publish_to_local(&location, entry, &bytes) {
        Ok(_) => 0,
        Err(message) => {
            eprintln!("error: {}", message);
            1
        }
    }
}

fn cmd_yank(rest: &[String]) -> i32 {
    let parsed = match parse_command_args(Command::Yank, rest) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    if parsed.paths.len() != 1 {
        usage_error();
        return 2;
    }
    let spec = &parsed.paths[0];
    let Some((name, version_text)) = spec.split_once('@') else {
        eprintln!("error: expected <name>@<version>");
        return 2;
    };
    if !levitas_project::is_valid_plugin_name(name) {
        eprintln!("error: invalid plugin name '{}'", name);
        return 2;
    }
    let version = match levitas_project::Version::parse(version_text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {}", e);
            return 2;
        }
    };
    let root = resolve_root(parsed.root);
    let _ = root;
    let location = match levitas_project::resolve_registry(parsed.registry.as_deref()) {
        Ok(location) => location,
        Err(message) => {
            eprintln!("error: {}", message);
            return 1;
        }
    };
    match levitas_project::yank_in_local(&location, name, &version) {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("error: {}", message);
            1
        }
    }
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

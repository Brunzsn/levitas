use levitas_core::Value;
use levitas_executor::Interpreter;
use levitas_syntax::ast::Stmt;
use std::io::{BufRead, Write};
use std::path::PathBuf;

/// Run the interactive REPL until EOF or `exit`/`quit`.
pub fn run(version: &str) -> i32 {
    run_with_root_plugins(version, None, true)
}

/// Run the REPL with an optional project root override (`--root`; without one
/// the project root is the process working directory at startup, §9.7) and
/// dynamic native plugin policy (SPEC 10.8: the official CLI enables plugins
/// by default; `--no-plugins` disables resolution against
/// `<project-root>/src/`).
pub fn run_with_root_plugins(version: &str, root: Option<PathBuf>, plugins_enabled: bool) -> i32 {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let mut out = stdout.lock();
    let mut err = stderr.lock();
    run_io(
        version,
        root,
        plugins_enabled,
        stdin.lock(),
        &mut out,
        &mut err,
    )
}

/// Drive a REPL session over explicit input/output streams. The public
/// terminal entry points delegate here; tests also use it to feed scripted
/// inputs without touching process-global stdio.
pub fn run_io<R: BufRead, W: Write, E: Write>(
    version: &str,
    root: Option<PathBuf>,
    plugins_enabled: bool,
    mut input: R,
    out: &mut W,
    err: &mut E,
) -> i32 {
    if writeln!(
        out,
        "lv {} - type 'exit' to quit, multi-line blocks are joined automatically",
        version
    )
    .is_err()
    {
        return 1;
    }
    let mut interp = Interpreter::new();
    // The CLI enables all bundled modules (SPEC 10.6), including in the REPL.
    // Lazy std timer driver (SPEC 10.5/13.3): thread starts only when
    // a std.time.sleep wakeup is scheduled; joining happens on drop.
    interp.set_host_async_driver(Some(std::sync::Arc::new(levitas_core::LazyTimerDriver::new())));
    if let Err(e) = interp.register_bundled_modules() {
        let _ = writeln!(err, "Error: {}", e);
        return 1;
    }
    let effective_root = match root {
        Some(root) => root,
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    interp.set_project_root(effective_root.clone());
    if plugins_enabled {
        interp.set_dynamic_plugin_loading(true);
        interp.add_plugin_search_dir(PathBuf::from("src"));
    }
    let mut checker_options = levitas_types::CheckOptions::new()
        .root(effective_root)
        .dynamic_plugins(plugins_enabled);
    if plugins_enabled {
        checker_options = checker_options.plugin_search_dir("src");
    }
    let mut checker = levitas_types::CheckerSession::new(checker_options);
    let mut buffer = String::new();
    let mut prompt = "lv> ";
    loop {
        if write!(out, "{}", prompt).and_then(|_| out.flush()).is_err() {
            let _ = writeln!(err, "Error: failed to write prompt");
            return 1;
        }
        let mut line = String::new();
        match input.read_line(&mut line) {
            Ok(0) => {
                let _ = writeln!(out);
                return 0;
            }
            Ok(_) => {}
            Err(e) => {
                let _ = writeln!(err, "Error: failed to read input: {}", e);
                return 1;
            }
        }
        buffer.push_str(&line);
        if buffer.trim().is_empty() {
            buffer.clear();
            prompt = "lv> ";
            continue;
        }
        if buffer.trim() == "exit" || buffer.trim() == "quit" {
            return 0;
        }
        match parse_source_full(&buffer) {
            Ok(stmts) => {
                let source = std::mem::take(&mut buffer);
                prompt = "lv> ";
                let before = checker.clone();
                let checked = checker.check_source(&source);
                if checked.has_errors() {
                    for diagnostic in checked.errors() {
                        let _ = writeln!(err, "Error: {}", diagnostic.render_with_notes());
                    }
                    continue;
                }
                let runtime_before: std::collections::HashMap<String, Option<Value>> = before
                    .value_binding_names()
                    .into_iter()
                    .map(|name| {
                        let value = interp.get_global(&name);
                        (name, value)
                    })
                    .collect();
                let result = interp.run_repl_with_snapshot(&stmts, checked.source_snapshot());
                match result {
                    Ok(value) => {
                        checker.reconcile_after_execution(
                            &before,
                            false,
                            |name| interp.get_global(name).is_some(),
                            |identity| interp.is_module_identity_initialized(identity),
                            |name| {
                                runtime_before
                                    .get(name)
                                    .is_some_and(|old| interp.get_global(name) == *old)
                            },
                        );
                        if let Some(value) = value {
                            if !matches!(value, Value::None) {
                                let _ = writeln!(out, "{}", value.repr());
                            }
                        }
                    }
                    Err(e) => {
                        // Runtime execution can fail before every declaration
                        // or import in this input is installed in the root
                        // module. Reconcile the persistent typed environment
                        // with the pre-input snapshot and bindings actually
                        // installed at runtime so compile checks never accept
                        // a binding that does not exist at runtime.
                        checker.reconcile_after_execution(
                            &before,
                            true,
                            |name| interp.get_global(name).is_some(),
                            |identity| interp.is_module_identity_initialized(identity),
                            |_| false,
                        );
                        let _ = writeln!(err, "Error: {}", e.msg());
                    }
                }
            }
            Err((msg, is_eof)) => {
                if is_eof {
                    prompt = "... ";
                } else {
                    buffer.clear();
                    prompt = "lv> ";
                    let _ = writeln!(err, "Error: {}", msg);
                }
            }
        }
    }
}

fn parse_source_full(source: &str) -> Result<Vec<Stmt>, (String, bool)> {
    levitas_syntax::parse_source(source).map_err(|e| (e.to_string(), e.is_eof))
}

#[cfg(test)]
mod tests {
    use super::parse_source_full;

    /// The REPL prompts for continuation (`... `) exactly when the lex/parse
    /// error is flagged `is_eof`, so these assertions pin that behavior for
    /// formatted strings.
    #[test]
    fn unterminated_interpolation_at_eof_requests_continuation() {
        let (_, is_eof) = parse_source_full("x = f\"{1 + 2").unwrap_err();
        assert!(is_eof, "EOF inside an interpolation must request continuation");
        let (_, is_eof) = parse_source_full("x = f\"abc").unwrap_err();
        assert!(is_eof, "EOF in literal text must request continuation");
        // EOF inside a nested plain string is also an EOF continuation case.
        let (_, is_eof) = parse_source_full("x = f\"{ \"abc").unwrap_err();
        assert!(is_eof);
    }

    #[test]
    fn unterminated_interpolation_at_closing_quote_does_not_continue() {
        let (_, is_eof) = parse_source_full("x = f\"{1 + 2\"").unwrap_err();
        assert!(!is_eof, "a closing quote is a definite error, not continuation");
        let (_, is_eof) = parse_source_full("x = f\"{1 +}\"").unwrap_err();
        assert!(!is_eof, "a closed interpolation is a definite error, not continuation");
        // A complete formatted string parses (no continuation either way).
        assert!(parse_source_full("x = f\"{1 + 2}\"").is_ok());
    }
    #[test]
    fn newline_terminated_statements_and_continuations() {
        assert!(parse_source_full("x = f\"{1 + 2}\"\nprint(x)\n").is_ok());
        assert!(parse_source_full("f\" x \"\n.strip()\n").is_ok());
        let (_, is_eof) = parse_source_full("x = 1 +\n").unwrap_err();
        assert!(is_eof, "trailing operator must request continuation");
        let (_, is_eof) = parse_source_full("a = 1\n+ a\n").unwrap_err();
        assert!(!is_eof, "leading operator is a definite error");
    }
}

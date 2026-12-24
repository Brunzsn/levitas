//! Core bytecode disassembler used by `lv disasm` and disassembly tests.
//!
//! Diagnostic only and non-contractual: compiles a statement list through the
//! same AST -> HIR -> SSA -> LIR -> core pipeline as the interpreter and
//! renders the 73-op core format.

pub use super::bytecode::core::{
    disassemble, disassemble_program, disassemble_proto, opcode_totals,
};
use super::bytecode::core::CoreProto;
use super::ir::{compile_program, ModuleContext, RootOptions};
use levitas_analysis::bindings::collect_bindings;
use levitas_core::error::IResult;
use levitas_syntax::ast::{Stmt, StmtKind};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Compile a statement list to core protos with a standalone module-global
/// slot layout for inspection. Returns the protos in interpreter order
/// (child functions in pre-order, root module last) and the global names by
/// slot.
pub fn compile_for_disassembly(stmts: &[Stmt]) -> IResult<(Vec<Rc<CoreProto>>, Vec<String>)> {
    let mut imports: HashSet<String> = HashSet::new();
    collect_import_bindings(stmts, &mut imports);
    let bindings = collect_bindings(stmts);
    let mut names: Vec<String> = bindings
        .into_iter()
        .filter(|n| !imports.contains(n))
        .collect();
    names.sort();
    let globals: HashMap<String, u16> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i as u16))
        .collect();
    let mut import_names: Vec<String> = imports.iter().cloned().collect();
    import_names.sort();
    let import_slots: HashMap<String, u16> = import_names
        .into_iter()
        .enumerate()
        .map(|(i, name)| (name, i as u16))
        .collect();
    let ctx = ModuleContext {
        globals,
        imports,
        import_slots,
        dynamic: false,
        ..Default::default()
    };
    let protos = compile_program(stmts, &ctx, RootOptions::default())?;
    Ok((protos, names))
}

fn collect_import_bindings(stmts: &[Stmt], out: &mut HashSet<String>) {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Import { module, alias } => {
                let binding = alias
                    .clone()
                    .unwrap_or_else(|| module.last().cloned().unwrap_or_default());
                out.insert(binding);
            }
            StmtKind::FromImport { items, .. } => {
                for (name, alias) in items {
                    out.insert(alias.clone().unwrap_or_else(|| name.clone()));
                }
            }
            _ => {}
        }
    }
}

/// Render every core proto of a compiled program as deterministic textual
/// disassembly. The second argument is retained for source compatibility with
/// callers that also have the global-name table; core protos carry the names
/// needed for their own descriptors.
pub fn disassemble_protos(protos: &[Rc<CoreProto>], _global_names: &[String]) -> String {
    let owned: Vec<CoreProto> = protos.iter().map(|proto| (**proto).clone()).collect();
    disassemble_program(&owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use levitas_syntax::parse_source;

    #[test]
    fn compiles_and_disassembles_core_module_and_function_protos() {
        let stmts = parse_source(
            "x = 1\nfunction add(a) { return a + x }\nadd(2)\n",
        )
        .expect("parse");
        let (protos, globals) = compile_for_disassembly(&stmts).expect("compile");
        assert!(protos.len() >= 2, "module + function protos");
        assert!(globals.contains(&"x".to_string()));
        let text = disassemble_protos(&protos, &globals);
        assert!(text.contains("=== core proto"), "{text}");
        assert!(text.contains("ADD"), "{text}");
        assert!(text.contains("CALL"), "{text}");
        assert!(text.contains("=== program opcode totals ==="), "{text}");
    }

    #[test]
    fn disassembly_is_deterministic() {
        let stmts = parse_source("a = 1\nb = a + 2\nb\n").expect("parse");
        let (protos, globals) = compile_for_disassembly(&stmts).expect("compile");
        let first = disassemble_protos(&protos, &globals);
        let stmts2 = parse_source("a = 1\nb = a + 2\nb\n").expect("parse");
        let (protos2, globals2) = compile_for_disassembly(&stmts2).expect("compile");
        let second = disassemble_protos(&protos2, &globals2);
        assert_eq!(first, second);
    }
}

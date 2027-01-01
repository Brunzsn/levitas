//! Core bytecode disassembler and staged IR dump helpers used by `lv disasm`
//! and disassembly tests.
//!
//! Diagnostic only and non-contractual: compiles a statement list through the
//! same AST -> HIR -> SSA -> LIR -> core pipeline as the interpreter and
//! renders the selected stage.

pub use crate::core::{
    disassemble, disassemble_program, disassemble_proto, opcode_totals,
};
use crate::compile::{compile_program, compile_program_stage, CompileStage, CompiledStage};
use crate::core::CoreProto;
use levitas_ir::{ModuleContext, RootOptions};
use levitas_lir::dump::{dump_c_function, dump_hir, dump_lir_program};
use levitas_analysis::bindings::collect_bindings;
use levitas_core::error::{err_kind, IResult};
use levitas_syntax::ast::{Stmt, StmtKind};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Selectable diagnostic output stage for `lv disasm --stage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisasmStage {
    /// Normalized structured HIR.
    Hir,
    /// Optimized block-parameter SSA CFG functions.
    Ssa,
    /// Lowered LIR functions.
    Lir,
    /// Encoded core bytecode (default).
    Bytecode,
}

impl DisasmStage {
    /// Parse a stage name (case-insensitive). `core` is accepted as an alias
    /// for `bytecode`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "hir" => Some(Self::Hir),
            "ssa" => Some(Self::Ssa),
            "lir" => Some(Self::Lir),
            "bytecode" | "core" => Some(Self::Bytecode),
            _ => None,
        }
    }

    /// Canonical stage name used in help and diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Hir => "hir",
            Self::Ssa => "ssa",
            Self::Lir => "lir",
            Self::Bytecode => "bytecode",
        }
    }
}

fn disassembly_context(stmts: &[Stmt]) -> IResult<(ModuleContext, Vec<String>)> {
    let mut imports: HashSet<String> = HashSet::new();
    collect_import_bindings(stmts, &mut imports);
    let bindings = collect_bindings(stmts);
    let mut names: Vec<String> = bindings
        .into_iter()
        .filter(|n| !imports.contains(n))
        .collect();
    names.sort();
    let globals: HashMap<String, u32> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            levitas_ir::module_slot_from_index(i)
                .map(|slot| (n.clone(), slot))
                .ok_or_else(|| {
                    err_kind(
                        0,
                        "value",
                        "too many module global bindings to disassemble (32-bit module slot limit exceeded)",
                    )
                })
        })
        .collect::<Result<HashMap<_, _>, _>>()?;
    let mut import_names: Vec<String> = imports.iter().cloned().collect();
    import_names.sort();
    let import_slots: HashMap<String, u32> = import_names
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            levitas_ir::module_slot_from_index(i)
                .map(|slot| (name, slot))
                .ok_or_else(|| {
                    err_kind(
                        0,
                        "value",
                        "too many module import bindings to disassemble (32-bit module slot limit exceeded)",
                    )
                })
        })
        .collect::<Result<HashMap<_, _>, _>>()?;
    let ctx = ModuleContext {
        globals,
        imports,
        import_slots,
        dynamic: false,
        ..Default::default()
    };
    Ok((ctx, names))
}

/// Compile a statement list to core protos with a standalone module-global
/// slot layout for inspection. Returns the protos in interpreter order
/// (child functions in pre-order, root module last) and the global names by
/// slot.
pub fn compile_for_disassembly(stmts: &[Stmt]) -> IResult<(Vec<Rc<CoreProto>>, Vec<String>)> {
    let (ctx, names) = disassembly_context(stmts)?;
    let protos = compile_program(stmts, &ctx, RootOptions::default())?;
    Ok((protos, names))
}

/// Compile a statement list and render the requested diagnostic stage.
pub fn disassemble_for_source(stmts: &[Stmt], stage: DisasmStage) -> IResult<String> {
    let (ctx, globals) = disassembly_context(stmts)?;
    let compile_stage = match stage {
        DisasmStage::Hir => CompileStage::Hir,
        DisasmStage::Ssa => CompileStage::Ssa,
        DisasmStage::Lir => CompileStage::Lir,
        DisasmStage::Bytecode => CompileStage::Bytecode,
    };
    match compile_program_stage(stmts, &ctx, RootOptions::default(), compile_stage)? {
        CompiledStage::Hir(hir) => Ok(dump_hir(&hir)),
        CompiledStage::Ssa(functions) => {
            let mut text = String::new();
            for (index, function) in functions.iter().enumerate() {
                if index > 0 {
                    text.push('\n');
                }
                text.push_str(&dump_c_function(function));
            }
            Ok(text)
        }
        CompiledStage::Lir(functions) => Ok(dump_lir_program(&functions)),
        CompiledStage::Bytecode(protos) => Ok(disassemble_protos(&protos, &globals)),
    }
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

    #[test]
    fn staged_disassembly_renders_hir_ssa_lir_and_bytecode() {
        let stmts = parse_source(
            "function add(a, b) { return a + b }\nprint(add(1, 2))\n",
        )
        .expect("parse");

        let hir = disassemble_for_source(&stmts, DisasmStage::Hir).expect("hir");
        assert!(hir.contains("hir fn"), "{hir}");
        assert!(hir.contains("kind=function"), "{hir}");

        let ssa = disassemble_for_source(&stmts, DisasmStage::Ssa).expect("ssa");
        assert!(ssa.contains("ssa fn"), "{ssa}");
        assert!(ssa.contains("kind=function"), "{ssa}");

        let lir = disassemble_for_source(&stmts, DisasmStage::Lir).expect("lir");
        assert!(lir.contains("== LIR program"), "{lir}");
        assert!(lir.contains("lir fn"), "{lir}");

        let bytecode = disassemble_for_source(&stmts, DisasmStage::Bytecode).expect("bytecode");
        assert!(bytecode.contains("=== core proto"), "{bytecode}");
        assert!(bytecode.contains("CALL"), "{bytecode}");

        assert!(DisasmStage::parse("HIR").is_some());
        assert!(DisasmStage::parse("core").map(|s| s.name()) == Some("bytecode"));
        assert!(DisasmStage::parse("bogus").is_none());
    }
}
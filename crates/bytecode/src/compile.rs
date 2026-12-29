//! Pure AST -> HIR -> SSA -> LIR -> CoreProto compilation driver.

use crate::core::{encode_lir, verify_proto, CoreProto};
use crate::core_isa::CoreOp;
use levitas_ir::context::{ModuleContext, RootOptions};
use levitas_ir::hir::from_ast::lower_program;
use levitas_ir::hir::HirFunction;
use levitas_ir::passes::normalize_function;
use levitas_ir::ssa::build_function_owned;
use levitas_ir::ssa::opt::optimize_function_verified;
use levitas_ir::ssa::CFunction;
use levitas_ir::{CaptureSource, FunctionId, LocalId};
use levitas_lir::{lower_function_owned_verified, verify_lir_function, LFunction, LirOperand};
use levitas_core::error::{err_kind, IResult, RuntimeError};
use levitas_syntax::ast::Stmt;
use std::rc::Rc;

fn parent_captured_locals(hir: &HirFunction) -> Vec<LocalId> {
    let mut locals = Vec::new();
    for child in &hir.children {
        for source in &child.capture_sources {
            if let CaptureSource::ParentLocal(local) = source {
                if !locals.contains(local) {
                    locals.push(*local);
                }
            }
        }
    }
    locals.sort();
    locals
}

fn core_compile_error(context: &str, detail: String) -> RuntimeError {
    err_kind(
        0,
        "value",
        format!("internal error: core compile failed ({context}): {detail}"),
    )
}

fn compile_hir_tree(
    mut hir: HirFunction,
    proto_base: usize,
    out: &mut Vec<Rc<CoreProto>>,
    is_root: bool,
    root_options: RootOptions,
) -> IResult<usize> {
    let name = hir.name.clone();
    let captured_locals = parent_captured_locals(&hir);
    let children = std::mem::take(&mut hir.children);
    let mut child_ids = Vec::with_capacity(children.len());
    for child in children {
        let id = compile_hir_tree(child, proto_base, out, false, root_options)?;
        child_ids.push(id);
    }
    let mut cfn = build_function_owned(hir)
        .map_err(|e| core_compile_error("HIR -> SSA", format!("function '{name}': {e:?}")))?;
    cfn.captured_locals = captured_locals;
    optimize_function_verified(&mut cfn)
        .map_err(|e| core_compile_error("SSA optimize", format!("function '{name}': {e:?}")))?;
    let mut lir: LFunction = lower_function_owned_verified(cfn)
        .map_err(|e| core_compile_error("SSA -> LIR", format!("function '{name}': {e:?}")))?;
    for inst in &mut lir.insts {
        if inst.op == CoreOp::MakeClosure {
            if let LirOperand::Proto(FunctionId(local)) = inst.b {
                let Some(&global_id) = child_ids.get(local as usize) else {
                    return Err(core_compile_error(
                        "LIR child proto remap",
                        format!("function '{name}': MakeClosure child {} out of range", local),
                    ));
                };
                inst.b = LirOperand::Proto(FunctionId(global_id as u32));
            }
        }
    }
    verify_lir_function(&lir).map_err(|errors| {
        core_compile_error("LIR verify", format!("function '{name}': {errors:?}"))
    })?;
    let mut proto = encode_lir(&lir)
        .map_err(|e| core_compile_error("LIR -> CoreProto", format!("function '{name}': {e}")))?;
    if is_root {
        proto.flow_line_zero = root_options.flow_line_zero;
        proto.repl_result = root_options.repl_result;
    }
    verify_proto(&proto).map_err(|errors| {
        core_compile_error("CoreProto verify", format!("function '{name}': {errors:?}"))
    })?;
    let global_id = proto_base + out.len();
    out.push(Rc::new(proto));
    Ok(global_id)
}

/// Compile one source unit through HIR normalization, SSA construction and
/// optimization, LIR lowering, and core encoding. Child function protos are
/// appended in deterministic pre-order and the root proto is appended last;
/// returns the compiled list together with the root's global proto id.
pub fn compile_program_at(
    stmts: &[Stmt],
    module: &ModuleContext,
    options: RootOptions,
    proto_base: usize,
) -> IResult<(Vec<Rc<CoreProto>>, usize)> {
    let mut hir = lower_program(stmts, module, options)
        .map_err(|e| core_compile_error("AST -> HIR", format!("{e:?}")))?;
    normalize_function(&mut hir);
    let mut compiled: Vec<Rc<CoreProto>> = Vec::new();
    let root_id = compile_hir_tree(hir, proto_base, &mut compiled, true, options)?;
    Ok((compiled, root_id))
}

/// Compile one standalone source unit to immutable core protos with proto id
/// base 0. The root proto is the last entry in pre-order child-first layout.
pub fn compile_program(
    stmts: &[Stmt],
    module: &ModuleContext,
    options: RootOptions,
) -> IResult<Vec<Rc<CoreProto>>> {
    let (compiled, _root_id) = compile_program_at(stmts, module, options, 0)?;
    Ok(compiled)
}

/// Diagnostic pipeline stage selection for tooling such as `lv disasm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileStage {
    /// Normalized structured HIR.
    Hir,
    /// Optimized block-parameter SSA CFG functions (pre-order, root last).
    Ssa,
    /// Lowered LIR functions (pre-order, root last).
    Lir,
    /// Encoded immutable core protos (pre-order, root last).
    Bytecode,
}

/// Output of compiling one source unit through a selected pipeline stage.
pub enum CompiledStage {
    Hir(HirFunction),
    Ssa(Vec<CFunction>),
    Lir(Vec<LFunction>),
    Bytecode(Vec<Rc<CoreProto>>),
}

fn compile_ssa_tree(mut hir: HirFunction, out: &mut Vec<CFunction>) -> IResult<()> {
    let name = hir.name.clone();
    let captured_locals = parent_captured_locals(&hir);
    let children = std::mem::take(&mut hir.children);
    for child in children {
        compile_ssa_tree(child, out)?;
    }
    let mut cfn = build_function_owned(hir)
        .map_err(|e| core_compile_error("HIR -> SSA", format!("function '{name}': {e:?}")))?;
    cfn.captured_locals = captured_locals;
    optimize_function_verified(&mut cfn)
        .map_err(|e| core_compile_error("SSA optimize", format!("function '{name}': {e:?}")))?;
    out.push(cfn);
    Ok(())
}

fn compile_lir_tree(
    mut hir: HirFunction,
    proto_base: usize,
    out: &mut Vec<LFunction>,
    is_root: bool,
    root_options: RootOptions,
) -> IResult<usize> {
    let name = hir.name.clone();
    let captured_locals = parent_captured_locals(&hir);
    let children = std::mem::take(&mut hir.children);
    let mut child_ids = Vec::with_capacity(children.len());
    for child in children {
        let id = compile_lir_tree(child, proto_base, out, false, root_options)?;
        child_ids.push(id);
    }
    let mut cfn = build_function_owned(hir)
        .map_err(|e| core_compile_error("HIR -> SSA", format!("function '{name}': {e:?}")))?;
    cfn.captured_locals = captured_locals;
    optimize_function_verified(&mut cfn)
        .map_err(|e| core_compile_error("SSA optimize", format!("function '{name}': {e:?}")))?;
    let mut lir: LFunction = lower_function_owned_verified(cfn)
        .map_err(|e| core_compile_error("SSA -> LIR", format!("function '{name}': {e:?}")))?;
    for inst in &mut lir.insts {
        if inst.op == CoreOp::MakeClosure {
            if let LirOperand::Proto(FunctionId(local)) = inst.b {
                let Some(&global_id) = child_ids.get(local as usize) else {
                    return Err(core_compile_error(
                        "LIR child proto remap",
                        format!("function '{name}': MakeClosure child {} out of range", local),
                    ));
                };
                inst.b = LirOperand::Proto(FunctionId(global_id as u32));
            }
        }
    }
    if is_root {
        lir.flow_line_zero = root_options.flow_line_zero;
        lir.repl_result = root_options.repl_result;
    }
    verify_lir_function(&lir).map_err(|errors| {
        core_compile_error("LIR verify", format!("function '{name}': {errors:?}"))
    })?;
    let global_id = proto_base + out.len();
    out.push(lir);
    Ok(global_id)
}

/// Compile one source unit and return the artifact at the requested pipeline
/// stage. This is intended for diagnostic tooling and tests; runtime
/// compilation uses `compile_program_at`.
pub fn compile_program_stage(
    stmts: &[Stmt],
    module: &ModuleContext,
    options: RootOptions,
    stage: CompileStage,
) -> IResult<CompiledStage> {
    let mut hir = lower_program(stmts, module, options)
        .map_err(|e| core_compile_error("AST -> HIR", format!("{e:?}")))?;
    normalize_function(&mut hir);
    match stage {
        CompileStage::Hir => Ok(CompiledStage::Hir(hir)),
        CompileStage::Ssa => {
            let mut out = Vec::new();
            compile_ssa_tree(hir, &mut out)?;
            Ok(CompiledStage::Ssa(out))
        }
        CompileStage::Lir => {
            let mut out = Vec::new();
            compile_lir_tree(hir, 0, &mut out, true, options)?;
            Ok(CompiledStage::Lir(out))
        }
        CompileStage::Bytecode => {
            let mut out = Vec::new();
            compile_hir_tree(hir, 0, &mut out, true, options)?;
            Ok(CompiledStage::Bytecode(out))
        }
    }
}

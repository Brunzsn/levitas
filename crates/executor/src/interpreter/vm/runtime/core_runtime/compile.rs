//! Compilation driver and entry points for core bytecode. This is the default
//! execution path: source/AST -> HIR -> normalize -> SSA CFG -> SSA optimize ->
//! LIR -> encode -> `CoreProto` -> core runtime. The legacy compiler/runtime
//! remain available only for explicit disassembly tests and comparison.

use super::*;
use crate::interpreter::vm::bytecode::core::verify_proto;
use crate::interpreter::vm::bytecode::core_isa::CoreOp;
use crate::interpreter::vm::bytecode::core::encode_lir;
use crate::interpreter::vm::compiler::{ModuleContext, RootOptions};
use crate::interpreter::vm::ir::hir::from_ast::lower_program;
use crate::interpreter::vm::ir::hir::HirFunction;
use crate::interpreter::vm::ir::lir::{
    lower_function_owned_verified, verify_lir_function, LFunction,
};
use crate::interpreter::vm::ir::lir::LirOperand;
use crate::interpreter::vm::ir::passes::normalize_function;
use crate::interpreter::vm::ir::ssa::build_function_owned;
use crate::interpreter::vm::ir::ssa::opt::optimize_function_verified;
use crate::interpreter::vm::ir::FunctionId;
use levitas_syntax::ast::{AssignOp, Expr, ExprKind, Stmt, StmtKind};
use levitas_syntax::parse_source;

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
    let children = std::mem::take(&mut hir.children);
    let mut child_ids = Vec::with_capacity(children.len());
    for child in children {
        let id = compile_hir_tree(child, proto_base, out, false, root_options)?;
        child_ids.push(id);
    }
    let mut cfn = build_function_owned(hir).map_err(|e| {
        core_compile_error("HIR -> SSA", format!("function '{name}': {e:?}"))
    })?;
    optimize_function_verified(&mut cfn).map_err(|e| {
        core_compile_error("SSA optimize", format!("function '{name}': {e:?}"))
    })?;
    let mut lir: LFunction = lower_function_owned_verified(cfn).map_err(|e| {
        core_compile_error("SSA -> LIR", format!("function '{name}': {e:?}"))
    })?;
    for inst in &mut lir.insts {
        if inst.op == CoreOp::MakeClosure {
            if let LirOperand::Proto(FunctionId(local)) = inst.b {
                let Some(&global_id) = child_ids.get(local as usize) else {
                    return Err(core_compile_error(
                        "LIR child proto remap",
                        format!(
                            "function '{name}': MakeClosure child {} out of range",
                            local
                        ),
                    ));
                };
                inst.b = LirOperand::Proto(FunctionId(global_id as u32));
            }
        }
    }
    verify_lir_function(&lir).map_err(|errors| {
        core_compile_error("LIR verify", format!("function '{name}': {errors:?}"))
    })?;
    let mut proto = encode_lir(&lir).map_err(|e| {
        core_compile_error("LIR -> CoreProto", format!("function '{name}': {e}"))
    })?;
    if is_root {
        proto.flow_line_zero = root_options.flow_line_zero;
        proto.repl_result = root_options.repl_result;
    }
    verify_proto(&proto).map_err(|errors| {
        core_compile_error(
            "CoreProto verify",
            format!("function '{name}': {errors:?}"),
        )
    })?;
    let global_id = proto_base + out.len();
    out.push(Rc::new(proto));
    Ok(global_id)
}

impl Interpreter {
    /// Compile one source unit through the layered IR pipeline into immutable
    /// core protos and append them to the interpreter's core proto table.
    pub(in crate::interpreter) fn vm_compile_unit_core(
        &mut self,
        stmts: &[Stmt],
        module_id: usize,
        repl_result: bool,
        dynamic: bool,
        flow_line_zero: bool,
    ) -> IResult<usize> {
        let bindings = collect_bindings(stmts);
        {
            let env = &mut self.loader.modules[module_id];
            let mut names: Vec<String> = bindings.into_iter().collect();
            names.sort();
            for name in names {
                if !env.import_contains(&name) {
                    env.ensure_global_slot(&name);
                }
            }
        }
        let ctx = {
            let env = &self.loader.modules[module_id];
            let import_slots: HashMap<String, u16> = env
                .import_index
                .iter()
                .map(|(name, slot)| (name.clone(), *slot))
                .collect();
            let imports: HashSet<String> = env.import_names().cloned().collect();
            let mut namespace_imports: HashMap<String, usize> = HashMap::new();
            for (binding, (dep_id, export)) in &env.import_sources {
                if export.is_none() {
                    namespace_imports.insert(binding.clone(), *dep_id);
                }
            }
            let mut module_export_slots: HashMap<usize, HashMap<String, u16>> = HashMap::new();
            for &dep_id in namespace_imports.values() {
                if let Some(dep_env) = self.loader.modules.get(dep_id) {
                    module_export_slots.entry(dep_id).or_insert_with(|| {
                        dep_env
                            .export_index
                            .iter()
                            .map(|(name, slot)| (name.clone(), *slot))
                            .collect()
                    });
                }
            }
            ModuleContext {
                globals: env
                    .global_index
                    .iter()
                    .map(|(k, v)| (k.clone(), *v as u16))
                    .collect(),
                imports,
                import_slots,
                namespace_imports,
                module_export_slots,
                dynamic,
                mutable_globals: module_id == 0 && !dynamic,
            }
        };
        let options = RootOptions {
            flow_line_zero,
            repl_result,
        };
        let mut hir = lower_program(stmts, &ctx, options)
            .map_err(|e| core_compile_error("AST -> HIR", format!("{e:?}")))?;
        normalize_function(&mut hir);
        let proto_base = self.vm_core_protos.len();
        let mut compiled: Vec<Rc<CoreProto>> = Vec::new();
        let root_id = compile_hir_tree(hir, proto_base, &mut compiled, true, options)?;
        self.vm_core_protos.extend(compiled);
        Ok(root_id)
    }

    pub(in crate::interpreter) fn vm_run_core_inner(
        &mut self,
        stmts: &[Stmt],
        repl_result: bool,
        flow_line_zero: bool,
    ) -> IResult<Option<Value>> {
        let has_trailing_expr = repl_result
            && stmts
                .last()
                .map(|s| matches!(s.kind, StmtKind::Expr(_)))
                .unwrap_or(false);
        let (mut loaded, mut steps) = self.prepare_repl_entry(stmts)?;
        loaded.push(crate::interpreter::LoadedModule {
            id: 0,
            stmts: stmts.to_vec(),
            decls: Vec::new(),
        });
        steps.push(InitStep::Run {
            module_id: 0,
            dynamic: true,
            flow_line_zero,
            repl_result,
        });
        let loaded_ids: Vec<usize> = loaded.iter().map(|m| m.id).collect();
        match self.vm_drive_module_init(loaded, steps) {
            Ok(value) => {
                if has_trailing_expr {
                    Ok(Some(value))
                } else {
                    Ok(None)
                }
            }
            Err(err) => {
                self.evict_uninitialized_from_module_cache(&loaded_ids);
                Err(err)
            }
        }
    }

    /// Experimental REPL-style entry point: compile and execute parsed
    /// statements on the core bytecode engine, returning the trailing
    /// expression value (or `None`) when `repl_result` is requested.
    pub fn run_core_repl(&mut self, stmts: &[Stmt]) -> IResult<Option<Value>> {
        match self.vm_run_core_inner(stmts, true, false) {
            Ok(value) => {
                self.maybe_collect_scoped_cycles();
                Ok(value)
            }
            Err(err) => {
                self.collect_scoped_cycles();
                Err(err)
            }
        }
    }

    /// Experimental script entry point: parse `source` and run it on the core
    /// bytecode engine (REPL/trailing-result semantics, like `run_repl` on
    /// source text).
    pub fn run_core_source(&mut self, source: &str) -> IResult<Option<Value>> {
        let stmts = parse_source(source).map_err(|e| {
            err_kind(
                e.line,
                "parse",
                format!("{}:{}: {}", e.line, e.col, e.message),
            )
        })?;
        self.run_core_repl(&stmts)
    }

    /// Experimental script entry point mirroring `Interpreter::run` on the
    /// core bytecode engine.
    pub fn run_core(&mut self, stmts: &[Stmt]) -> IResult<()> {
        let result = self.vm_run_core_inner(stmts, false, true).map(|_| ());
        self.collect_scoped_cycles();
        result
    }

    /// Explicit legacy-compiler run helper for differential comparison tests.
    /// Never used by default script/module/REPL execution.
    #[cfg(test)]
    pub(crate) fn vm_run_legacy_inner(
        &mut self,
        stmts: &[Stmt],
        repl_result: bool,
        flow_line_zero: bool,
    ) -> IResult<Option<Value>> {
        let has_trailing_expr = repl_result
            && stmts
                .last()
                .map(|s| matches!(s.kind, StmtKind::Expr(_)))
                .unwrap_or(false);
        let (mut loaded, mut steps) = self.prepare_repl_entry(stmts)?;
        for step in &mut steps {
            if let InitStep::Run {
                module_id,
                dynamic,
                flow_line_zero,
                repl_result,
            } = *step
            {
                *step = InitStep::LegacyRun {
                    module_id,
                    dynamic,
                    flow_line_zero,
                    repl_result,
                };
            }
        }
        loaded.push(crate::interpreter::LoadedModule {
            id: 0,
            stmts: stmts.to_vec(),
            decls: Vec::new(),
        });
        steps.push(InitStep::LegacyRun {
            module_id: 0,
            dynamic: true,
            flow_line_zero,
            repl_result,
        });
        let loaded_ids: Vec<usize> = loaded.iter().map(|m| m.id).collect();
        match self.vm_drive_module_init(loaded, steps) {
            Ok(value) => Ok(if has_trailing_expr {
                Some(value)
            } else {
                None
            }),
            Err(err) => {
                self.evict_uninitialized_from_module_cache(&loaded_ids);
                Err(err)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn run_legacy_repl_for_test(&mut self, stmts: &[Stmt]) -> IResult<Option<Value>> {
        self.vm_run_legacy_inner(stmts, true, false)
    }

    #[cfg(test)]
    pub(crate) fn run_legacy_stmts_for_test(&mut self, stmts: &[Stmt]) -> IResult<()> {
        self.vm_run_legacy_inner(stmts, false, true).map(|_| ())
    }
}

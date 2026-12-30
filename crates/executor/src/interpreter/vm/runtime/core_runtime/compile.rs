//! Compilation driver and execution entry points for core bytecode.
//!
//! Source/AST -> HIR -> normalize -> SSA CFG -> SSA optimize -> LIR -> encode
//! -> `CoreProto` -> core runtime.

use super::*;
use levitas_syntax::ast::Stmt;

impl Interpreter {
    /// Compile one source unit through the layered IR pipeline into immutable
    /// core protos and append them to the interpreter's core proto table.
    pub(in crate::interpreter) fn vm_compile_unit(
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
        let base_identity = self.loader.modules[module_id].identity.to_string();
        let generation = {
            let slot = self
                .module_compile_generations
                .entry(base_identity.clone())
                .or_insert(0);
            let current = *slot;
            *slot += 1;
            current
        };
        // First compilation of a non-dynamic file module keeps its stable
        // module-identity declaration IDs (so independent isolates loading
        // the same file agree). Dynamic REPL chunks and recompilations of an
        // entry/root module get a fresh compile-unit scope.
        let module_identity = if !dynamic && generation == 0 {
            base_identity
        } else {
            let serial = self.next_dynamic_compile_serial;
            self.next_dynamic_compile_serial += 1;
            format!("{}#compile:{}:{}", base_identity, self.id, serial)
        };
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
                module_identity,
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
        let proto_base = self.vm_core_protos.len();
        let (mut compiled, root_id) = crate::interpreter::vm::ir::compile::compile_program_at(
            stmts, &ctx, options, proto_base,
        )?;
        {
            let mut registry = self.nominal_types.borrow_mut();
            for proto in &mut compiled {
                if !proto
                    .constants
                    .iter()
                    .any(|value| matches!(value, Value::RecordType(_) | Value::EnumType(_)))
                {
                    continue;
                }
                let mut next = (**proto).clone();
                for constant in &mut next.constants {
                    match constant {
                        Value::RecordType(typ) => {
                            *constant = Value::RecordType(
                                registry.canonical_or_insert_record(typ.clone()),
                            );
                        }
                        Value::EnumType(typ) => {
                            *constant = Value::EnumType(
                                registry.canonical_or_insert_enum(typ.clone()),
                            );
                        }
                        _ => {}
                    }
                }
                *proto = Rc::new(next);
            }
        }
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
                .map(|s| matches!(s.kind, levitas_syntax::ast::StmtKind::Expr(_)))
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
}

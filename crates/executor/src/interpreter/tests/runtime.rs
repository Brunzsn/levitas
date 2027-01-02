use super::*;


#[test]
fn retained_cells_scaling_is_linear_in_collector_work() {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    let src = "from std.cell import cell\ncells = []\nfor i in range(4000) { cells.append(cell(i)) }\ns = 0\nfor c in cells { s += c.get() }\ns";
    let tokens = lexer::lex(src).expect("lex");
    let stmts = parser::parse(tokens).expect("parse");
    let value = interp.run_repl(&stmts).expect("run").expect("trailing value");
    assert_eq!(value, Value::int(7_998_000));
    assert_eq!(interp.live_cell_count(), 4000, "every retained cell stays reachable");
    // Deterministic scaling evidence: full sweeps are
    // geometrically spaced (dozens, not 4000/16=250), nursery
    // sweeps carry the frequent trigger, and total discovered
    // graph nodes stay linear in N (a full sweep every 16
    // creations would visit ~N^2/32 nodes).
    assert!(interp.scoped_sweep_count() <= 20, "full sweeps: {}", interp.scoped_sweep_count());
    assert!(interp.collector.nursery_sweep_count() > 0, "nursery sweeps must engage for large heaps");
    let visited = interp.scoped_collector_nodes_visited();
    assert!(visited <= 8 * 4000, "nodes visited {visited} must stay linear for 4000 retained cells");
}


#[test]
fn loaded_module_index_preserves_first_match() {
    let loaded = vec![
        LoadedModule { id: 7, stmts: Vec::new(), decls: Vec::new() },
        LoadedModule { id: 3, stmts: Vec::new(), decls: Vec::new() },
        LoadedModule { id: 7, stmts: Vec::new(), decls: Vec::new() },
    ];
    let by_id = loaded_module_index(&loaded);
    assert_eq!(by_id.len(), 2);
    assert_eq!(by_id[&7], 0, "duplicate id keeps the first entry");
    assert_eq!(by_id[&3], 1);
}


#[test]
fn module_init_planning_is_dependency_ordered_at_scale() {
    // Wide diamond: root imports COUNT leaves, every leaf imports
    // one shared base. `loaded` is in reverse visitation order
    // (leaves COUNT..1, base, root), the worst case for a
    // per-module linear scan of `loaded` (quadratic in COUNT).
    const COUNT: usize = 50_000;
    const BASE: usize = COUNT + 1;
    fn decl(binding: &str, dep: usize) -> ImportDeclInfo {
        ImportDeclInfo {
            dotted: format!("m{dep}"),
            kind: ImportKind::Import { binding: binding.to_string() },
            dep_id: Some(dep),
            reexport: false,
        }
    }
    let mut interp = Interpreter::new();
    for i in 1..=BASE {
        interp.loader.modules.push(ModuleEnv::new(format!("m{i}"), Rc::from(format!("test:{i}").as_str())));
    }
    let mut loaded: Vec<LoadedModule> = Vec::with_capacity(COUNT + 2);
    for dep in (1..=COUNT).rev() {
        loaded.push(LoadedModule { id: dep, stmts: Vec::new(), decls: vec![decl("base", BASE)] });
    }
    loaded.push(LoadedModule { id: BASE, stmts: Vec::new(), decls: Vec::new() });
    let mut root_decls = Vec::with_capacity(COUNT);
    for dep in 1..=COUNT {
        root_decls.push(decl(&format!("m{dep}"), dep));
    }
    loaded.push(LoadedModule { id: 0, stmts: Vec::new(), decls: root_decls });

    let steps = interp.module_init_steps(&mut loaded, 0);

    // Dependency-first order, shared base exactly once (planned
    // dedupe), leaves in decl order, root last.
    let runs: Vec<usize> = steps.iter().filter_map(|s| match s {
        vm::InitStep::Run { module_id, .. } => Some(*module_id),
        _ => None,
    }).collect();
    let freezes: Vec<usize> = steps.iter().filter_map(|s| match s {
        vm::InitStep::Freeze { module_id } => Some(*module_id),
        _ => None,
    }).collect();
    let mut expected_runs: Vec<usize> = Vec::with_capacity(COUNT + 2);
    expected_runs.push(BASE);
    expected_runs.extend(1..=COUNT);
    expected_runs.push(0);
    assert_eq!(runs, expected_runs);
    assert_eq!(freezes, expected_runs, "each module freezes right after its run, in run order");
    let binds: Vec<(usize, usize)> = steps.iter().filter_map(|s| match s {
        vm::InitStep::Bind { importer, decl } => Some((*importer, decl.dep_id.expect("resolved dep"))),
        _ => None,
    }).collect();
    assert_eq!(binds.len(), 2 * COUNT, "one bind per import edge (root->leaf and leaf->base)");
    assert_eq!(binds[0], (1, BASE));
    assert_eq!(binds[1], (0, 1));
    assert_eq!(binds[2], (2, BASE));
    assert_eq!(binds[3], (0, 2));
    assert_eq!(*binds.last().expect("binds present"), (0, COUNT));
    assert_eq!(binds.iter().filter(|b| b.1 == BASE).count(), COUNT, "every leaf binds the shared base");
    assert_eq!(steps.len(), 4 * COUNT + 4);
}


#[test]
fn evict_uninitialized_from_module_cache_keeps_initialized_and_root() {
    let mut interp = Interpreter::new();
    for i in 1..=3 {
        interp.loader.modules.push(ModuleEnv::new(format!("m{i}"), Rc::from(format!("test:{i}").as_str())));
    }
    interp.loader.modules[2].initialized = true;
    interp.loader.module_cache.insert("repl:root".to_string(), 0);
    interp.loader.module_cache.insert("test:1".to_string(), 1);
    interp.loader.module_cache.insert("test:1-alias".to_string(), 1);
    interp.loader.module_cache.insert("test:2".to_string(), 2);
    interp.loader.module_cache.insert("test:3".to_string(), 3);
    interp.evict_uninitialized_from_module_cache(&[0, 1, 2, 3]);
    assert_eq!(interp.loader.module_cache.len(), 2, "only root and the initialized module stay cached");
    assert_eq!(interp.loader.module_cache.get("repl:root"), Some(&0));
    assert_eq!(interp.loader.module_cache.get("test:2"), Some(&2));
}



#[test]
fn failed_import_retries_reuse_module_env_slots() {
    let dir = std::env::temp_dir().join(format!(
        "levitas-executor-module-env-reuse-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp project");
    std::fs::write(dir.join("b.lv"), "value: int = 1\n").expect("write b");
    std::fs::write(
        dir.join("a.lv"),
        "import b\nrecord RetryRec { value }\nenum RetryEnum { One }\nthrow \"a-boom\"\n",
    )
    .expect("write a");
    let mut interp = Interpreter::new();
    interp.set_project_root(dir.clone());
    let tokens = lexer::lex("import a\n").expect("lex");
    let stmts = parser::parse(tokens).expect("parse");
    let mut baseline = None;
    for attempt in 0..5 {
        assert!(interp.run_repl(&stmts).is_err());
        assert_eq!(
            interp.module_env_count(),
            3,
            "failed imports must reuse reclaimed module env slots"
        );
        let observed = (
            interp.core_proto_count(),
            interp.nominal_type_count(),
            interp.module_env_count(),
        );
        if let Some(expected) = baseline {
            assert_eq!(
                observed, expected,
                "failed import retry {} must not leak protos or nominal types",
                attempt
            );
        } else {
            baseline = Some(observed);
        }
    }
    std::fs::write(dir.join("a.lv"), "value: int = 2\n").expect("fix a");
    interp.run_repl(&stmts).expect("import a after fix");
    assert_eq!(interp.module_env_count(), 3);
    assert!(interp.get_global("a").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_import_with_escaped_closure_keeps_original_module_env() {
    let dir = std::env::temp_dir().join(format!(
        "levitas-executor-module-escape-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp project");
    std::fs::write(
        dir.join("b.lv"),
        "from std.cell import cell\nstore: cell<(x: int) -> int> = cell((x: int) => x)\n",
    )
    .expect("write b");
    std::fs::write(
        dir.join("a.lv"),
        "import b\n_offset: int = 10\nfunction _f(x: int) -> int { return x + _offset }\nb.store.set(_f)\nthrow \"a-boom\"\n",
    )
    .expect("write a");
    std::fs::write(dir.join("c.lv"), "value: int = 1\n").expect("write c");
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    interp.set_project_root(dir.clone());
    let run = |interp: &mut Interpreter, src: &str| {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse(tokens).expect("parse");
        interp.run_repl(&stmts)
    };
    run(&mut interp, "import b\n").expect("import b");
    assert!(run(&mut interp, "import a\n").is_err());
    run(&mut interp, "import c\n").expect("import c");
    let value = run(&mut interp, "b.store.get()(1)\n")
        .expect("call escaped closure")
        .expect("trailing value");
    assert_eq!(
        value,
        Value::int(11),
        "escaped closure must keep a's globals rather than reading c's env"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_import_with_channel_escaped_closure_keeps_original_module_env() {
    let dir = std::env::temp_dir().join(format!(
        "levitas-executor-module-channel-escape-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp project");
    std::fs::write(
        dir.join("b.lv"),
        "from std.channel import channel\nch = channel(1)\n",
    )
    .expect("write b");
    std::fs::write(
        dir.join("a.lv"),
        "import b\n_offset: int = 10\nfunction _f(x: int) -> int { return x + _offset }\nawait b.ch.send(_f)\nthrow \"a-boom\"\n",
    )
    .expect("write a");
    std::fs::write(dir.join("c.lv"), "value: int = 1\n").expect("write c");
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    interp.set_project_root(dir.clone());
    let run = |interp: &mut Interpreter, src: &str| {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse(tokens).expect("parse");
        interp.run_repl(&stmts)
    };
    run(&mut interp, "import b\n").expect("import b");
    assert!(run(&mut interp, "import a\n").is_err());
    run(&mut interp, "import c\n").expect("import c");
    let value = run(&mut interp, "pair = await b.ch.receive()\nf = pair.value\nf(1)\n")
        .expect("call channel escaped closure")
        .expect("trailing value");
    assert_eq!(
        value,
        Value::int(11),
        "channel-escaped closure must keep a's globals rather than reading c's env"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_import_with_escaped_task_keeps_original_module_env() {
    let dir = std::env::temp_dir().join(format!(
        "levitas-executor-module-task-escape-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp project");
    std::fs::write(
        dir.join("b.lv"),
        "from std.cell import cell\nasync function seed() -> int { return 0 }\ntstore: cell<task<int>> = cell(seed())\n",
    )
    .expect("write b");
    std::fs::write(
        dir.join("a.lv"),
        "import b\n_offset: int = 10\nasync function _w() -> int { return _offset }\nb.tstore.set(_w())\nthrow \"a-boom\"\n",
    )
    .expect("write a");
    std::fs::write(dir.join("c.lv"), "value: int = 1\n").expect("write c");
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    interp.set_project_root(dir.clone());
    let run = |interp: &mut Interpreter, src: &str| {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse(tokens).expect("parse");
        interp.run_repl(&stmts)
    };
    run(&mut interp, "import b\n").expect("import b");
    assert!(run(&mut interp, "import a\n").is_err());
    run(&mut interp, "import c\n").expect("import c");
    let value = run(&mut interp, "await b.tstore.get()\n")
        .expect("await escaped task")
        .expect("trailing value");
    assert_eq!(
        value,
        Value::int(10),
        "escaped task must run with a's original globals rather than c's env"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn repeated_escaping_retries_reclaim_old_quarantine_and_avoid_false_positive() {
    let dir = std::env::temp_dir().join(format!(
        "levitas-executor-module-escape-reclaim-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp project");
    std::fs::write(
        dir.join("b.lv"),
        "from std.cell import cell\nstore: cell<(x: int) -> int> = cell((x: int) => x)\n",
    )
    .expect("write b");
    std::fs::write(
        dir.join("a.lv"),
        "import b\n_offset: int = 10\nrecord EscRec { value }\nfunction _f(x: int) -> int { return x + _offset }\nb.store.set(_f)\nthrow \"a-boom\"\n",
    )
    .expect("write a");
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    interp.set_project_root(dir.clone());
    let run = |interp: &mut Interpreter, src: &str| {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse(tokens).expect("parse");
        interp.run_repl(&stmts)
    };
    run(&mut interp, "import b\n").expect("import b");
    let mut samples = Vec::new();
    for _ in 0..6 {
        assert!(run(&mut interp, "import a\n").is_err());
        samples.push((
            interp.core_proto_count(),
            interp.nominal_type_count(),
            interp.module_env_count(),
            interp.quarantined_modules.len(),
            interp.vm_core_protos.len(),
        ));
        assert_eq!(
            interp.quarantined_modules.len(),
            1,
            "only the latest escaped incarnation stays quarantined"
        );
    }
    // Active protos, the raw proto table, nominal declarations, module
    // slots, and quarantine count all stay constant from the first escaping
    // retry once the old escaped closure is reclaimed on each overwrite.
    assert!(
        samples.iter().all(|sample| *sample == samples[0]),
        "escaping retries must keep all retained state bounded: {:?}",
        samples
    );

    // A retry that does not escape must not quarantine its new env merely
    // because the old quarantined closure keeps the same canonical identity.
    std::fs::write(dir.join("a.lv"), "import b\nthrow \"a-no-escape\"\n").expect("rewrite a");
    assert!(run(&mut interp, "import a\n").is_err());
    assert_eq!(
        interp.quarantined_modules.len(),
        1,
        "no-escape retry must not create a second quarantine"
    );
    assert_eq!(interp.core_proto_count(), samples[0].0);
    assert_eq!(interp.nominal_type_count(), samples[0].1);
    let value = run(&mut interp, "b.store.get()(5)\n")
        .expect("call old escaped closure")
        .expect("trailing value");
    assert_eq!(value, Value::int(15));

    // Overwriting the shared cell makes the old escaped incarnation
    // unreachable; a successful REPL execution reclaims its env/protos/nominal.
    run(&mut interp, "b.store.set((x: int) => x)\n").expect("overwrite escaped closure");
    assert!(
        interp.quarantined_modules.is_empty(),
        "unreachable escaped incarnation must be reclaimed"
    );
    assert_eq!(interp.nominal_type_count(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_transfer_preparation_does_not_disable_quarantine_reclamation() {
    let dir = std::env::temp_dir().join(format!(
        "levitas-executor-module-failed-prep-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp project");
    std::fs::write(
        dir.join("b.lv"),
        "from std.cell import cell\nstore: cell<(x: int) -> int> = cell((x: int) => x)\n",
    )
    .expect("write b");
    std::fs::write(
        dir.join("a.lv"),
        "import b\n_offset: int = 10\nrecord PrepRec { value }\nfunction _f(x: int) -> int { return x + _offset }\nb.store.set(_f)\nthrow \"a-boom\"\n",
    )
    .expect("write a");
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    interp.set_project_root(dir.clone());
    let run = |interp: &mut Interpreter, src: &str| {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse(tokens).expect("parse");
        interp.run_repl(&stmts)
    };
    run(&mut interp, "import b\n").expect("import b");
    assert!(interp.prepare_module_transfer(&Value::int(1), &[]).is_err());
    assert_eq!(
        interp.shared_proto_floor.get(),
        0,
        "failed preparation must not freeze proto slots"
    );
    run(&mut interp, "function keep(x: int) -> int { return x }\n").expect("declare keep");
    let keep = interp.get_global("keep").expect("keep binding");
    assert!(
        interp
            .prepare_module_transfer(&keep, &[Value::task(1)])
            .is_err(),
        "task arguments are non-transferable"
    );
    assert_eq!(
        interp.shared_proto_floor.get(),
        0,
        "failed snapshot walk must not freeze proto slots"
    );

    let mut samples = Vec::new();
    for _ in 0..5 {
        assert!(run(&mut interp, "import a\n").is_err());
        samples.push((
            interp.core_proto_count(),
            interp.nominal_type_count(),
            interp.module_env_count(),
            interp.quarantined_modules.len(),
            interp.vm_core_protos.len(),
        ));
    }
    assert!(
        samples.iter().all(|sample| *sample == samples[0]),
        "failed preparations must leave escaping retries bounded: {:?}",
        samples
    );
    run(&mut interp, "b.store.set((x: int) => x)\n").expect("overwrite escaped closure");
    assert!(interp.quarantined_modules.is_empty());
    assert_eq!(interp.nominal_type_count(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shared_program_floor_keeps_post_floor_escapes_reclaimable() {
    let dir = std::env::temp_dir().join(format!(
        "levitas-executor-module-shared-floor-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp project");
    std::fs::write(
        dir.join("b.lv"),
        "from std.cell import cell\nstore: cell<(x: int) -> int> = cell((x: int) => x)\n",
    )
    .expect("write b");
    std::fs::write(
        dir.join("a.lv"),
        "import b\n_offset: int = 10\nrecord FloorRec { value }\nfunction _f(x: int) -> int { return x + _offset }\nb.store.set(_f)\nthrow \"a-boom\"\n",
    )
    .expect("write a");
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    interp.set_project_root(dir.clone());
    let run = |interp: &mut Interpreter, src: &str| {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse(tokens).expect("parse");
        interp.run_repl(&stmts)
    };
    run(&mut interp, "import b\n").expect("import b");
    let mut dest = Interpreter::new();
    dest.share_compiled_program_from(&interp).expect("share compiled program");
    let floor = interp.shared_proto_floor.get();
    assert!(floor > 0, "sharing must freeze the handed-out proto prefix");
    assert_eq!(dest.shared_proto_floor.get(), floor);

    let mut samples = Vec::new();
    for _ in 0..5 {
        assert!(run(&mut interp, "import a\n").is_err());
        assert_eq!(interp.shared_proto_floor.get(), floor);
        assert_eq!(interp.quarantined_modules.len(), 1);
        samples.push((
            interp.core_proto_count(),
            interp.nominal_type_count(),
            interp.module_env_count(),
            interp.vm_core_protos.len(),
        ));
    }
    assert!(
        samples.iter().all(|sample| *sample == samples[0]),
        "post-floor escaping retries must stay bounded: {:?}",
        samples
    );
    assert!(
        samples[0].3 >= floor,
        "proto table must retain the immutable shared prefix"
    );
    run(&mut interp, "b.store.set((x: int) => x)\n").expect("overwrite escaped closure");
    assert!(interp.quarantined_modules.is_empty());
    assert_eq!(interp.nominal_type_count(), 0);
    assert!(interp.vm_core_protos.len() <= samples[0].3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn frozen_shared_prefix_quarantine_stays_immutable_and_post_floor_retries_reclaim() {
    let dir = std::env::temp_dir().join(format!(
        "levitas-executor-module-frozen-quarantine-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp project");
    std::fs::write(
        dir.join("b.lv"),
        "from std.cell import cell\nstore: cell<(x: int) -> int> = cell((x: int) => x)\n",
    )
    .expect("write b");
    std::fs::write(
        dir.join("a.lv"),
        "import b\n_offset: int = 10\nrecord FrozenRec { value }\nfunction _f(x: int) -> int { return x + _offset }\nb.store.set(_f)\nthrow \"a-boom\"\n",
    )
    .expect("write a");
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    interp.set_project_root(dir.clone());
    let run = |interp: &mut Interpreter, src: &str| {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse(tokens).expect("parse");
        interp.run_repl(&stmts)
    };
    run(&mut interp, "import b\n").expect("import b");
    assert!(run(&mut interp, "import a\n").is_err());

    let frozen_id = *interp
        .quarantined_modules
        .keys()
        .next()
        .expect("escaped module quarantined");
    let frozen_cp = interp
        .quarantined_modules
        .get(&frozen_id)
        .cloned()
        .expect("frozen checkpoint");
    assert!(frozen_cp.proto_len > 0);
    let active_before = interp.core_proto_count();
    let nominal_before = interp.nominal_type_count();
    let env_identity = interp.loader.modules[frozen_id].identity.clone();
    let frozen_ptrs: Vec<usize> = (frozen_cp.proto_base..frozen_cp.proto_base + frozen_cp.proto_len)
        .map(|slot| Rc::as_ptr(&interp.vm_core_protos[slot]) as usize)
        .collect();

    let mut dest = Interpreter::new();
    dest.share_compiled_program_from(&interp)
        .expect("share compiled program");
    let floor = interp.shared_proto_floor.get();
    assert!(floor >= frozen_cp.proto_base + frozen_cp.proto_len);
    assert_eq!(interp.core_proto_count(), active_before);
    assert_eq!(interp.nominal_type_count(), nominal_before);

    let b_id = interp
        .loader
        .modules
        .iter()
        .position(|env| env.display == "b")
        .expect("b module");
    let clear_store = |interp: &mut Interpreter| {
        let store = interp.loader.modules[b_id]
            .global_get("store")
            .cloned()
            .expect("store binding");
        let Value::Cell(store) = store else {
            panic!("store must be a cell");
        };
        store.set(Value::None);
    };
    clear_store(&mut interp);
    interp.reclaim_unreachable_quarantined_modules();
    assert!(
        interp.quarantined_modules.contains_key(&frozen_id),
        "frozen quarantine must stay alive beneath shared floor"
    );
    assert_eq!(interp.core_proto_count(), active_before);
    assert_eq!(interp.nominal_type_count(), nominal_before);
    assert!(interp.loader.modules[frozen_id].quarantined);
    assert_eq!(interp.loader.modules[frozen_id].identity, env_identity);
    for (offset, expected) in frozen_ptrs.iter().enumerate() {
        let slot = frozen_cp.proto_base + offset;
        assert_eq!(Rc::as_ptr(&interp.vm_core_protos[slot]) as usize, *expected);
    }
    let frozen_record = interp.vm_core_protos
        [frozen_cp.proto_base..frozen_cp.proto_base + frozen_cp.proto_len]
        .iter()
        .find_map(|proto| {
            proto.constants.iter().find_map(|value| match value {
                Value::RecordType(typ) => Some(typ.clone()),
                _ => None,
            })
        })
        .expect("frozen record constant");
    let canonical = interp
        .nominal_types
        .borrow_mut()
        .canonical_or_insert_record(frozen_record.clone());
    assert!(
        Rc::ptr_eq(&canonical, &frozen_record),
        "frozen nominal registry entry must remain canonical"
    );

    let mut samples = Vec::new();
    for _ in 0..4 {
        assert!(run(&mut interp, "import a\n").is_err());
        assert!(interp.quarantined_modules.contains_key(&frozen_id));
        assert_eq!(interp.quarantined_modules.len(), 2);
        samples.push((
            interp.core_proto_count(),
            interp.nominal_type_count(),
            interp.module_env_count(),
            interp.vm_core_protos.len(),
        ));
    }
    assert!(
        samples.iter().all(|sample| *sample == samples[0]),
        "post-floor escaping retries must reclaim and stay bounded: {:?}",
        samples
    );
    clear_store(&mut interp);
    interp.reclaim_unreachable_quarantined_modules();
    assert!(interp.quarantined_modules.contains_key(&frozen_id));
    assert_eq!(interp.quarantined_modules.len(), 1);
    assert_eq!(interp.core_proto_count(), active_before);
    assert_eq!(interp.nominal_type_count(), nominal_before);
    assert_eq!(interp.loader.modules[frozen_id].identity, env_identity);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nursery_sweep_reclaims_new_cycle_under_large_retained_heap() {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    let run = |interp: &mut Interpreter, src: &str| {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse(tokens).expect("parse");
        interp.run_repl(&stmts).expect("run");
    };
    run(&mut interp, "from std.cell import cell\ncells = []\nfor i in range(300) { cells.append(cell(i)) }");
    assert_eq!(interp.live_cell_count(), 300);
    // A fresh self-cycle dropped under a large retained heap is
    // young garbage: the next nursery sweep (triggered by the
    // following 16 creations) must reclaim it, not wait for a
    // full sweep, and must not touch the retained cells.
    run(&mut interp, "g = cell(none)\ng.set(g)\ng = none\nfor i in range(16) { cells.append(cell(i)) }");
    assert_eq!(interp.live_cell_count(), 316, "young cycle reclaimed, retained cells intact");
}


#[test]
fn handle_free_script_pays_no_collector_work() {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    let tokens = lexer::lex("xs = [1, 2, 3]\nxs.append(4)\nxs.length()").expect("lex");
    let stmts = parser::parse(tokens).expect("parse");
    let value = interp.run_repl(&stmts).expect("run").expect("trailing value");
    assert_eq!(value, Value::int(4));
    assert_eq!(interp.collector.scoped_sweep_count(), 0);
    assert_eq!(interp.collector.nursery_sweep_count(), 0);
    assert_eq!(interp.scoped_collector_nodes_visited(), 0);
    assert!(interp.collector.nursery_cells.is_empty() && interp.collector.nursery_tasks.is_empty() && interp.collector.nursery_channels.is_empty());
}


#[test]
fn cell_free_deep_registration_is_gated_and_free() {
    let mut interp = Interpreter::new();
    // No cell has ever existed: container results (native/host
    // boundaries) must not be scanned, allocated for, or registered.
    interp.register_cells_deep(&Value::int(1));
    interp.register_cells_deep(&Value::list(vec![Value::int(1), Value::list(vec![Value::int(2)])]));
    interp.register_cells_deep(&Value::str("x"));
    assert!(interp.collector.live_cells.is_empty());
    assert_eq!(interp.collector.cell_creations_since_sweep, 0);
    assert!(!interp.collector.cells_ever_existed);
    // A top-level cell still registers O(1) and flips the gate.
    let top = Value::cell(Value::int(1));
    interp.register_cells_deep(&top);
    assert!(interp.collector.cells_ever_existed);
    assert_eq!(interp.live_cell_count(), 1);
    // Re-registering a known handle is a no-op for the trigger.
    let known = Value::cell(Value::int(2));
    interp.register_cell_value(&known);
    let creations = interp.collector.cell_creations_since_sweep;
    interp.register_cell_value(&known);
    interp.register_cell_value(&known);
    assert_eq!(interp.collector.cell_creations_since_sweep, creations);
}


#[test]
fn scoped_sweep_armed_preserves_per_kind_thresholds() {
    // The single armed bool must reproduce the
    // `any single per-kind counter >= 16` trigger exactly. Mixed
    // creations summing past 16 do NOT arm; the 16th creation of
    // one kind does, for each kind independently.
    let mut interp = Interpreter::new();
    let mut cells = Vec::new();
    for _ in 0..15 {
        let c = Value::cell(Value::None);
        interp.register_cell_value(&c);
        cells.push(c);
    }
    let mut tasks = Vec::new();
    for _ in 0..15 {
        tasks.push(interp.vm_make_task(vm::TaskKind::ModuleInit, false));
    }
    assert_eq!(interp.collector.cell_creations_since_sweep, 15);
    assert_eq!(interp.collector.task_creations_since_sweep, 15);
    assert!(!interp.collector.scoped_sweep_armed, "15 cells + 15 tasks must not arm");
    interp.maybe_collect_scoped_cycles();
    assert_eq!(interp.collector.scoped_sweep_count(), 0);
    assert_eq!(interp.collector.nursery_sweep_count(), 0);
    assert!(!interp.collector.scoped_sweep_armed);
    // The 16th cell arms; the safepoint sweep disarms and resets
    // every per-kind counter together.
    let c = Value::cell(Value::None);
    interp.register_cell_value(&c);
    cells.push(c);
    assert!(interp.collector.scoped_sweep_armed);
    interp.scoped_cycle_safepoint();
    assert!(!interp.collector.scoped_sweep_armed);
    assert_eq!(interp.collector.cell_creations_since_sweep, 0);
    assert_eq!(interp.collector.task_creations_since_sweep, 0);
    assert_eq!(interp.collector.channel_creations_since_sweep, 0);
    // Tasks arm independently on their own 16th registration
    // (already-registered handles from before the reset do not
    // recount).
    for n in 1..=16 {
        tasks.push(interp.vm_make_task(vm::TaskKind::ModuleInit, false));
        assert_eq!(interp.collector.scoped_sweep_armed, n == 16, "after {n} new tasks");
    }
    drop(cells);
    drop(tasks);

    // Channels arm independently on their 16th adoption.
    let mut interp2 = Interpreter::new();
    let mut channels = Vec::new();
    for id in 0..16u64 {
        let ch = Value::channel_with_capacity(987_000 + id, 1);
        interp2.note_channel_value(&ch);
        channels.push(ch);
        assert_eq!(interp2.collector.scoped_sweep_armed, id == 15, "after {} channels", id + 1);
    }
    assert_eq!(interp2.collector.channel_creations_since_sweep, 16);
    drop(channels);
}


#[test]
fn internal_roots_are_evicted_when_their_drive_returns() {
    let mut interp = Interpreter::new();
    run_on(
        &mut interp,
        "function add(a, b) { return a + b }\nasync function later() { return 7 }\nfunction boom() { return 1 / 0 }",
    )
    .expect("run");
    let add = interp.get_global("add").expect("add");
    // Module initialization drives an internal root task too; it must not linger.
    assert!(interp.tasks.is_empty(), "module-init root leaked: {} task(s)", interp.tasks.len());

    for i in 0..256i64 {
        let out = interp.call_function(&add, &[Value::int(i), Value::int(1)]).expect("call add");
        assert_eq!(out, Value::int(i + 1));
    }
    assert!(interp.tasks.is_empty(), "sync call_function leaked {} internal root task(s)", interp.tasks.len());

    let boom = interp.get_global("boom").expect("boom");
    assert!(interp.call_function(&boom, &[]).is_err(), "boom must fail");
    assert!(interp.tasks.is_empty(), "failed call_function leaked its internal root task");

    let later = interp.get_global("later").expect("later");
    let task = interp.call_function(&later, &[]).expect("async call returns task");
    assert_eq!(interp.tasks.len(), 1, "async call registers only the returned user task");
    let waited = interp.await_task(&task).expect("await task");
    assert_eq!(waited, Value::int(7));
    assert_eq!(interp.tasks.len(), 1, "await_task leaked its internal root task");
    drop(task);
}


#[test]
fn internal_module_init_task_does_not_open_deep_scan_gate() {
    // The internal ModuleInit root task lives in `tasks` for
    // the whole script, so gating on `tasks.is_empty()` forced a
    // deep scan (HashSet + Vec growth) of every compound native/
    // host result. With only that internal task present, container
    // results must not be scanned at all: the pop counter is
    // the deterministic witness (the scan loop is the only place
    // the scratch seen set/stack grow).
    let mut interp = Interpreter::new();
    let _root = interp.vm_make_task(vm::TaskKind::ModuleInit, true);
    assert!(!interp.tasks.is_empty(), "internal root task is registered");
    assert!(!interp.has_user_tasks(), "internal tasks never count as user tasks");
    assert_eq!(interp.collector.user_task_registrations, 0);
    interp.register_cells_deep(&Value::list(vec![Value::int(1), Value::list(vec![Value::int(2)])]));
    interp.register_cells_deep(&Value::str("x"));
    assert_eq!(interp.collector.deep_registration_nodes_visited(), 0, "no scan ran for a handle-free container");
    assert!(interp.collector.live_cells.is_empty());
}


#[test]
fn user_task_registration_opens_deep_scan_and_registers_nested_handles() {
    // A user task enables deep scanning of compound results and
    // registers nested bare tasks at the boundary.
    let mut interp = Interpreter::new();
    let _user = interp.vm_make_task(vm::TaskKind::YieldNow, false);
    assert_eq!(interp.collector.user_task_registrations, 1);
    assert!(interp.has_user_tasks());
    assert_eq!(interp.live_task_count(), 1);
    let bare = Value::task(987_654_321);
    let nested = Value::list(vec![Value::int(1), bare]);
    let before = interp.collector.deep_registration_nodes_visited();
    interp.register_cells_deep(&nested);
    assert!(interp.collector.deep_registration_nodes_visited() > before, "scan ran once a user task exists");
    assert_eq!(interp.live_task_count(), 2, "nested bare task registered as an orphan shell");
    // A native-returned cell nested in a container registers too.
    let cell = Value::cell(Value::int(7));
    let with_cell = Value::list(vec![cell]);
    interp.register_cells_deep(&with_cell);
    assert_eq!(interp.live_cell_count(), 1);
    drop(with_cell);
}


#[test]
fn cell_and_channel_nested_in_native_result_register_via_epoch_gate() {
    // Correctness for the epoch path: a first cell/channel
    // arriving nested inside a native/host container (none ever
    // registered here, no user tasks) still registers, because
    // construction on this thread bumped the creation epoch.
    let mut interp = Interpreter::new();
    assert_eq!(interp.collector.user_task_registrations, 0);
    let cell = Value::cell(Value::int(3));
    let with_cell = Value::list(vec![Value::list(vec![cell])]);
    interp.register_cells_deep(&with_cell);
    assert_eq!(interp.live_cell_count(), 1);
    assert!(interp.collector.cells_ever_existed);
    drop(with_cell);
    let ch = Value::channel_with_capacity(987_660, 1);
    let shared = ch.as_channel_shared().expect("channel shared core");
    assert_eq!(shared.external_ref_count(), 1, "creation charge only");
    let with_ch = Value::list(vec![ch]);
    interp.register_cells_deep(&with_ch);
    assert!(interp.collector.channels_ever_existed);
    assert_eq!(interp.collector.live_channels.len(), 1);
    assert_eq!(shared.external_ref_count(), 1, "native-boundary noting never charges an external reference");
}


#[test]
fn divmod_loop_script_correct_and_scan_free() {
    // This script creates no cells/channels/user tasks, so the
    // 10,000 compound divmod results must not deep-scan. Warm up
    // first so one-time import/module work is outside the delta.
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    let run = |interp: &mut Interpreter, src: &str| {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse(tokens).expect("parse");
        interp.run_repl(&stmts).expect("run")
    };
    let _ = run(&mut interp, "from std.math import divmod\ns = 0\nfor i in range(3) { pair = divmod(i + 1, 3); s += pair.first + pair.second }\ns");
    let before = interp.collector.deep_registration_nodes_visited();
    let value = run(&mut interp, "s = 0\nfor i in range(10000) { pair = divmod(i + 1, 3); s += pair.first + pair.second }\ns").expect("trailing value");
    let expected: i64 = (1..=10_000).map(|i: i64| i / 3 + i % 3).sum();
    assert_eq!(value, Value::int(expected));
    assert_eq!(interp.collector.user_task_registrations, 0);
    assert_eq!(interp.collector.deep_registration_nodes_visited(), before, "divmod results were not deep-scanned");
}


#[test]
fn adopt_roots_shares_seen_across_aliased_roots_and_charges_once() {
    // R roots aliasing one shared graph must be adopted in
    // O(distinct nodes + roots), with each distinct channel
    // wrapper charged exactly once and every distinct cell
    // registered, however many roots reach it.
    let mut interp = Interpreter::new();
    let ch = Value::channel_with_capacity(987_654, 1);
    let shared_ch = ch.as_channel_shared().expect("channel shared core");
    assert_eq!(shared_ch.external_ref_count(), 1, "creation charge only");
    let ch2 = Value::channel_with_capacity(987_655, 1);
    let shared_ch2 = ch2.as_channel_shared().expect("channel shared core");
    // Shared graph: 64 scalars + cell(ch) + ch itself.
    let cell_a = Value::cell(ch.clone());
    let mut items: Vec<Value> = (0..64).map(Value::int).collect();
    items.push(cell_a.clone());
    items.push(ch.clone());
    let shared = Value::list(items);
    // Distinct cell wrapping a DISTINCT channel wrapper.
    let cell_b = Value::cell(ch2.clone());

    // 32 aliased roots of the shared graph, a bare-cell root
    // whose interior the shared graph already covers, a bare
    // channel root, the distinct cell, and one more alias
    // standing in for the callable/arg roots of a transfer.
    let mut roots: Vec<&Value> = Vec::new();
    for _ in 0..32 {
        roots.push(&shared);
    }
    roots.push(&cell_a);
    roots.push(&ch);
    roots.push(&cell_b);
    roots.push(&shared);
    interp.adopt_values_deep_roots(&roots);

    // Exactly one charge per distinct wrapper despite the
    // aliasing; both distinct cells registered.
    assert_eq!(shared_ch.external_ref_count(), 2, "aliased wrapper charged once");
    assert_eq!(shared_ch2.external_ref_count(), 2, "distinct wrapper charged once");
    assert_eq!(interp.live_channel_count(), 2);
    assert_eq!(interp.live_cell_count(), 2);
    // Exact scan work: first shared root pops the list, its 66
    // children, and cell_a's interior channel (68); each further
    // aliased list root pops once (31 + final 1); the bare-cell
    // root pops once (interior already seen); the bare channel
    // root pops nothing; cell_b pops itself + interior (2).
    // Total 68 + 32 + 1 + 0 + 2 = 103. Per-root adoption would
    // have rescanned the 68-node graph for every aliased root.
    assert_eq!(interp.collector.deep_registration_nodes_visited(), 103);
    assert!(interp.collector.deep_registration_nodes_visited() < 68 * 32 / 4);

    // Interpreter drop releases each charge exactly once; the
    // creation charges held by these test values remain.
    drop(interp);
    assert_eq!(shared_ch.external_ref_count(), 1);
    assert_eq!(shared_ch2.external_ref_count(), 1);
}


#[test]
fn clear_task_runtime_cancels_drops_and_unregisters_pending_host_op_once() {
    use levitas_core::host::{HostOp, HostOpContext, HostWaker, Poll as HostPoll};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc as StdArc, Mutex as StdMutex};

    struct CountingOp {
        cancels: StdArc<AtomicUsize>,
        drops: StdArc<AtomicUsize>,
    }
    impl HostOp for CountingOp {
        fn poll(&mut self, _context: &mut HostOpContext) -> HostPoll<NativeResult> {
            HostPoll::Pending
        }
        fn cancel(&mut self) {
            self.cancels.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl Drop for CountingOp {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct CountingDriver {
        unregisters: StdArc<AtomicUsize>,
        wakers: StdMutex<Vec<usize>>,
    }
    impl HostAsyncDriver for CountingDriver {
        fn name(&self) -> &str {
            "counting-clear-driver"
        }
        fn register_waker(&self, _waker: &HostWaker) -> Result<(), HostError> {
            Err(HostError::host("host async driver does not register wakers"))
        }
        fn schedule_wake(&self, _delay: Duration, _waker: HostWaker) -> Result<(), HostError> {
            Err(HostError::host("host async driver does not schedule wakeups"))
        }
        fn unregister_waker(&self, waker: &HostWaker) {
            self.unregisters.fetch_add(1, Ordering::SeqCst);
            self.wakers.lock().unwrap().push(waker.identity());
        }
    }

    let cancels = StdArc::new(AtomicUsize::new(0));
    let drops = StdArc::new(AtomicUsize::new(0));
    let unregisters = StdArc::new(AtomicUsize::new(0));
    let driver: Option<Arc<dyn HostAsyncDriver>> = Some(Arc::new(CountingDriver {
        unregisters: unregisters.clone(),
        wakers: StdMutex::new(Vec::new()),
    }));

    let mut interp = Interpreter::new();
    let _handle = interp.vm_make_task(vm::TaskKind::Orphan, false);
    let runtime = interp.tasks.values().next().expect("registered task").clone();
    let waker = HostWaker::noop();
    runtime.borrow_mut().host_op = Some(vm::PendingHostOp {
        op: Box::new(CountingOp { cancels: cancels.clone(), drops: drops.clone() }),
        waker: waker.clone(),
        generation: 7,
        line: 0,
        captured_values: Vec::new(),
    });

    clear_task_runtime(&runtime, &driver);
    assert_eq!(cancels.load(Ordering::SeqCst), 1, "cancel exactly once");
    assert_eq!(drops.load(Ordering::SeqCst), 1, "op dropped exactly once");
    assert_eq!(unregisters.load(Ordering::SeqCst), 1, "waker detached from driver exactly once");

    // Clearing again finds no pending operation: counters stay put.
    clear_task_runtime(&runtime, &driver);
    assert_eq!(cancels.load(Ordering::SeqCst), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(unregisters.load(Ordering::SeqCst), 1);
}


// Results of the shared `range()` template cache must
// be indistinguishable from fresh lists under every script
// mutation path (global place, function-local fast path,
// nested places, sort, `copy()`). The sibling result and a
// later `range()` for the same spec are asserted unchanged
// in every case.
#[test]
fn range_template_results_independent_under_script_mutation() {
    // append / push / extend / insert (global place path).
    assert_eq!(
        eval_repr("xs = range(5)\nys = range(5)\nxs.append(9)\n[xs, ys]"),
        "[[0, 1, 2, 3, 4, 9], [0, 1, 2, 3, 4]]"
    );
    assert_eq!(
        eval_repr("xs = range(5)\nys = range(5)\nxs.push(9)\nxs.extend([10])\nxs.insert(0, -1)\n[xs, ys]"),
        "[[-1, 0, 1, 2, 3, 4, 9, 10], [0, 1, 2, 3, 4]]"
    );
    // Index assignment and compound index assignment
    // (`set_final` after a COW descend).
    assert_eq!(
        eval_repr("xs = range(5)\nys = range(5)\nxs[0] = 99\n[xs, ys]"),
        "[[99, 1, 2, 3, 4], [0, 1, 2, 3, 4]]"
    );
    assert_eq!(
        eval_repr("xs = range(5)\nys = range(5)\nxs[1] += 10\n[xs, ys]"),
        "[[0, 11, 2, 3, 4], [0, 1, 2, 3, 4]]"
    );
    // pop / remove / clear.
    assert_eq!(
        eval_repr("xs = range(5)\nys = range(5)\np = xs.pop()\n[p, xs, ys]"),
        "[4, [0, 1, 2, 3], [0, 1, 2, 3, 4]]"
    );
    assert_eq!(
        eval_repr("xs = range(5)\nys = range(5)\nxs.remove(1)\n[xs, ys]"),
        "[[0, 2, 3, 4], [0, 1, 2, 3, 4]]"
    );
    assert_eq!(
        eval_repr("xs = range(5)\nys = range(5)\nxs.clear()\n[xs, ys]"),
        "[[], [0, 1, 2, 3, 4]]"
    );
    // sort through the Place path replaces the sorted
    // variable's value; the sibling keeps the original
    // (descending) order, with and without a key function.
    assert_eq!(
        eval_repr("xs = range(5, 0, -1)\nys = range(5, 0, -1)\nxs.sort()\n[xs, ys]"),
        "[[1, 2, 3, 4, 5], [5, 4, 3, 2, 1]]"
    );
    assert_eq!(
        eval_repr("xs = range(5)\nys = range(5)\nxs.sort((x) => 0 - x)\n[xs, ys]"),
        "[[4, 3, 2, 1, 0], [0, 1, 2, 3, 4]]"
    );
    // Sorting a temporary range result discards the sorted
    // copy (existing value-receiver semantics) and leaves
    // every other result untouched.
    assert_eq!(
        eval_repr("xs = range(5, 0, -1)\nrange(5, 0, -1).sort()\nxs"),
        "[5, 4, 3, 2, 1]"
    );
    // Nested places: mutating the nested range result
    // COW-clones it; a fresh `range(3)` is unaffected.
    assert_eq!(
        eval_repr("outer = [range(3)]\nouter[0].append(9)\n[outer, range(3)]"),
        "[[[0, 1, 2, 9]], [0, 1, 2]]"
    );
    assert_eq!(
        eval_repr("outer = [range(3)]\nouter[0][1] = 99\n[outer, range(3)]"),
        "[[[0, 99, 2]], [0, 1, 2]]"
    );
    // `copy()` shares the `Rc`; mutating the copy leaves
    // the original and the template untouched.
    assert_eq!(
        eval_repr("xs = range(4)\nys = xs.copy()\nys.append(9)\n[xs, ys, range(4)]"),
        "[[0, 1, 2, 3], [0, 1, 2, 3, 9], [0, 1, 2, 3]]"
    );
    // Function locals take the VM local fast path for
    // mutating methods and the local place-assignment path.
    assert_eq!(
        eval_repr("function make() { xs = range(5); xs.append(9); xs[0] = 99; return xs }\n[make(), range(5)]"),
        "[[99, 1, 2, 3, 4, 9], [0, 1, 2, 3, 4]]"
    );
    // A closure producing its own range result per call:
    // both calls mutate their own result only.
    assert_eq!(
        eval_repr("function make() { ys = range(3); ys.append(9); return ys }\n[make(), make(), range(3)]"),
        "[[0, 1, 2, 9], [0, 1, 2, 9], [0, 1, 2]]"
    );
    // Mutating a captured binding stays rejected, so a
    // template result captured by a closure cannot be
    // mutated through the capture at all.
    assert_error(
        "function outer() { xs = range(3); function inner() { xs.append(9) }; inner() }\nouter()",
        "cannot mutate captured binding 'xs' (captured by value; use a cell)"
    );
    // Empty template: appending to one empty result leaves
    // every other empty shape empty.
    assert_eq!(
        eval_repr("xs = range(0)\nys = range(5, 5)\nxs.append(1)\n[xs, ys]"),
        "[[1], []]"
    );
    // Type, equality and repr are exactly as for a fresh
    // list literal.
    assert_eq!(eval_repr("type(range(3))"), "\"list\"");
    assert_eq!(eval_repr("range(3) == [0, 1, 2]"), "true");
    assert_eq!(eval_repr("range(0) == []"), "true");
    assert_eq!(eval_repr("range(3)"), "[0, 1, 2]");
    // Iterating a range result snapshots its `Rc` handle
    // (`OP_FOR_PREPARE`): appending to the variable during
    // iteration COW-clones, so the snapshot still yields
    // exactly the original three elements.
    assert_eq!(
        eval_repr("r = range(3)\ns = 0\nfor x in r { r.append(9); s += x }\n[s, r, range(3)]"),
        "[3, [0, 1, 2, 9, 9, 9], [0, 1, 2]]"
    );
    // The counted `for i in range(...)` fast path is
    // untouched and still never materializes a list.
    assert_eq!(eval_repr("s = 0\nfor i in range(5) { s += i }\ns"), "10");
    assert_eq!(eval_repr("s = 0\nfor i in range(5, 0, -1) { s += i }\ns"), "15");
}

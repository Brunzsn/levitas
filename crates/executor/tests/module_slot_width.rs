#![forbid(unsafe_code)]

//! Regression tests for issue #246: module global/import/export slots use
//! 32-bit encodings, so modules with more than 65,535 bindings neither alias
//! nor truncate.

use levitas_executor::vm::bytecode::core::{decode_all, verify_proto};
use levitas_executor::vm::bytecode::core_isa::CoreOp;
use levitas_executor::vm::ir::compile::compile_program_at;
use levitas_executor::vm::{ModuleContext, RootOptions};
use std::collections::{HashMap, HashSet};

#[test]
fn compiler_preserves_module_slots_beyond_u16() {
    let source = "from dep import foo\nimport ns\ng = foo\na = ns.answer\na = g\na\n";
    let tokens = levitas_syntax::lexer::lex(source).expect("lex");
    let stmts = levitas_syntax::parser::parse(tokens).expect("parse");

    let mut imports = HashSet::new();
    imports.insert("foo".to_string());
    imports.insert("ns".to_string());
    let mut import_slots = HashMap::new();
    import_slots.insert("foo".to_string(), 65_536u32);
    import_slots.insert("ns".to_string(), 65_537u32);
    let mut namespace_imports = HashMap::new();
    namespace_imports.insert("ns".to_string(), 7usize);
    let mut exports = HashMap::new();
    exports.insert("answer".to_string(), 65_538u32);
    let mut module_export_slots = HashMap::new();
    module_export_slots.insert(7usize, exports);
    let mut globals = HashMap::new();
    globals.insert("g".to_string(), 65_536u32);
    globals.insert("a".to_string(), 65_537u32);

    let ctx = ModuleContext {
        module_identity: "main".to_string(),
        globals,
        imports,
        import_slots,
        namespace_imports,
        module_export_slots,
        dynamic: false,
        mutable_globals: false,
    };
    let (protos, _root_id) =
        compile_program_at(&stmts, &ctx, RootOptions::default(), 0)
            .expect("compile must preserve wide module slots");

    let mut store_globals = Vec::new();
    let mut load_globals = Vec::new();
    let mut import_operands = Vec::new();
    let mut attr_exports = Vec::new();
    for proto in &protos {
        verify_proto(proto.as_ref()).expect("proto verify");
        for inst in decode_all(&proto.code).expect("decode") {
            match inst.op {
                CoreOp::StoreGlobal => store_globals.push(inst.a),
                CoreOp::LoadGlobal => load_globals.push(inst.b),
                CoreOp::LoadImport => import_operands.push(inst.b),
                _ => {}
            }
        }
        for desc in &proto.attr_descs {
            attr_exports.push(desc.export);
        }
    }

    assert!(
        store_globals.contains(&65_536) && store_globals.contains(&65_537),
        "store globals: {store_globals:?}"
    );
    assert!(
        load_globals.contains(&65_536) && load_globals.contains(&65_537),
        "load globals: {load_globals:?}"
    );
    assert!(
        import_operands.contains(&65_536) && import_operands.contains(&65_537),
        "import operands: {import_operands:?}"
    );
    assert!(
        attr_exports.contains(&Some(65_538)),
        "attribute exports: {attr_exports:?}"
    );
}

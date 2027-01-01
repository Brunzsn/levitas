#![forbid(unsafe_code)]

use levitas_types::world::{concrete_satisfies, World};
use levitas_types::{
    Constraints, EnumDecl, FieldDef, FuncType, ParamSig, RecordDecl, Ty, TypeExport, VariantDef,
};

fn q_record(world: &mut World) -> u32 {
    let param = world.alloc_type_param("T", Constraints::NONE);
    world.add_record(RecordDecl {
        id: 0,
        name: "Q".to_string(),
        type_params: vec![param.clone()],
        fields: vec![FieldDef {
            name: "v".to_string(),
            ty: Ty::GenericParam {
                id: param.id,
                name: param.name,
                constraints: param.constraints,
            },
            line: 0,
        }],
    })
}

fn q(record_id: u32, arg: Ty) -> Ty {
    Ty::Record(record_id, "Q".to_string(), vec![arg])
}

fn fn_ty() -> Ty {
    Ty::function(FuncType::simple(
        vec![ParamSig {
            name: Some("x".to_string()),
            ty: Ty::Int,
            optional: false,
        }],
        Ty::Int,
    ))
}

fn unconstrained_param(id: u32, name: &str) -> Ty {
    Ty::GenericParam {
        id,
        name: name.to_string(),
        constraints: Constraints::NONE,
    }
}

fn pair_ty(world: &World, first: Ty, second: Ty) -> Ty {
    let pair_id = match world.prelude_type("Pair").expect("Pair prelude type") {
        TypeExport::Record(id, _) => id,
        other => panic!("unexpected Pair export: {other:?}"),
    };
    Ty::Record(pair_id, "Pair".to_string(), vec![first, second])
}

#[test]
fn concrete_satisfies_distinguishes_record_instantiations() {
    let mut world = World::new();
    let q_id = q_record(&mut world);
    let good = q(q_id, Ty::Int);
    let bad_key = q(q_id, fn_ty());
    let bad_eq = q(q_id, unconstrained_param(10_000, "U"));

    // Controls: each instantiation on its own is classified correctly.
    assert_eq!(concrete_satisfies(&good, Constraints::KEY, &world), Some(true));
    assert_eq!(concrete_satisfies(&bad_key, Constraints::KEY, &world), Some(false));

    // The good instantiation is visited first; the bad one must not be skipped.
    let both_key = pair_ty(&world, good.clone(), bad_key);
    assert_eq!(concrete_satisfies(&both_key, Constraints::KEY, &world), Some(false));
    let good_pair = pair_ty(&world, good.clone(), good.clone());
    assert_eq!(concrete_satisfies(&good_pair, Constraints::KEY, &world), Some(true));

    // Eq has the same shared visited-key path.
    let both_eq = pair_ty(&world, good, bad_eq);
    assert_eq!(concrete_satisfies(&both_eq, Constraints::EQ, &world), Some(false));
}

#[test]
fn concrete_satisfies_distinguishes_enum_instantiations() {
    let mut world = World::new();
    let q_id = q_record(&mut world);
    let good = q(q_id, Ty::Int);
    let bad_fn = q(q_id, fn_ty());
    let bad_eq = q(q_id, unconstrained_param(20_000, "U"));

    let mixed_id = world.add_enum(EnumDecl {
        id: 0,
        name: "Mixed".to_string(),
        type_params: vec![],
        variants: vec![VariantDef {
            name: "V".to_string(),
            fields: vec![
                FieldDef { name: "ok".to_string(), ty: good.clone(), line: 0 },
                FieldDef { name: "bad".to_string(), ty: bad_fn, line: 0 },
            ],
            line: 0,
        }],
    });
    let mixed_eq_id = world.add_enum(EnumDecl {
        id: 0,
        name: "MixedEq".to_string(),
        type_params: vec![],
        variants: vec![VariantDef {
            name: "V".to_string(),
            fields: vec![
                FieldDef { name: "ok".to_string(), ty: good.clone(), line: 0 },
                FieldDef { name: "bad".to_string(), ty: bad_eq, line: 0 },
            ],
            line: 0,
        }],
    });
    let good_only_id = world.add_enum(EnumDecl {
        id: 0,
        name: "GoodOnly".to_string(),
        type_params: vec![],
        variants: vec![VariantDef {
            name: "V".to_string(),
            fields: vec![FieldDef { name: "ok".to_string(), ty: good, line: 0 }],
            line: 0,
        }],
    });

    let mixed = Ty::Enum(mixed_id, "Mixed".to_string(), vec![]);
    let mixed_eq = Ty::Enum(mixed_eq_id, "MixedEq".to_string(), vec![]);
    let good_only = Ty::Enum(good_only_id, "GoodOnly".to_string(), vec![]);
    assert_eq!(concrete_satisfies(&mixed, Constraints::KEY, &world), Some(false));
    assert_eq!(concrete_satisfies(&mixed_eq, Constraints::EQ, &world), Some(false));
    assert_eq!(concrete_satisfies(&good_only, Constraints::KEY, &world), Some(true));
}

#[test]
fn concrete_satisfies_terminates_on_non_regular_recursive_generics() {
    let mut world = World::new();
    let grow_id = world.records.len() as u32;
    let param = world.alloc_type_param("T", Constraints::NONE);
    let param_ty = Ty::GenericParam {
        id: param.id,
        name: param.name.clone(),
        constraints: param.constraints,
    };
    world.add_record(RecordDecl {
        id: 0,
        name: "Grow".to_string(),
        type_params: vec![param.clone()],
        fields: vec![FieldDef {
            name: "next".to_string(),
            ty: Ty::Record(grow_id, "Grow".to_string(), vec![Ty::list(param_ty.clone())]),
            line: 0,
        }],
    });

    let bad_grow_id = world.records.len() as u32;
    let param2 = world.alloc_type_param("T", Constraints::NONE);
    let param2_ty = Ty::GenericParam {
        id: param2.id,
        name: param2.name.clone(),
        constraints: param2.constraints,
    };
    world.add_record(RecordDecl {
        id: 0,
        name: "BadGrow".to_string(),
        type_params: vec![param2],
        fields: vec![
            FieldDef {
                name: "next".to_string(),
                ty: Ty::Record(
                    bad_grow_id,
                    "BadGrow".to_string(),
                    vec![Ty::list(param2_ty.clone())],
                ),
                line: 0,
            },
            FieldDef { name: "value".to_string(), ty: param2_ty, line: 0 },
        ],
    });

    let grow_int = Ty::Record(grow_id, "Grow".to_string(), vec![Ty::Int]);
    assert_eq!(concrete_satisfies(&grow_int, Constraints::KEY, &world), Some(true));

    let bad_grow_fn = Ty::Record(bad_grow_id, "BadGrow".to_string(), vec![fn_ty()]);
    assert_eq!(concrete_satisfies(&bad_grow_fn, Constraints::KEY, &world), Some(false));

    // Open arguments summarize as unknown (None) and still collapse growth.
    let grow_var = Ty::Record(grow_id, "Grow".to_string(), vec![Ty::Var(0)]);
    assert_eq!(concrete_satisfies(&grow_var, Constraints::KEY, &world), Some(true));
    let bad_grow_var = Ty::Record(bad_grow_id, "BadGrow".to_string(), vec![Ty::Var(0)]);
    assert_eq!(concrete_satisfies(&bad_grow_var, Constraints::KEY, &world), None);
}

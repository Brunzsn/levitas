use crate::ty::{
    BuiltinKind, Constraints, FieldDef, FuncType, GenericFnInfo, HostKind, HostMethodArity,
    HostMethodDecl, HostTypeDecl, ModuleInterface, OverloadCandidate, OverloadFn, ParamSig,
    RecordDecl, SpecialFn, TypeExport, TypeParamDef, Ty, VariadicParam,
};
use crate::world::World;
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub modules: BTreeMap<String, ModuleInterface>,
    pub builtins: BTreeMap<String, Ty>,
}

impl Catalog {
    pub fn empty() -> Self {
        Catalog::default()
    }
}

fn tp(world: &mut World, name: &str, constraints: Constraints) -> (TypeParamDef, Ty) {
    let def = world.alloc_type_param(name, constraints);
    let ty = Ty::GenericParam {
        id: def.id,
        name: def.name.clone(),
        constraints: def.constraints,
    };
    (def, ty)
}

fn req(name: &str, ty: Ty) -> ParamSig {
    ParamSig { name: Some(name.to_string()), ty, optional: false }
}

fn opt(name: &str, ty: Ty) -> ParamSig {
    ParamSig { name: Some(name.to_string()), ty, optional: true }
}

fn anon(ty: Ty) -> ParamSig {
    ParamSig { name: None, ty, optional: false }
}

fn sig(name: &str, params: Vec<ParamSig>, ret: Ty) -> FuncType {
    FuncType {
        params,
        ret,
        is_async: false,
        variadic: None,
        allow_keywords: true,
        name: Some(name.to_string()),
    }
}

fn positional(mut sig: FuncType) -> FuncType {
    sig.allow_keywords = false;
    sig
}

fn candidate(type_params: Vec<TypeParamDef>, sig: FuncType) -> OverloadCandidate {
    OverloadCandidate { type_params, sig }
}

fn overload(world: &mut World, name: &str, special: Option<SpecialFn>, candidates: Vec<OverloadCandidate>) -> Ty {
    let id = world.alloc_fn_id();
    Ty::Overload(Rc::new(OverloadFn {
        id,
        name: name.to_string(),
        candidates,
        special,
    }))
}

fn generic_fn(
    world: &mut World,
    name: &str,
    type_params: Vec<TypeParamDef>,
    sig: FuncType,
    special: Option<SpecialFn>,
) -> Ty {
    let id = world.alloc_fn_id();
    Ty::GenericFn(Rc::new(GenericFnInfo {
        id,
        name: name.to_string(),
        type_params,
        sig,
        special,
    }))
}

fn prelude_ty(world: &World, name: &str, args: Vec<Ty>) -> Ty {
    match world.prelude_type(name).expect("prelude record exists") {
        TypeExport::Record(id, nm) => Ty::Record(id, nm, args),
        _ => unreachable!("prelude entries are records"),
    }
}

fn builtin_candidates(world: &mut World, kind: BuiltinKind) -> Vec<OverloadCandidate> {
    match kind {
        BuiltinKind::Print => vec![candidate(
            Vec::new(),
            positional(FuncType {
                params: Vec::new(),
                ret: Ty::None,
                is_async: false,
                variadic: Some(VariadicParam { name: None, ty: Ty::Any, min: 0 }),
                allow_keywords: false,
                name: Some("print".to_string()),
            }),
        )],
        BuiltinKind::Length => {
            let (tdef, t) = tp(world, "T", Constraints::NONE);
            let (kdef, k) = tp(world, "K", Constraints::KEY);
            let (vdef, v) = tp(world, "V", Constraints::NONE);
            vec![
                candidate(vec![], positional(sig("length", vec![anon(Ty::String)], Ty::Int))),
                candidate(vec![], positional(sig("length", vec![anon(Ty::Bytes)], Ty::Int))),
                candidate(vec![tdef], positional(sig("length", vec![anon(Ty::list(t))], Ty::Int))),
                candidate(vec![kdef, vdef], positional(sig("length", vec![anon(Ty::map(k, v))], Ty::Int))),
            ]
        }
        BuiltinKind::Type => {
            let (tdef, t) = tp(world, "T", Constraints::NONE);
            vec![candidate(vec![tdef], positional(sig("type", vec![anon(t)], Ty::String)))]
        }
        BuiltinKind::String => {
            let (tdef, t) = tp(world, "T", Constraints::NONE);
            vec![candidate(vec![tdef], positional(sig("string", vec![anon(t)], Ty::String)))]
        }
        BuiltinKind::Bytes => vec![
            candidate(vec![], positional(sig("bytes", vec![anon(Ty::String)], Ty::Bytes))),
            candidate(vec![], positional(sig("bytes", vec![anon(Ty::Bytes)], Ty::Bytes))),
            candidate(vec![], positional(sig("bytes", vec![anon(Ty::list(Ty::Int))], Ty::Bytes))),
        ],
        BuiltinKind::Integer => vec![
            candidate(vec![], positional(sig("integer", vec![anon(Ty::Int)], Ty::Int))),
            candidate(vec![], positional(sig("integer", vec![anon(Ty::Float)], Ty::Int))),
            candidate(vec![], positional(sig("integer", vec![anon(Ty::Bool)], Ty::Int))),
            candidate(vec![], positional(sig("integer", vec![anon(Ty::String)], Ty::Int))),
        ],
        BuiltinKind::Float => vec![
            candidate(vec![], positional(sig("float", vec![anon(Ty::Int)], Ty::Float))),
            candidate(vec![], positional(sig("float", vec![anon(Ty::Float)], Ty::Float))),
            candidate(vec![], positional(sig("float", vec![anon(Ty::Bool)], Ty::Float))),
            candidate(vec![], positional(sig("float", vec![anon(Ty::String)], Ty::Float))),
        ],
        BuiltinKind::Boolean => {
            let (tdef, t) = tp(world, "T", Constraints::NONE);
            vec![candidate(vec![tdef], positional(sig("boolean", vec![anon(t)], Ty::Bool)))]
        }
        BuiltinKind::Enumerate => {
            let (tdef, t) = tp(world, "T", Constraints::NONE);
            let (kdef, k) = tp(world, "K", Constraints::KEY);
            let (vdef, v) = tp(world, "V", Constraints::NONE);
            vec![
                candidate(
                    vec![tdef],
                    positional(sig(
                        "enumerate",
                        vec![anon(Ty::list(t.clone()))],
                        Ty::list(prelude_ty(world, "Pair", vec![Ty::Int, t])),
                    )),
                ),
                candidate(
                    vec![],
                    positional(sig(
                        "enumerate",
                        vec![anon(Ty::String)],
                        Ty::list(prelude_ty(world, "Pair", vec![Ty::Int, Ty::String])),
                    )),
                ),
                candidate(
                    vec![],
                    positional(sig(
                        "enumerate",
                        vec![anon(Ty::Bytes)],
                        Ty::list(prelude_ty(world, "Pair", vec![Ty::Int, Ty::Int])),
                    )),
                ),
                candidate(
                    vec![kdef, vdef],
                    positional(sig(
                        "enumerate",
                        vec![anon(Ty::map(k.clone(), v))],
                        Ty::list(prelude_ty(world, "Pair", vec![Ty::Int, k])),
                    )),
                ),
            ]
        }
        BuiltinKind::Range => vec![
            candidate(
                vec![],
                positional(sig("range", vec![anon(Ty::Int)], Ty::list(Ty::Int))),
            ),
            candidate(
                vec![],
                positional(sig("range", vec![anon(Ty::Int), anon(Ty::Int)], Ty::list(Ty::Int))),
            ),
            candidate(
                vec![],
                positional(sig(
                    "range",
                    vec![anon(Ty::Int), anon(Ty::Int), anon(Ty::Int)],
                    Ty::list(Ty::Int),
                )),
            ),
        ],
        BuiltinKind::Input => vec![candidate(
            vec![],
            positional(sig("input", vec![ParamSig { name: Some("prompt".into()), ty: Ty::String, optional: true }], Ty::String)),
        )],
        BuiltinKind::Args => vec![candidate(vec![], positional(sig("args", vec![], Ty::list(Ty::String))))],
        BuiltinKind::Now => vec![candidate(vec![], positional(sig("now", vec![], Ty::Float)))],
        BuiltinKind::Abs => vec![
            candidate(vec![], positional(sig("abs", vec![anon(Ty::Int)], Ty::Int))),
            candidate(vec![], positional(sig("abs", vec![anon(Ty::Float)], Ty::Float))),
        ],
        BuiltinKind::Min | BuiltinKind::Max => {
            let name = kind.name();
            let (tdef, t) = tp(world, "T", Constraints::ORD);
            let ft = FuncType {
                params: vec![anon(t.clone())],
                ret: t.clone(),
                is_async: false,
                variadic: Some(VariadicParam { name: None, ty: t, min: 0 }),
                allow_keywords: false,
                name: Some(name.to_string()),
            };
            vec![candidate(vec![tdef], positional(ft))]
        }
        BuiltinKind::Exit => vec![candidate(
            vec![],
            positional(sig("exit", vec![ParamSig { name: Some("code".into()), ty: Ty::Int, optional: true }], Ty::Never)),
        )],
    }
}

pub fn build_catalog(world: &mut World) -> Catalog {
    let mut catalog = Catalog::empty();

    for kind in [
        BuiltinKind::Print,
        BuiltinKind::Length,
        BuiltinKind::Type,
        BuiltinKind::String,
        BuiltinKind::Bytes,
        BuiltinKind::Integer,
        BuiltinKind::Float,
        BuiltinKind::Boolean,
        BuiltinKind::Enumerate,
        BuiltinKind::Range,
        BuiltinKind::Input,
        BuiltinKind::Args,
        BuiltinKind::Now,
        BuiltinKind::Abs,
        BuiltinKind::Min,
        BuiltinKind::Max,
        BuiltinKind::Exit,
    ] {
        let candidates = builtin_candidates(world, kind);
        let ty = overload(world, kind.name(), Some(SpecialFn::Builtin(kind)), candidates);
        catalog.builtins.insert(kind.name().to_string(), ty);
    }

    // std.cell
    {
        let (tdef, t) = tp(world, "T", Constraints::NONE);
        let cell_fn = generic_fn(
            world,
            "cell",
            vec![tdef],
            sig("cell", vec![req("initial", t.clone())], Ty::cell(t)),
            None,
        );
        catalog.modules.insert(
            "std.cell".to_string(),
            ModuleInterface {
                name: "std.cell".to_string(),
                exports: BTreeMap::from([("cell".to_string(), cell_fn)]),
                types: BTreeMap::new(),
                boundary_any: false,
            },
        );
    }

    // std.task
    {
        let (tdef, t) = tp(world, "T", Constraints::NONE);
        let spawn = generic_fn(
            world,
            "spawn",
            vec![tdef],
            sig("spawn", vec![req("task", Ty::task(t.clone()))], Ty::task(t)),
            None,
        );
        let scope = generic_fn(
            world,
            "scope",
            vec![],
            positional(sig("scope", vec![], Ty::task(Ty::Any))),
            Some(SpecialFn::TaskScope),
        );
        let shield = generic_fn(
            world,
            "shield",
            vec![],
            positional(sig("shield", vec![], Ty::task(Ty::Any))),
            Some(SpecialFn::TaskShield),
        );
        let (cdef, c) = tp(world, "T", Constraints::NONE);
        let cancel = generic_fn(
            world,
            "cancel",
            vec![cdef],
            sig("cancel", vec![req("task", Ty::task(c))], Ty::None),
            None,
        );
        let yield_now = crate::ty::Ty::function(sig("yield_now", vec![], Ty::task(Ty::None)));
        catalog.modules.insert(
            "std.task".to_string(),
            ModuleInterface {
                name: "std.task".to_string(),
                exports: BTreeMap::from([
                    ("spawn".to_string(), spawn),
                    ("scope".to_string(), scope),
                    ("shield".to_string(), shield),
                    ("cancel".to_string(), cancel),
                    ("yield_now".to_string(), yield_now),
                ]),
                types: BTreeMap::new(),
                boundary_any: false,
            },
        );
    }

    // std.channel
    {
        let (tdef, t) = tp(world, "T", Constraints::NONE);
        let channel = generic_fn(
            world,
            "channel",
            vec![tdef],
            sig("channel", vec![opt("capacity", Ty::Int)], Ty::channel(t)),
            None,
        );
        catalog.modules.insert(
            "std.channel".to_string(),
            ModuleInterface {
                name: "std.channel".to_string(),
                exports: BTreeMap::from([("channel".to_string(), channel)]),
                types: BTreeMap::new(),
                boundary_any: false,
            },
        );
    }

    // std.isolate
    {
        let spawn = generic_fn(
            world,
            "spawn",
            vec![],
            positional(sig("spawn", vec![], Ty::task(Ty::Any))),
            Some(SpecialFn::IsolateSpawn),
        );
        catalog.modules.insert(
            "std.isolate".to_string(),
            ModuleInterface {
                name: "std.isolate".to_string(),
                exports: BTreeMap::from([("spawn".to_string(), spawn)]),
                types: BTreeMap::new(),
                boundary_any: false,
            },
        );
    }

    // std.time
    {
        let unix = Ty::function(sig("unix", vec![], Ty::Float));
        let unix_ms = Ty::function(sig("unix_ms", vec![], Ty::Int));
        let sleep = overload(
            world,
            "sleep",
            None,
            vec![
                candidate(
                    vec![],
                    sig("sleep", vec![req("ms", Ty::Int)], Ty::task(Ty::None)),
                ),
                candidate(
                    vec![],
                    sig("sleep", vec![req("ms", Ty::Float)], Ty::task(Ty::None)),
                ),
            ],
        );
        catalog.modules.insert(
            "std.time".to_string(),
            ModuleInterface {
                name: "std.time".to_string(),
                exports: BTreeMap::from([
                    ("unix".to_string(), unix),
                    ("unix_ms".to_string(), unix_ms),
                    ("sleep".to_string(), sleep),
                ]),
                types: BTreeMap::new(),
                boundary_any: false,
            },
        );
    }

    // std.env
    {
        let get = overload(
            world,
            "get",
            None,
            vec![
                candidate(
                    vec![],
                    sig("get", vec![req("name", Ty::String)], Ty::optional(Ty::String)),
                ),
                candidate(
                    vec![],
                    sig(
                        "get",
                        vec![req("name", Ty::String), req("default", Ty::String)],
                        Ty::String,
                    ),
                ),
            ],
        );
        catalog.modules.insert(
            "std.env".to_string(),
            ModuleInterface {
                name: "std.env".to_string(),
                exports: BTreeMap::from([
                    ("get".to_string(), get),
                    (
                        "has".to_string(),
                        Ty::function(sig("has", vec![req("name", Ty::String)], Ty::Bool)),
                    ),
                    (
                        "set".to_string(),
                        Ty::function(sig(
                            "set",
                            vec![req("name", Ty::String), req("value", Ty::String)],
                            Ty::None,
                        )),
                    ),
                    (
                        "remove".to_string(),
                        Ty::function(sig("remove", vec![req("name", Ty::String)], Ty::Bool)),
                    ),
                    (
                        "vars".to_string(),
                        Ty::function(sig("vars", vec![], Ty::map(Ty::String, Ty::String))),
                    ),
                ]),
                types: BTreeMap::new(),
                boundary_any: false,
            },
        );
    }

    // std.math
    {
        let pair_int_int = prelude_ty(world, "Pair", vec![Ty::Int, Ty::Int]);
        let floor = overload(
            world,
            "floor",
            None,
            vec![
                candidate(vec![], sig("floor", vec![req("x", Ty::Int)], Ty::Int)),
                candidate(vec![], sig("floor", vec![req("x", Ty::Float)], Ty::Int)),
            ],
        );
        let ceil = overload(
            world,
            "ceil",
            None,
            vec![
                candidate(vec![], sig("ceil", vec![req("x", Ty::Int)], Ty::Int)),
                candidate(vec![], sig("ceil", vec![req("x", Ty::Float)], Ty::Int)),
            ],
        );
        let round = overload(
            world,
            "round",
            None,
            vec![
                candidate(vec![], sig("round", vec![req("x", Ty::Int)], Ty::Int)),
                candidate(vec![], sig("round", vec![req("x", Ty::Float)], Ty::Int)),
            ],
        );
        catalog.modules.insert(
            "std.math".to_string(),
            ModuleInterface {
                name: "std.math".to_string(),
                exports: BTreeMap::from([
                    ("pi".to_string(), Ty::Float),
                    ("e".to_string(), Ty::Float),
                    (
                        "idiv".to_string(),
                        Ty::function(sig(
                            "idiv",
                            vec![req("a", Ty::Int), req("b", Ty::Int)],
                            Ty::Int,
                        )),
                    ),
                    (
                        "divmod".to_string(),
                        Ty::function(sig(
                            "divmod",
                            vec![req("a", Ty::Int), req("b", Ty::Int)],
                            pair_int_int,
                        )),
                    ),
                    ("floor".to_string(), floor),
                    ("ceil".to_string(), ceil),
                    ("round".to_string(), round),
                ]),
                types: BTreeMap::new(),
                boundary_any: false,
            },
        );
    }

    // std.json
    {
        catalog.modules.insert(
            "std.json".to_string(),
            ModuleInterface {
                name: "std.json".to_string(),
                exports: BTreeMap::from([
                    (
                        "parse".to_string(),
                        Ty::function(sig("parse", vec![req("text", Ty::String)], Ty::Any)),
                    ),
                    (
                        "stringify".to_string(),
                        Ty::function(sig("stringify", vec![req("value", Ty::Any)], Ty::String)),
                    ),
                ]),
                types: BTreeMap::new(),
                boundary_any: false,
            },
        );
    }

    // std.fs
    {
        let mut exports: BTreeMap<String, Ty> = BTreeMap::new();
        let join_sig = FuncType {
            params: vec![anon(Ty::String)],
            ret: Ty::String,
            is_async: false,
            variadic: Some(VariadicParam { name: None, ty: Ty::String, min: 0 }),
            allow_keywords: false,
            name: Some("join".to_string()),
        };
        exports.insert("join".into(), Ty::function(join_sig));
        for name in ["basename", "dirname", "extension"] {
            exports.insert(
                name.into(),
                Ty::function(sig(name, vec![req("path", Ty::String)], Ty::String)),
            );
        }
        exports.insert(
            "read_text".into(),
            Ty::function(sig("read_text", vec![req("path", Ty::String)], Ty::String)),
        );
        exports.insert(
            "write_text".into(),
            Ty::function(sig(
                "write_text",
                vec![req("path", Ty::String), req("text", Ty::String)],
                Ty::None,
            )),
        );
        exports.insert(
            "append_text".into(),
            Ty::function(sig(
                "append_text",
                vec![req("path", Ty::String), req("text", Ty::String)],
                Ty::None,
            )),
        );
        exports.insert(
            "read_bytes".into(),
            Ty::function(sig("read_bytes", vec![req("path", Ty::String)], Ty::Bytes)),
        );
        exports.insert(
            "write_bytes".into(),
            Ty::function(sig(
                "write_bytes",
                vec![req("path", Ty::String), req("data", Ty::Bytes)],
                Ty::None,
            )),
        );
        exports.insert(
            "append_bytes".into(),
            Ty::function(sig(
                "append_bytes",
                vec![req("path", Ty::String), req("data", Ty::Bytes)],
                Ty::None,
            )),
        );
        exports.insert(
            "exists".into(),
            Ty::function(sig("exists", vec![req("path", Ty::String)], Ty::Bool)),
        );
        exports.insert(
            "remove".into(),
            Ty::function(sig("remove", vec![req("path", Ty::String)], Ty::None)),
        );
        exports.insert(
            "rename".into(),
            Ty::function(positional(sig(
                "rename",
                vec![anon(Ty::String), anon(Ty::String)],
                Ty::None,
            ))),
        );
        for name in ["list_dir", "read_dir"] {
            exports.insert(
                name.into(),
                Ty::function(sig(name, vec![req("path", Ty::String)], Ty::list(Ty::String))),
            );
        }
        for name in ["mkdir", "mkdir_all"] {
            exports.insert(
                name.into(),
                Ty::function(sig(name, vec![req("path", Ty::String)], Ty::None)),
            );
        }
        exports.insert("cwd".into(), Ty::function(sig("cwd", vec![], Ty::String)));
        let stderr_sig = FuncType {
            params: Vec::new(),
            ret: Ty::None,
            is_async: false,
            variadic: Some(VariadicParam { name: None, ty: Ty::Any, min: 0 }),
            allow_keywords: false,
            name: Some("stderr".to_string()),
        };
        exports.insert("stderr".into(), Ty::function(stderr_sig));
        exports.insert(
            "open".into(),
            Ty::function(sig(
                "open",
                vec![req("path", Ty::String), opt("mode", Ty::String)],
                Ty::Host(HostKind::File),
            )),
        );
        exports.insert(
            "lines".into(),
            Ty::function(sig(
                "lines",
                vec![req("path", Ty::String)],
                Ty::iterator(Ty::String),
            )),
        );
        exports.insert(
            "chunks".into(),
            Ty::function(sig(
                "chunks",
                vec![req("path", Ty::String), req("size", Ty::Int)],
                Ty::iterator(Ty::Bytes),
            )),
        );
        catalog.modules.insert(
            "std.fs".to_string(),
            ModuleInterface {
                name: "std.fs".to_string(),
                exports,
                types: BTreeMap::new(),
                boundary_any: false,
            },
        );
    }

    // std.process
    {
        let exit_code = FieldDef { name: "exit_code".into(), ty: Ty::optional(Ty::Int), line: 0 };
        let signal = FieldDef { name: "signal".into(), ty: Ty::optional(Ty::Int), line: 0 };
        let success = FieldDef { name: "success".into(), ty: Ty::Bool, line: 0 };
        let timed_out = FieldDef { name: "timed_out".into(), ty: Ty::Bool, line: 0 };
        let pr_id = world.add_record(RecordDecl {
            id: 0,
            name: "ProcessResult".into(),
            type_params: Vec::new(),
            fields: vec![
                exit_code.clone(),
                signal.clone(),
                success.clone(),
                timed_out.clone(),
                FieldDef { name: "stdout".into(), ty: Ty::Bytes, line: 0 },
                FieldDef { name: "stderr".into(), ty: Ty::Bytes, line: 0 },
            ],
        });
        let ps_id = world.add_record(RecordDecl {
            id: 0,
            name: "ProcessStatus".into(),
            type_params: Vec::new(),
            fields: vec![exit_code, signal, success, timed_out],
        });
        let pr_ty = Ty::Record(pr_id, "ProcessResult".into(), Vec::new());
        let ps_ty = Ty::Record(ps_id, "ProcessStatus".into(), Vec::new());
        let opts_ty = Ty::map(Ty::String, Ty::Any);
        let run_cands = vec![
            candidate(
                vec![],
                positional(sig("run", vec![anon(Ty::String)], pr_ty.clone())),
            ),
            candidate(
                vec![],
                positional(sig(
                    "run",
                    vec![anon(Ty::String), anon(Ty::list(Ty::String))],
                    pr_ty.clone(),
                )),
            ),
            candidate(
                vec![],
                positional(sig(
                    "run",
                    vec![anon(Ty::String), anon(opts_ty.clone())],
                    pr_ty.clone(),
                )),
            ),
            candidate(
                vec![],
                positional(sig(
                    "run",
                    vec![
                        anon(Ty::String),
                        anon(Ty::list(Ty::String)),
                        anon(opts_ty.clone()),
                    ],
                    pr_ty.clone(),
                )),
            ),
        ];
        let run = overload(world, "run", None, run_cands);
        let shell = overload(
            world,
            "shell",
            None,
            vec![candidate(
                vec![],
                sig(
                    "shell",
                    vec![req("command", Ty::String), opt("options", opts_ty.clone())],
                    pr_ty.clone(),
                ),
            )],
        );
        let spawn_cands = vec![
            candidate(
                vec![],
                positional(sig("spawn", vec![anon(Ty::String)], Ty::Host(HostKind::Process))),
            ),
            candidate(
                vec![],
                positional(sig(
                    "spawn",
                    vec![anon(Ty::String), anon(Ty::list(Ty::String))],
                    Ty::Host(HostKind::Process),
                )),
            ),
            candidate(
                vec![],
                positional(sig(
                    "spawn",
                    vec![anon(Ty::String), anon(opts_ty.clone())],
                    Ty::Host(HostKind::Process),
                )),
            ),
            candidate(
                vec![],
                positional(sig(
                    "spawn",
                    vec![
                        anon(Ty::String),
                        anon(Ty::list(Ty::String)),
                        anon(opts_ty),
                    ],
                    Ty::Host(HostKind::Process),
                )),
            ),
        ];
        let spawn = overload(world, "spawn", None, spawn_cands);
        let which = Ty::function(sig(
            "which",
            vec![req("program", Ty::String)],
            Ty::optional(Ty::String),
        ));
        let pid = Ty::function(sig("pid", vec![], Ty::Int));
        catalog.modules.insert(
            "std.process".to_string(),
            ModuleInterface {
                name: "std.process".to_string(),
                exports: BTreeMap::from([
                    ("run".to_string(), run),
                    ("shell".to_string(), shell),
                    ("spawn".to_string(), spawn),
                    ("which".to_string(), which),
                    ("pid".to_string(), pid),
                ]),
                types: BTreeMap::from([
                    ("ProcessResult".to_string(), TypeExport::Record(pr_id, "ProcessResult".into())),
                    ("ProcessStatus".to_string(), TypeExport::Record(ps_id, "ProcessStatus".into())),
                ]),
                boundary_any: false,
            },
        );
    }

    // bench.host (native host-interop benchmark module, typed signature)
    {
        let counter_module = "bench.host".to_string();
        let counter_ty = Ty::Host(HostKind::Plugin {
            module: counter_module.clone(),
            name: "counter".to_string(),
        });
        let host_method = |name: &str, params: Vec<ParamSig>, ret: Ty| HostMethodDecl {
            name: name.to_string(),
            arity: HostMethodArity::Exact(params.len()),
            is_async: false,
            sig: Some(FuncType {
                params,
                ret,
                is_async: false,
                variadic: None,
                allow_keywords: false,
                name: Some(name.to_string()),
            }),
        };
        world.register_host_type(HostTypeDecl {
            module: counter_module.clone(),
            name: "counter".to_string(),
            methods: vec![
                host_method("get", vec![], Ty::Int),
                host_method("add", vec![req("delta", Ty::Int)], Ty::Int),
                host_method("inc", vec![], Ty::Int),
            ],
            properties: vec!["value".to_string()],
            property_types: BTreeMap::from([("value".to_string(), Ty::Int)]),
            is_iterator: false,
        });
        let apply_callback = FuncType {
            params: vec![ParamSig {
                name: Some("x".to_string()),
                ty: Ty::Int,
                optional: false,
            }],
            ret: Ty::Int,
            is_async: false,
            variadic: None,
            allow_keywords: true,
            name: None,
        };
        catalog.modules.insert(
            "bench.host".to_string(),
            ModuleInterface {
                name: "bench.host".to_string(),
                exports: BTreeMap::from([
                    (
                        "add".to_string(),
                        Ty::function(sig(
                            "add",
                            vec![req("a", Ty::Int), req("b", Ty::Int)],
                            Ty::Int,
                        )),
                    ),
                    (
                        "apply".to_string(),
                        Ty::function(sig(
                            "apply",
                            vec![
                                req("f", Ty::function(apply_callback)),
                                req("x", Ty::Int),
                            ],
                            Ty::Int,
                        )),
                    ),
                    (
                        "fail".to_string(),
                        Ty::function(sig("fail", vec![], Ty::None)),
                    ),
                    (
                        "counter".to_string(),
                        Ty::function(sig(
                            "counter",
                            vec![req("initial", Ty::Int)],
                            counter_ty,
                        )),
                    ),
                    (
                        "seq".to_string(),
                        Ty::function(sig(
                            "seq",
                            vec![req("n", Ty::Int)],
                            Ty::iterator(Ty::Int),
                        )),
                    ),
                ]),
                types: BTreeMap::from([(
                    "counter".to_string(),
                    TypeExport::Host {
                        module: counter_module,
                        name: "counter".to_string(),
                    },
                )]),
                boundary_any: false,
            },
        );
    }

    catalog
}

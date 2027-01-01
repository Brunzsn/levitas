use crate::catalog::{build_catalog, Catalog};
use crate::ty::{
    Constraints, EnumDecl, FieldDef, HostTypeDecl, ModuleInterface, RecordDecl, TypeExport,
    TypeParamDef, Ty, VariantDef,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

thread_local! {
    /// Seeded prelude + builtin catalog template. Building the full builtin
    /// signature catalog allocates a large generic/overload table on every
    /// check; cloning this compact template (with the catalog shared by Rc)
    /// gives each check its own nominal/module allocation space cheaply.
    static WORLD_TEMPLATE: RefCell<Option<World>> = const { RefCell::new(None) };
}

/// Shared type registry for one compile-gate run: nominal records/enums,
/// module namespace interfaces, generic-parameter allocation, and the native
/// signature catalog.
#[derive(Debug, Clone)]
pub struct World {
    pub records: Vec<RecordDecl>,
    pub enums: Vec<EnumDecl>,
    pub prelude: HashMap<String, TypeExport>,
    pub module_interfaces: HashMap<u32, ModuleInterface>,
    pub host_types: HashMap<String, HostTypeDecl>,
    pub next_param_id: u32,
    pub next_fn_id: u32,
    pub next_module_id: u32,
    pub catalog: Rc<Catalog>,
}

impl World {
    pub fn new() -> Self {
        WORLD_TEMPLATE.with(|template| {
            let mut slot = template.borrow_mut();
            if let Some(world) = slot.as_ref() {
                return world.clone();
            }
            let mut world = World::empty();
            world.init_prelude();
            let catalog = build_catalog(&mut world);
            world.catalog = Rc::new(catalog);
            *slot = Some(world.clone());
            world
        })
    }

    fn empty() -> Self {
        World {
            records: Vec::new(),
            enums: Vec::new(),
            prelude: HashMap::new(),
            module_interfaces: HashMap::new(),
            host_types: HashMap::new(),
            next_param_id: 0,
            next_fn_id: 0,
            next_module_id: 0,
            catalog: Rc::new(Catalog::empty()),
        }
    }

    fn init_prelude(&mut self) {
        // Pair<A, B> { first: A, second: B }
        let a = self.alloc_type_param("A", Constraints::NONE);
        let a_ty = Ty::GenericParam {
            id: a.id,
            name: a.name.clone(),
            constraints: a.constraints,
        };
        let b = self.alloc_type_param("B", Constraints::NONE);
        let b_ty = Ty::GenericParam {
            id: b.id,
            name: b.name.clone(),
            constraints: b.constraints,
        };
        let pair_id = self.add_record(RecordDecl {
            id: 0,
            name: "Pair".to_string(),
            type_params: vec![a, b],
            fields: vec![
                FieldDef { name: "first".to_string(), ty: a_ty, line: 0 },
                FieldDef { name: "second".to_string(), ty: b_ty, line: 0 },
            ],
        });
        self.prelude
            .insert("Pair".to_string(), TypeExport::Record(pair_id, "Pair".to_string()));

        let t = self.alloc_type_param("T", Constraints::NONE);
        let t_ty = Ty::GenericParam {
            id: t.id,
            name: t.name.clone(),
            constraints: t.constraints,
        };
        let step_id = self.add_record(RecordDecl {
            id: 0,
            name: "IteratorStep".to_string(),
            type_params: vec![t.clone()],
            fields: vec![
                FieldDef { name: "done".to_string(), ty: Ty::Bool, line: 0 },
                FieldDef { name: "value".to_string(), ty: Ty::optional(t_ty.clone()), line: 0 },
            ],
        });
        self.prelude.insert(
            "IteratorStep".to_string(),
            TypeExport::Record(step_id, "IteratorStep".to_string()),
        );
        let recv_id = self.add_record(RecordDecl {
            id: 0,
            name: "RecvResult".to_string(),
            type_params: vec![t],
            fields: vec![
                FieldDef { name: "done".to_string(), ty: Ty::Bool, line: 0 },
                FieldDef { name: "value".to_string(), ty: Ty::optional(t_ty), line: 0 },
            ],
        });
        self.prelude.insert(
            "RecvResult".to_string(),
            TypeExport::Record(recv_id, "RecvResult".to_string()),
        );
    }

    pub fn alloc_type_param(&mut self, name: &str, constraints: Constraints) -> TypeParamDef {
        let id = self.next_param_id;
        self.next_param_id += 1;
        TypeParamDef { id, name: name.to_string(), constraints }
    }

    pub fn alloc_fn_id(&mut self) -> u32 {
        let id = self.next_fn_id;
        self.next_fn_id += 1;
        id
    }

    pub fn alloc_module_id(&mut self) -> u32 {
        let id = self.next_module_id;
        self.next_module_id += 1;
        id
    }

    pub fn add_record(&mut self, mut decl: RecordDecl) -> u32 {
        let id = self.records.len() as u32;
        decl.id = id;
        self.records.push(decl);
        id
    }

    pub fn add_enum(&mut self, mut decl: EnumDecl) -> u32 {
        let id = self.enums.len() as u32;
        decl.id = id;
        self.enums.push(decl);
        id
    }

    pub fn record(&self, id: u32) -> Option<&RecordDecl> {
        self.records.get(id as usize)
    }

    pub fn enum_decl(&self, id: u32) -> Option<&EnumDecl> {
        self.enums.get(id as usize)
    }

    pub fn register_interface(&mut self, id: u32, interface: ModuleInterface) {
        self.module_interfaces.insert(id, interface);
    }

    pub fn interface(&self, id: u32) -> Option<&ModuleInterface> {
        self.module_interfaces.get(&id)
    }

    pub fn register_host_type(&mut self, decl: HostTypeDecl) {
        let key = format!("{}.{}", decl.module, decl.name);
        self.host_types.insert(key, decl);
    }

    pub fn host_type(&self, module: &str, name: &str) -> Option<&HostTypeDecl> {
        self.host_types.get(&format!("{}.{}", module, name))
    }

    pub fn prelude_type(&self, name: &str) -> Option<TypeExport> {
        self.prelude.get(name).cloned()
    }

    pub fn record_field_types(&self, id: u32, args: &[Ty]) -> Option<Vec<FieldDef>> {
        let decl = self.record(id)?;
        Some(substitute_fields(decl.type_params.as_slice(), &decl.fields, args))
    }

    pub fn enum_variant_fields(&self, id: u32, variant: &str, args: &[Ty]) -> Option<Vec<FieldDef>> {
        let decl = self.enum_decl(id)?;
        let variant: &VariantDef = decl.variants.iter().find(|v| v.name == variant)?;
        Some(substitute_fields(decl.type_params.as_slice(), &variant.fields, args))
    }

    pub fn enum_variant_index(&self, id: u32, variant: &str) -> Option<usize> {
        self.enum_decl(id)?.variants.iter().position(|v| v.name == variant)
    }
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

pub fn subst(ty: &Ty, map: &HashMap<u32, Ty>) -> Ty {
    match ty {
        Ty::GenericParam { id, .. } => map.get(id).cloned().unwrap_or_else(|| ty.clone()),
        Ty::List(t) => Ty::list(subst(t, map)),
        Ty::Map(k, v) => Ty::map(subst(k, map), subst(v, map)),
        Ty::Task(t) => Ty::task(subst(t, map)),
        Ty::Channel(t) => Ty::channel(subst(t, map)),
        Ty::Cell(t) => Ty::cell(subst(t, map)),
        Ty::Iterator(t) => Ty::iterator(subst(t, map)),
        Ty::Optional(t) => Ty::optional(subst(t, map)),
        Ty::Record(id, name, args) => {
            Ty::Record(*id, name.clone(), args.iter().map(|a| subst(a, map)).collect())
        }
        Ty::Enum(id, name, args) => {
            Ty::Enum(*id, name.clone(), args.iter().map(|a| subst(a, map)).collect())
        }
        Ty::Function(sig) => {
            let mut next = (**sig).clone();
            for p in &mut next.params {
                p.ty = subst(&p.ty, map);
            }
            if let Some(rest) = &mut next.variadic {
                rest.ty = subst(&rest.ty, map);
            }
            next.ret = subst(&next.ret, map);
            Ty::Function(std::rc::Rc::new(next))
        }
        other => other.clone(),
    }
}

pub fn subst_ty(ty: &Ty, type_params: &[TypeParamDef], args: &[Ty]) -> Ty {
    let mut map = HashMap::new();
    for (p, a) in type_params.iter().zip(args.iter()) {
        map.insert(p.id, a.clone());
    }
    subst(ty, &map)
}

pub fn substitute_fields(type_params: &[TypeParamDef], fields: &[FieldDef], args: &[Ty]) -> Vec<FieldDef> {
    let mut map = HashMap::new();
    for (p, a) in type_params.iter().zip(args.iter()) {
        map.insert(p.id, a.clone());
    }
    fields
        .iter()
        .map(|f| FieldDef { name: f.name.clone(), ty: subst(&f.ty, &map), line: f.line })
        .collect()
}

/// Pure structural check for a concrete type against one compiler-known
/// constraint. Returns `None` when a type variable/unknown makes the answer
/// depend on later inference. Constraint propagation for container variables
/// lives in the solver; this helper handles fully concrete shapes and
/// generic parameters.
pub fn concrete_satisfies(ty: &Ty, constraint: Constraints, world: &World) -> Option<bool> {
    let mut active = HashSet::new();
    let mut proven = HashSet::new();
    concrete_satisfies_inner(ty, constraint, world, &mut active, &mut proven)
}

/// Cycle key for a nominal instantiation. The constraint outcome of a type
/// expression depends only on the constraint outcomes of its nominal type
/// arguments, so summarizing each argument to its (optional) outcome both
/// distinguishes genuinely different instantiations and collapses recursive
/// instantiation growth to a finite set of states.
type ConcreteVisitKey = (u8, u32, Constraints, Vec<Option<bool>>);

fn concrete_satisfies_inner(
    ty: &Ty,
    constraint: Constraints,
    world: &World,
    active: &mut HashSet<ConcreteVisitKey>,
    proven: &mut HashSet<ConcreteVisitKey>,
) -> Option<bool> {
    let is_eq = constraint == Constraints::EQ;
    let is_ord = constraint == Constraints::ORD;
    let is_key = constraint == Constraints::KEY;
    match ty {
        Ty::Var(_) => None,
        Ty::Any => Some(false),
        Ty::Never => Some(true),
        Ty::None | Ty::Bool | Ty::Int | Ty::Float | Ty::String | Ty::Bytes | Ty::Error => {
            if is_ord {
                Some(matches!(ty, Ty::Int | Ty::Float | Ty::String | Ty::Bytes))
            } else if is_eq || is_key {
                Some(true)
            } else {
                Some(true)
            }
        }
        Ty::Optional(inner) | Ty::List(inner) => {
            if is_ord {
                Some(false)
            } else {
                concrete_satisfies_inner(inner, constraint, world, active, proven)
            }
        }
        Ty::Map(k, v) => {
            if is_ord {
                Some(false)
            } else {
                let ka = concrete_satisfies_inner(k, constraint, world, active, proven)?;
                let va = concrete_satisfies_inner(v, constraint, world, active, proven)?;
                Some(ka && va)
            }
        }
        Ty::Task(_) | Ty::Channel(_) | Ty::Cell(_) | Ty::Host(_) | Ty::Module { .. } => {
            if is_ord {
                Some(false)
            } else {
                Some(true)
            }
        }
        Ty::Iterator(inner) => {
            if is_ord {
                Some(false)
            } else {
                concrete_satisfies_inner(inner, constraint, world, active, proven)
            }
        }
        Ty::Function(_) | Ty::GenericFn(_) | Ty::Overload(_) => {
            if is_ord {
                Some(false)
            } else if is_key {
                Some(false)
            } else {
                Some(true)
            }
        }
        Ty::GenericParam { constraints, .. } => Some(constraints.contains(constraint)),
        Ty::Record(id, _, args) => {
            if is_ord {
                Some(false)
            } else {
                let Some(fields) = world.record_field_types(*id, args) else {
                    return None;
                };
                let mut arg_outcomes = Vec::with_capacity(args.len());
                for arg in args {
                    arg_outcomes.push(concrete_satisfies_inner(
                        arg, constraint, world, active, proven,
                    ));
                }
                let key = (0, *id, constraint, arg_outcomes);
                if proven.contains(&key) || active.contains(&key) {
                    return Some(true);
                }
                active.insert(key.clone());
                let mut result = Some(true);
                for f in &fields {
                    match concrete_satisfies_inner(&f.ty, constraint, world, active, proven) {
                        Some(true) => {}
                        Some(false) => {
                            result = Some(false);
                            break;
                        }
                        None => {
                            result = None;
                            break;
                        }
                    }
                }
                active.remove(&key);
                if result == Some(true) {
                    proven.insert(key);
                }
                result
            }
        }
        Ty::Enum(id, _, args) => {
            if is_ord {
                Some(false)
            } else {
                let Some(decl) = world.enum_decl(*id) else {
                    return Some(false);
                };
                let mut arg_outcomes = Vec::with_capacity(args.len());
                for arg in args {
                    arg_outcomes.push(concrete_satisfies_inner(
                        arg, constraint, world, active, proven,
                    ));
                }
                let key = (1, *id, constraint, arg_outcomes);
                if proven.contains(&key) || active.contains(&key) {
                    return Some(true);
                }
                active.insert(key.clone());
                let mut result = Some(true);
                for v in &decl.variants {
                    let fields = substitute_fields(&decl.type_params, &v.fields, args);
                    for f in &fields {
                        match concrete_satisfies_inner(&f.ty, constraint, world, active, proven) {
                            Some(true) => {}
                            Some(false) => {
                                result = Some(false);
                                break;
                            }
                            None => {
                                result = None;
                                break;
                            }
                        }
                    }
                    if result != Some(true) {
                        break;
                    }
                }
                active.remove(&key);
                if result == Some(true) {
                    proven.insert(key);
                }
                result
            }
        }
    }
}

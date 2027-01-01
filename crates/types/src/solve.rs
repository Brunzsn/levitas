use crate::ty::{Constraints, FuncType, Ty};
use crate::world::World;
use levitas_diagnostics::Span;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnifyError {
    Mismatch(Ty, Ty),
    Constraint(Ty, Constraints),
    AnyUse(Ty, Ty),
    Occurs,
}

#[derive(Debug, Clone)]
pub struct VarOrigin {
    pub module_id: usize,
    pub path: Option<String>,
    pub line: usize,
    pub col: usize,
    pub span: Option<Span>,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct VarInfo {
    pub binding: Option<Ty>,
    pub constraints: Constraints,
    pub origin: VarOrigin,
    pub reported: bool,
    /// True when this variable has been constrained only by assigning the
    /// bottom type never; it stays unbound so other branches/uses determine
    /// a concrete type, and unresolved-var reporting skips it.
    pub bottom_only: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct SolverCheckpoint {
    vars_len: usize,
    undo_len: usize,
}

#[derive(Debug, Clone)]
struct UndoVar {
    index: usize,
    binding: Option<Ty>,
    constraints: Constraints,
    bottom_only: bool,
    reported: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Solver {
    pub vars: Vec<VarInfo>,
    undo: Vec<UndoVar>,
    active_checkpoints: usize,
}

impl Solver {
    pub fn fresh_var(&mut self, constraints: Constraints, origin: VarOrigin) -> Ty {
        let id = self.vars.len() as u32;
        self.vars.push(VarInfo {
            binding: None,
            constraints,
            origin,
            reported: false,
            bottom_only: false,
        });
        Ty::Var(id)
    }

    /// Begin a speculative transaction. Mutations to existing variables are
    /// logged until the outermost transaction is committed or rolled back;
    /// newly allocated variables are reclaimed by rollback via truncation.
    pub fn checkpoint(&mut self) -> SolverCheckpoint {
        self.active_checkpoints += 1;
        SolverCheckpoint {
            vars_len: self.vars.len(),
            undo_len: self.undo.len(),
        }
    }

    /// Keep the mutations made since `checkpoint`.
    pub fn commit(&mut self, _checkpoint: SolverCheckpoint) {
        debug_assert!(self.active_checkpoints > 0);
        self.active_checkpoints = self.active_checkpoints.saturating_sub(1);
        if self.active_checkpoints == 0 {
            self.undo.clear();
        }
    }

    /// Undo the mutations made since `checkpoint` and reclaim variables
    /// allocated after it.
    pub fn rollback(&mut self, checkpoint: SolverCheckpoint) {
        debug_assert!(self.active_checkpoints > 0);
        while self.undo.len() > checkpoint.undo_len {
            let entry = self.undo.pop().expect("undo entry");
            if entry.index < checkpoint.vars_len {
                if let Some(var) = self.vars.get_mut(entry.index) {
                    var.binding = entry.binding;
                    var.constraints = entry.constraints;
                    var.bottom_only = entry.bottom_only;
                    var.reported = entry.reported;
                }
            }
        }
        self.vars.truncate(checkpoint.vars_len);
        self.active_checkpoints = self.active_checkpoints.saturating_sub(1);
        if self.active_checkpoints == 0 {
            self.undo.clear();
        }
    }

    fn log_var(&mut self, index: usize) {
        if self.active_checkpoints == 0 {
            return;
        }
        let Some(var) = self.vars.get(index) else {
            return;
        };
        let entry = UndoVar {
            index,
            binding: var.binding.clone(),
            constraints: var.constraints,
            bottom_only: var.bottom_only,
            reported: var.reported,
        };
        self.undo.push(entry);
    }

    /// Mutable access to an existing variable that participates in the
    /// active transaction undo log (when one is open).
    pub(crate) fn var_mut(&mut self, index: usize) -> Option<&mut VarInfo> {
        self.log_var(index);
        self.vars.get_mut(index)
    }
}

pub fn deref(solver: &Solver, ty: &Ty) -> Ty {
    let mut cur = ty.clone();
    let mut guard = 0;
    while let Ty::Var(id) = cur {
        guard += 1;
        if guard > 10_000 {
            return Ty::Var(id);
        }
        match solver.vars.get(id as usize).and_then(|v| v.binding.clone()) {
            Some(next) => cur = next,
            None => return Ty::Var(id),
        }
    }
    cur
}

fn deref_func_type(sig: &FuncType, solver: &Solver) -> FuncType {
    let mut next = sig.clone();
    for p in &mut next.params {
        p.ty = deref_deep(solver, &p.ty);
    }
    if let Some(rest) = &mut next.variadic {
        rest.ty = deref_deep(solver, &rest.ty);
    }
    next.ret = deref_deep(solver, &next.ret);
    next
}

pub fn deref_deep(solver: &Solver, ty: &Ty) -> Ty {
    let ty = deref(solver, ty);
    match ty {
        Ty::List(t) => Ty::list(deref_deep(solver, &t)),
        Ty::Map(k, v) => Ty::map(deref_deep(solver, &k), deref_deep(solver, &v)),
        Ty::Task(t) => Ty::task(deref_deep(solver, &t)),
        Ty::Channel(t) => Ty::channel(deref_deep(solver, &t)),
        Ty::Cell(t) => Ty::cell(deref_deep(solver, &t)),
        Ty::Iterator(t) => Ty::iterator(deref_deep(solver, &t)),
        Ty::Optional(t) => Ty::optional(deref_deep(solver, &t)),
        Ty::Record(id, name, args) => {
            Ty::Record(id, name, args.iter().map(|a| deref_deep(solver, a)).collect())
        }
        Ty::Enum(id, name, args) => {
            Ty::Enum(id, name, args.iter().map(|a| deref_deep(solver, a)).collect())
        }
        Ty::Function(sig) => Ty::Function(std::rc::Rc::new(deref_func_type(&sig, solver))),
        Ty::GenericFn(info) => {
            let mut next = (*info).clone();
            next.sig = deref_func_type(&next.sig, solver);
            Ty::GenericFn(std::rc::Rc::new(next))
        }
        Ty::Overload(info) => {
            let mut next = (*info).clone();
            for cand in &mut next.candidates {
                cand.sig = deref_func_type(&cand.sig, solver);
            }
            Ty::Overload(std::rc::Rc::new(next))
        }
        other => other,
    }
}

fn occurs(var: u32, ty: &Ty, solver: &Solver) -> bool {
    let ty = deref(solver, ty);
    match ty {
        Ty::Var(id) => id == var,
        Ty::List(t)
        | Ty::Task(t)
        | Ty::Channel(t)
        | Ty::Cell(t)
        | Ty::Iterator(t)
        | Ty::Optional(t) => occurs(var, &t, solver),
        Ty::Map(k, v) => occurs(var, &k, solver) || occurs(var, &v, solver),
        Ty::Record(_, _, args) | Ty::Enum(_, _, args) => {
            args.iter().any(|a| occurs(var, a, solver))
        }
        Ty::Function(sig) => {
            sig.params.iter().any(|p| occurs(var, &p.ty, solver))
                || sig.variadic.as_ref().is_some_and(|r| occurs(var, &r.ty, solver))
                || occurs(var, &sig.ret, solver)
        }
        _ => false,
    }
}

/// Constraint-relevant outcome of checking a type: either the check fails, or
/// it succeeds and constrains exactly the listed solver variables. This is a
/// finite key even when recursive generic instantiation grows the syntactic
/// argument type (for example `D<T>` containing `D<list<T>>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ConstraintArgKey {
    Failed,
    Vars(Vec<u32>),
}

type ConstraintVisitKey = (u8, u32, Constraints, Vec<ConstraintArgKey>);

fn combine_constraint_keys(a: ConstraintArgKey, b: ConstraintArgKey) -> ConstraintArgKey {
    match (a, b) {
        (ConstraintArgKey::Failed, _) | (_, ConstraintArgKey::Failed) => ConstraintArgKey::Failed,
        (ConstraintArgKey::Vars(mut a), ConstraintArgKey::Vars(b)) => {
            a.extend(b);
            a.sort_unstable();
            a.dedup();
            ConstraintArgKey::Vars(a)
        }
    }
}

fn empty_vars() -> ConstraintArgKey {
    ConstraintArgKey::Vars(Vec::new())
}

struct ConstraintKeyEvaluator<'a> {
    solver: &'a Solver,
    world: &'a World,
    active: HashSet<ConstraintVisitKey>,
}

impl<'a> ConstraintKeyEvaluator<'a> {
    fn evaluate(&mut self, ty: &Ty, constraint: Constraints) -> ConstraintArgKey {
        let ty = deref(self.solver, ty);
        match &ty {
            Ty::Var(id) => {
                if (*id as usize) < self.solver.vars.len() {
                    ConstraintArgKey::Vars(vec![*id])
                } else {
                    ConstraintArgKey::Failed
                }
            }
            Ty::Never
            | Ty::String
            | Ty::Bytes
            | Ty::Int
            | Ty::Float => empty_vars(),
            Ty::Any => ConstraintArgKey::Failed,
            Ty::None | Ty::Bool | Ty::Error => {
                if constraint == Constraints::ORD {
                    ConstraintArgKey::Failed
                } else {
                    empty_vars()
                }
            }
            Ty::List(inner) | Ty::Optional(inner) => {
                if constraint == Constraints::ORD {
                    ConstraintArgKey::Failed
                } else {
                    self.evaluate(inner, constraint)
                }
            }
            Ty::Map(k, v) => {
                if constraint == Constraints::ORD {
                    ConstraintArgKey::Failed
                } else {
                    let key = self.evaluate(k, constraint);
                    if key == ConstraintArgKey::Failed {
                        return ConstraintArgKey::Failed;
                    }
                    let value = self.evaluate(v, constraint);
                    combine_constraint_keys(key, value)
                }
            }
            Ty::Task(_) | Ty::Channel(_) | Ty::Cell(_) | Ty::Host(_) | Ty::Module { .. } => {
                if constraint == Constraints::ORD {
                    ConstraintArgKey::Failed
                } else {
                    empty_vars()
                }
            }
            Ty::Iterator(inner) => {
                if constraint == Constraints::ORD {
                    ConstraintArgKey::Failed
                } else {
                    self.evaluate(inner, constraint)
                }
            }
            Ty::Function(_) | Ty::GenericFn(_) | Ty::Overload(_) => {
                if constraint == Constraints::ORD || constraint == Constraints::KEY {
                    ConstraintArgKey::Failed
                } else {
                    empty_vars()
                }
            }
            Ty::GenericParam { constraints, .. } => {
                if constraints.contains(constraint) {
                    empty_vars()
                } else {
                    ConstraintArgKey::Failed
                }
            }
            Ty::Record(id, _, args) => {
                if constraint == Constraints::ORD || self.world.record(*id).is_none() {
                    return ConstraintArgKey::Failed;
                }
                let canonical_args: Vec<Ty> =
                    args.iter().map(|a| deref_deep(self.solver, a)).collect();
                let arg_keys: Vec<ConstraintArgKey> = canonical_args
                    .iter()
                    .map(|a| self.evaluate(a, constraint))
                    .collect();
                let key = (0, *id, constraint, arg_keys);
                if self.active.contains(&key) {
                    return empty_vars();
                }
                self.active.insert(key.clone());
                let fields = self
                    .world
                    .record_field_types(*id, &canonical_args)
                    .unwrap_or_default();
                let mut result = empty_vars();
                for f in &fields {
                    let field = self.evaluate(&f.ty, constraint);
                    result = combine_constraint_keys(result, field);
                    if result == ConstraintArgKey::Failed {
                        break;
                    }
                }
                self.active.remove(&key);
                result
            }
            Ty::Enum(id, _, args) => {
                if constraint == Constraints::ORD {
                    return ConstraintArgKey::Failed;
                }
                let Some(decl) = self.world.enum_decl(*id) else {
                    return ConstraintArgKey::Failed;
                };
                let canonical_args: Vec<Ty> =
                    args.iter().map(|a| deref_deep(self.solver, a)).collect();
                let arg_keys: Vec<ConstraintArgKey> = canonical_args
                    .iter()
                    .map(|a| self.evaluate(a, constraint))
                    .collect();
                let key = (1, *id, constraint, arg_keys);
                if self.active.contains(&key) {
                    return empty_vars();
                }
                self.active.insert(key.clone());
                let mut result = empty_vars();
                'variants: for v in &decl.variants {
                    let fields = crate::world::substitute_fields(
                        &decl.type_params,
                        &v.fields,
                        &canonical_args,
                    );
                    for f in &fields {
                        let field = self.evaluate(&f.ty, constraint);
                        result = combine_constraint_keys(result, field);
                        if result == ConstraintArgKey::Failed {
                            break 'variants;
                        }
                    }
                }
                self.active.remove(&key);
                result
            }
        }
    }
}

fn constraint_arg_key(
    arg: &Ty,
    constraint: Constraints,
    solver: &Solver,
    world: &World,
) -> ConstraintArgKey {
    let mut evaluator = ConstraintKeyEvaluator {
        solver,
        world,
        active: HashSet::new(),
    };
    evaluator.evaluate(arg, constraint)
}

fn check_one_constraint(
    ty: &Ty,
    constraint: Constraints,
    solver: &mut Solver,
    world: &World,
    visited: &mut HashSet<ConstraintVisitKey>,
) -> Result<(), (Ty, Constraints)> {
    let ty = deref(solver, ty);
    match &ty {
        Ty::Var(id) => {
            let Some(info) = solver.var_mut(*id as usize) else {
                return Err((ty.clone(), constraint));
            };
            info.constraints = info.constraints.union(constraint);
            Ok(())
        }
        Ty::Never => Ok(()),
        Ty::Any => Err((Ty::Any, constraint)),
        Ty::String | Ty::Bytes | Ty::Int | Ty::Float => Ok(()),
        Ty::None | Ty::Bool | Ty::Error => {
            if constraint == Constraints::ORD {
                Err((ty.clone(), constraint))
            } else {
                Ok(())
            }
        }
        Ty::List(inner) | Ty::Optional(inner) => {
            if constraint == Constraints::ORD {
                Err((ty.clone(), constraint))
            } else {
                check_one_constraint(inner, constraint, solver, world, visited)
            }
        }
        Ty::Map(k, v) => {
            if constraint == Constraints::ORD {
                Err((ty.clone(), constraint))
            } else {
                check_one_constraint(k, constraint, solver, world, visited)?;
                check_one_constraint(v, constraint, solver, world, visited)
            }
        }
        Ty::Task(_) | Ty::Channel(_) | Ty::Cell(_) | Ty::Host(_) | Ty::Module { .. } => {
            if constraint == Constraints::ORD {
                Err((ty.clone(), constraint))
            } else {
                Ok(())
            }
        }
        Ty::Iterator(inner) => {
            if constraint == Constraints::ORD {
                Err((ty.clone(), constraint))
            } else {
                check_one_constraint(inner, constraint, solver, world, visited)
            }
        }
        Ty::Function(_) | Ty::GenericFn(_) | Ty::Overload(_) => {
            if constraint == Constraints::ORD || constraint == Constraints::KEY {
                Err((ty.clone(), constraint))
            } else {
                Ok(())
            }
        }
        Ty::GenericParam { constraints, .. } => {
            if constraints.contains(constraint) {
                Ok(())
            } else {
                Err((ty.clone(), constraint))
            }
        }
        Ty::Record(id, _, args) => {
            if constraint == Constraints::ORD {
                return Err((ty.clone(), constraint));
            }
            if world.record(*id).is_none() {
                return Err((ty.clone(), constraint));
            }
            let canonical_args: Vec<Ty> = args.iter().map(|a| deref_deep(solver, a)).collect();
            let arg_keys = canonical_args
                .iter()
                .map(|a| constraint_arg_key(a, constraint, solver, world))
                .collect();
            let key = (0, *id, constraint, arg_keys);
            if !visited.insert(key) {
                return Ok(());
            }
            let fields = world
                .record_field_types(*id, &canonical_args)
                .unwrap_or_default();
            for f in &fields {
                check_one_constraint(&f.ty, constraint, solver, world, visited)?;
            }
            Ok(())
        }
        Ty::Enum(id, _, args) => {
            if constraint == Constraints::ORD {
                return Err((ty.clone(), constraint));
            }
            let Some(decl) = world.enum_decl(*id) else {
                return Err((ty.clone(), constraint));
            };
            let canonical_args: Vec<Ty> = args.iter().map(|a| deref_deep(solver, a)).collect();
            let arg_keys = canonical_args
                .iter()
                .map(|a| constraint_arg_key(a, constraint, solver, world))
                .collect();
            let key = (1, *id, constraint, arg_keys);
            if !visited.insert(key) {
                return Ok(());
            }
            for v in &decl.variants {
                let fields = crate::world::substitute_fields(
                    &decl.type_params,
                    &v.fields,
                    &canonical_args,
                );
                for f in &fields {
                    check_one_constraint(&f.ty, constraint, solver, world, visited)?;
                }
            }
            Ok(())
        }
    }
}

pub fn check_constraints(
    ty: &Ty,
    constraints: Constraints,
    solver: &mut Solver,
    world: &World,
) -> Result<(), (Ty, Constraints)> {
    if constraints.is_empty() {
        return Ok(());
    }
    let mut visited = HashSet::new();
    for bit in [Constraints::EQ, Constraints::ORD, Constraints::KEY] {
        if constraints.contains(bit) {
            // If ty is a variable, attach all remaining constraints to it at
            // once to avoid partially constraining it before binding.
            let resolved = deref(solver, ty);
            if let Ty::Var(id) = resolved {
                let Some(info) = solver.var_mut(id as usize) else {
                    return Err((resolved, constraints));
                };
                let merged = info.constraints.union(constraints);
                info.constraints = merged;
                return Ok(());
            }
            visited.clear();
            check_one_constraint(&resolved, bit, solver, world, &mut visited)?;
        }
    }
    Ok(())
}

fn bind_var(
    id: u32,
    ty: Ty,
    solver: &mut Solver,
    world: &World,
) -> Result<Ty, UnifyError> {
    let ty = deref(solver, &ty);
    let Some((var_constraints, bottom_only)) = solver
        .vars
        .get(id as usize)
        .map(|v| (v.constraints, v.bottom_only))
    else {
        return Err(UnifyError::Mismatch(ty, Ty::Var(id)));
    };
    if let Ty::Var(other) = ty {
        if other == id {
            return Ok(Ty::Var(id));
        }
        let Some(other_info) = solver.var_mut(other as usize) else {
            return Err(UnifyError::Mismatch(Ty::Var(other), Ty::Var(id)));
        };
        // Merge constraints onto the surviving variable.
        other_info.constraints = other_info.constraints.union(var_constraints);
        other_info.bottom_only |= bottom_only;
        if let Some(info) = solver.var_mut(id as usize) {
            info.binding = Some(Ty::Var(other));
        }
        return Ok(Ty::Var(other));
    }
    if occurs(id, &ty, solver) {
        return Err(UnifyError::Occurs);
    }
    if ty == Ty::Any && !var_constraints.is_empty() {
        return Err(UnifyError::Constraint(Ty::Any, var_constraints));
    }
    if let Err((bad, c)) = check_constraints(&ty, var_constraints, solver, world) {
        // Bind anyway to prevent cascading diagnostics from repeating the
        // same constraint failure on later uses of this type variable.
        if let Some(info) = solver.var_mut(id as usize) {
            info.binding = Some(ty.clone());
        }
        return Err(UnifyError::Constraint(bad, c));
    }
    if let Some(info) = solver.var_mut(id as usize) {
        info.binding = Some(ty.clone());
    }
    Ok(deref(solver, &ty))
}

fn unify_function(
    a: &FuncType,
    b: &FuncType,
    solver: &mut Solver,
    world: &World,
) -> Result<(), UnifyError> {
    if a.is_async != b.is_async || a.allow_keywords != b.allow_keywords {
        return Err(UnifyError::Mismatch(
            Ty::Function(std::rc::Rc::new(b.clone())),
            Ty::Function(std::rc::Rc::new(a.clone())),
        ));
    }
    if a.params.len() != b.params.len() {
        return Err(UnifyError::Mismatch(
            Ty::Function(std::rc::Rc::new(b.clone())),
            Ty::Function(std::rc::Rc::new(a.clone())),
        ));
    }
    for (pa, pb) in a.params.iter().zip(b.params.iter()) {
        if pa.optional != pb.optional {
            return Err(UnifyError::Mismatch(
                Ty::Function(std::rc::Rc::new(b.clone())),
                Ty::Function(std::rc::Rc::new(a.clone())),
            ));
        }
        if let (Some(na), Some(nb)) = (&pa.name, &pb.name) {
            if na != nb {
                return Err(UnifyError::Mismatch(
                    Ty::Function(std::rc::Rc::new(b.clone())),
                    Ty::Function(std::rc::Rc::new(a.clone())),
                ));
            }
        }
        unify_inner(&pa.ty, &pb.ty, solver, world).map_err(|_| {
            UnifyError::Mismatch(
                Ty::Function(std::rc::Rc::new(b.clone())),
                Ty::Function(std::rc::Rc::new(a.clone())),
            )
        })?;
    }
    match (&a.variadic, &b.variadic) {
        (None, None) => {}
        (Some(ra), Some(rb)) if ra.min == rb.min => {
            unify_inner(&ra.ty, &rb.ty, solver, world).map_err(|_| {
                UnifyError::Mismatch(
                    Ty::Function(std::rc::Rc::new(b.clone())),
                    Ty::Function(std::rc::Rc::new(a.clone())),
                )
            })?;
        }
        _ => {
            return Err(UnifyError::Mismatch(
                Ty::Function(std::rc::Rc::new(b.clone())),
                Ty::Function(std::rc::Rc::new(a.clone())),
            ));
        }
    }
    unify_inner(&a.ret, &b.ret, solver, world).map_err(|_| {
        UnifyError::Mismatch(
            Ty::Function(std::rc::Rc::new(b.clone())),
            Ty::Function(std::rc::Rc::new(a.clone())),
        )
    })?;
    Ok(())
}

pub fn unify(
    a: &Ty,
    b: &Ty,
    solver: &mut Solver,
    world: &World,
) -> Result<Ty, UnifyError> {
    unify_inner(a, b, solver, world)
}

fn unify_inner(
    a: &Ty,
    b: &Ty,
    solver: &mut Solver,
    world: &World,
) -> Result<Ty, UnifyError> {
    let a = deref(solver, a);
    let b = deref(solver, b);
    match (&a, &b) {
        (Ty::Never, Ty::Var(y)) => {
            let Some(info) = solver.var_mut(*y as usize) else {
                return Err(UnifyError::Mismatch(a, b));
            };
            info.bottom_only = true;
            Ok(Ty::Var(*y))
        }
        (Ty::Var(x), Ty::Never) => {
            let Some(info) = solver.var_mut(*x as usize) else {
                return Err(UnifyError::Mismatch(a, b));
            };
            info.bottom_only = true;
            Ok(Ty::Var(*x))
        }
        (Ty::Var(x), Ty::Var(y)) if x == y => Ok(Ty::Var(*x)),
        (Ty::Var(x), _) => bind_var(*x, b.clone(), solver, world),
        (_, Ty::Var(y)) => bind_var(*y, a.clone(), solver, world),
        (Ty::None, Ty::None)
        | (Ty::Bool, Ty::Bool)
        | (Ty::Int, Ty::Int)
        | (Ty::Float, Ty::Float)
        | (Ty::String, Ty::String)
        | (Ty::Bytes, Ty::Bytes)
        | (Ty::Error, Ty::Error)
        | (Ty::Never, Ty::Never)
        | (Ty::Any, Ty::Any) => Ok(a),
        (Ty::Host(h1), Ty::Host(h2)) if h1 == h2 => Ok(a),
        (Ty::GenericParam { id: i1, .. }, Ty::GenericParam { id: i2, .. }) if i1 == i2 => Ok(a),
        (
            Ty::Module { id: i1, .. },
            Ty::Module { id: i2, boundary: b2, .. },
        ) if i1 == i2 && matches!(&a, Ty::Module { boundary: b1, .. } if b1 == b2) => Ok(a),
        (Ty::List(x), Ty::List(y)) => Ok(Ty::list(unify_inner(x, y, solver, world)?)),
        (Ty::Map(k1, v1), Ty::Map(k2, v2)) => Ok(Ty::map(
            unify_inner(k1, k2, solver, world)?,
            unify_inner(v1, v2, solver, world)?,
        )),
        (Ty::Task(x), Ty::Task(y)) => Ok(Ty::task(unify_inner(x, y, solver, world)?)),
        (Ty::Channel(x), Ty::Channel(y)) => {
            Ok(Ty::channel(unify_inner(x, y, solver, world)?))
        }
        (Ty::Cell(x), Ty::Cell(y)) => Ok(Ty::cell(unify_inner(x, y, solver, world)?)),
        (Ty::Iterator(x), Ty::Iterator(y)) => {
            Ok(Ty::iterator(unify_inner(x, y, solver, world)?))
        }
        (Ty::Optional(x), Ty::Optional(y)) => {
            Ok(Ty::optional(unify_inner(x, y, solver, world)?))
        }
        (Ty::Record(i1, n1, args1), Ty::Record(i2, _, args2)) if i1 == i2 => {
            if args1.len() != args2.len() {
                return Err(UnifyError::Mismatch(b, a));
            }
            let mut args = Vec::with_capacity(args1.len());
            for (x, y) in args1.iter().zip(args2.iter()) {
                args.push(unify_inner(x, y, solver, world)?);
            }
            Ok(Ty::Record(*i1, n1.clone(), args))
        }
        (Ty::Enum(i1, n1, args1), Ty::Enum(i2, _, args2)) if i1 == i2 => {
            if args1.len() != args2.len() {
                return Err(UnifyError::Mismatch(b, a));
            }
            let mut args = Vec::with_capacity(args1.len());
            for (x, y) in args1.iter().zip(args2.iter()) {
                args.push(unify_inner(x, y, solver, world)?);
            }
            Ok(Ty::Enum(*i1, n1.clone(), args))
        }
        (Ty::Function(f1), Ty::Function(f2)) => {
            if std::rc::Rc::ptr_eq(f1, f2) {
                return Ok(a);
            }
            unify_function(f1, f2, solver, world)?;
            Ok(b)
        }
        (Ty::GenericFn(g1), Ty::GenericFn(g2)) if g1.id == g2.id => Ok(a),
        (Ty::Overload(o1), Ty::Overload(o2)) if o1.id == o2.id => Ok(a),
        _ => Err(UnifyError::Mismatch(b, a)),
    }
}

fn assign_inner(
    actual: &Ty,
    expected: &Ty,
    solver: &mut Solver,
    world: &World,
) -> Result<(), UnifyError> {
    let a = deref(solver, actual);
    let e = deref(solver, expected);
    if matches!(a, Ty::Never) {
        // Bottom is assignable to every type without constraining an
        // unbound target variable; later non-bottom uses determine its type.
        if let Ty::Var(ve) = e {
            let Some(info) = solver.var_mut(ve as usize) else {
                return Err(UnifyError::Mismatch(e, a));
            };
            info.bottom_only = true;
        }
        return Ok(());
    }
    if matches!(e, Ty::Any) {
        return Ok(());
    }
    match (&a, &e) {
        (Ty::Var(va), Ty::Var(ve)) if va == ve => Ok(()),
        (Ty::Var(va), _) => {
            bind_var(*va, e.clone(), solver, world)?;
            Ok(())
        }
        (_, Ty::Var(ve)) => {
            bind_var(*ve, a.clone(), solver, world)?;
            Ok(())
        }
        (Ty::Any, _) => Err(UnifyError::AnyUse(e, a)),
        _ => assign_inner_non_var(&a, &e, solver, world),
    }
}

fn assign_inner_non_var(
    a: &Ty,
    e: &Ty,
    solver: &mut Solver,
    world: &World,
) -> Result<(), UnifyError> {
    let a = a.clone();
    let e = e.clone();
    match (&a, &e) {
        (Ty::None, Ty::None) | (Ty::None, Ty::Optional(_)) => Ok(()),
        (_, Ty::Optional(inner)) => {
            if matches!(a, Ty::Optional(_)) {
                if let Ty::Optional(ai) = &a {
                    assign_inner(ai, inner, solver, world).map_err(|err| map_assign_err(err, &a, &e))
                } else {
                    Ok(())
                }
            } else {
                assign_inner(&a, inner, solver, world).map_err(|err| map_assign_err(err, &a, &e))
            }
        }
        (Ty::Optional(_), _) => Err(UnifyError::Mismatch(e, a)),
        (Ty::List(x), Ty::List(y)) => {
            assign_inner(x, y, solver, world).map_err(|err| map_assign_err(err, &a, &e))
        }
        (Ty::Map(k1, v1), Ty::Map(k2, v2)) => {
            assign_inner(k1, k2, solver, world).map_err(|err| map_assign_err(err, &a, &e))?;
            assign_inner(v1, v2, solver, world).map_err(|err| map_assign_err(err, &a, &e))
        }
        (Ty::Function(f1), Ty::Function(f2)) => {
            if f1.is_async != f2.is_async || f1.params.len() != f2.params.len() {
                return Err(UnifyError::Mismatch(e, a));
            }
            // Callers calling through the expected type may use keyword
            // arguments only when the actual callable accepts keywords.
            if f2.allow_keywords && !f1.allow_keywords {
                return Err(UnifyError::Mismatch(e, a));
            }
            for (pa, pb) in f1.params.iter().zip(f2.params.iter()) {
                if pa.optional != pb.optional {
                    return Err(UnifyError::Mismatch(e, a));
                }
                match (&pa.name, &pb.name) {
                    (Some(an), Some(en)) if an != en => {
                        return Err(UnifyError::Mismatch(e, a));
                    }
                    (None, Some(_)) if f2.allow_keywords => {
                        return Err(UnifyError::Mismatch(e, a));
                    }
                    _ => {}
                }
                unify_inner(&pa.ty, &pb.ty, solver, world)
                    .map_err(|_| UnifyError::Mismatch(e.clone(), a.clone()))?;
            }
            match (&f1.variadic, &f2.variadic) {
                (None, None) => {}
                (Some(r1), Some(r2)) if r1.min == r2.min => {
                    unify_inner(&r1.ty, &r2.ty, solver, world)
                        .map_err(|_| UnifyError::Mismatch(e.clone(), a.clone()))?;
                }
                _ => return Err(UnifyError::Mismatch(e, a)),
            }
            assign_inner(&f1.ret, &f2.ret, solver, world)
                .map_err(|err| map_assign_err(err, &a, &e))?;
            Ok(())
        }
        _ => {
            // Strict same-type unification for nominal/container-invariant types.
            unify_inner(&a, &e, solver, world).map(|_| ())
        }
    }
}

fn map_assign_err(err: UnifyError, actual: &Ty, expected: &Ty) -> UnifyError {
    match err {
        UnifyError::Mismatch(_, _) => UnifyError::Mismatch(expected.clone(), actual.clone()),
        other => other,
    }
}

pub fn assign(
    actual: &Ty,
    expected: &Ty,
    solver: &mut Solver,
    world: &World,
) -> Result<(), UnifyError> {
    assign_inner(actual, expected, solver, world)
}

pub fn join_types(
    a: &Ty,
    b: &Ty,
    solver: &mut Solver,
    world: &World,
) -> Result<Ty, UnifyError> {
    let a = deref(solver, a);
    let b = deref(solver, b);
    if matches!(a, Ty::Never) {
        return Ok(b);
    }
    if matches!(b, Ty::Never) {
        return Ok(a);
    }
    if matches!(a, Ty::Any) && matches!(b, Ty::Any) {
        return Ok(Ty::Any);
    }
    if matches!(a, Ty::Any) || matches!(b, Ty::Any) {
        let any = if matches!(a, Ty::Any) { a.clone() } else { b.clone() };
        let other = if matches!(a, Ty::Any) { b.clone() } else { a.clone() };
        let expected = Ty::optional(other.clone());
        return Err(UnifyError::AnyUse(expected, any));
    }
    match (&a, &b) {
        (Ty::None, Ty::None) => Ok(Ty::None),
        (Ty::None, Ty::Optional(_)) | (Ty::Optional(_), Ty::None) => Ok(if matches!(a, Ty::Optional(_)) { a } else { b }),
        (Ty::None, _) => Ok(Ty::optional(b)),
        (_, Ty::None) => Ok(Ty::optional(a)),
        (Ty::Optional(ia), Ty::Optional(ib)) => {
            match unify_inner(ia, ib, solver, world) {
                Ok(t) => Ok(Ty::optional(t)),
                Err(UnifyError::Mismatch(_, _)) => Err(UnifyError::Mismatch(b, a)),
                Err(e) => Err(e),
            }
        }
        (Ty::Optional(ia), _) => match unify_inner(ia, &b, solver, world) {
            Ok(t) => Ok(Ty::optional(t)),
            Err(UnifyError::Mismatch(_, _)) => Err(UnifyError::Mismatch(b, a)),
            Err(e) => Err(e),
        },
        (_, Ty::Optional(ib)) => match unify_inner(&a, ib, solver, world) {
            Ok(t) => Ok(Ty::optional(t)),
            Err(UnifyError::Mismatch(_, _)) => Err(UnifyError::Mismatch(a, b)),
            Err(e) => Err(e),
        },
        _ => unify_inner(&a, &b, solver, world),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin() -> VarOrigin {
        VarOrigin {
            module_id: 0,
            path: None,
            line: 1,
            col: 1,
            span: None,
            message: String::new(),
        }
    }

    #[test]
    fn solver_rollback_restores_existing_vars_and_reclaims_new_vars() {
        let mut solver = Solver::default();
        let Ty::Var(id) = solver.fresh_var(Constraints::NONE, origin()) else {
            panic!("fresh_var must return a variable");
        };
        let cp = solver.checkpoint();
        {
            let var = solver.var_mut(id as usize).expect("variable exists");
            var.binding = Some(Ty::Int);
            var.constraints = Constraints::ORD;
            var.bottom_only = true;
        }
        let Ty::Var(new_id) = solver.fresh_var(Constraints::NONE, origin()) else {
            panic!("fresh_var must return a variable");
        };
        solver.var_mut(new_id as usize).expect("new variable").binding = Some(Ty::String);
        solver.rollback(cp);
        assert_eq!(solver.vars.len(), 1);
        let var = &solver.vars[id as usize];
        assert!(var.binding.is_none());
        assert_eq!(var.constraints, Constraints::NONE);
        assert!(!var.bottom_only);
    }

    #[test]
    fn solver_inner_commit_stays_undoable_by_outer_rollback() {
        let mut solver = Solver::default();
        let Ty::Var(first) = solver.fresh_var(Constraints::NONE, origin()) else {
            panic!("fresh_var must return a variable");
        };
        let outer = solver.checkpoint();
        solver.var_mut(first as usize).expect("first").binding = Some(Ty::Int);
        let inner = solver.checkpoint();
        let Ty::Var(second) = solver.fresh_var(Constraints::NONE, origin()) else {
            panic!("fresh_var must return a variable");
        };
        solver.var_mut(second as usize).expect("second").binding = Some(Ty::Float);
        solver.commit(inner);
        assert_eq!(solver.vars.len(), 2);
        assert_eq!(solver.vars[second as usize].binding, Some(Ty::Float));
        solver.rollback(outer);
        assert_eq!(solver.vars.len(), 1);
        assert!(solver.vars[first as usize].binding.is_none());
    }
}

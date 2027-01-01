#![forbid(unsafe_code)]

//! Levitas static type checker and compile gate (SPEC §4.13, §9.5).
//!
//! Public entry points check a source string, a file, or a set of entry files
//! and return checked module interfaces plus source-located diagnostics. The
//! checker resolves the reachable module graph (project-root source modules,
//! bundled `std.*` catalog modules, and untyped dynamic-plugin boundaries),
//! builds nominal interfaces dependency-first, and typechecks every reachable
//! body with bidirectional inference, generic constraint solving, narrowing,
//! exhaustive matching, definite assignment, and read-only mutation rules.
//!
//! Dynamic plugin loading is intentionally not performed here: when plugin
//! loading is enabled (the default, matching the CLI unless `--no-plugins`),
//! an unresolved single-identifier non-`std` module resolves to an untyped
//! `any` boundary namespace whose exports must be narrowed before use. When
//! `--no-plugins` disables loading, the same import is a clear module-not-found
//! error. Runtime plugin loading remains the executor's responsibility.

pub mod bindings;
pub mod catalog;
pub mod checker;
pub mod diag;
pub mod graph;
pub mod result;
pub mod solve;
pub mod ty;
pub mod world;

pub use diag::{DiagnosticStyle, TypeDiagnostic};
pub use graph::{
    check_file, check_file_parsed, check_file_source, check_files, check_source,
    check_source_parsed, CheckerSession,
};
pub use levitas_syntax::snapshot::{ModuleSnapshot, SnapshotResolution, SnapshotSource};
pub use result::{
    CheckNativeModule, CheckOptions, CheckResult, CheckedModule, ImportBindingInfo, ModuleKind,
    NativeModuleSignature,
};
pub use ty::{
    BuiltinKind, Constraints, EnumDecl, FieldDef, FuncType, GenericFnInfo, HostKind,
    HostMethodArity, HostMethodDecl, HostTypeDecl, ModuleInterface, OverloadCandidate,
    OverloadFn, ParamSig, RecordDecl, SpecialFn, Ty, TypeExport, TypeParamDef,
    VariadicParam, VariantDef,
};

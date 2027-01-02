//! Dev-only test support for the workspace dynamic-plugin fixture cdylib.
//!
//! [`fixture_library`] builds the `levitas-plugin-fixture` package (module
//! name `lvtestplugin`) for the active Cargo profile by running
//! `cargo build -p levitas-plugin-fixture` and returns the resulting library
//! path.
//!
//! Cargo's incremental build decides whether anything needs recompiling, so
//! source, manifest, lockfile, dependency, and toolchain changes are all
//! handled without a hand-maintained staleness check. The first call in a
//! process always invokes Cargo and caches the result (success or error) in a
//! [`OnceLock`]; later calls in the same process return the cached result
//! without spawning Cargo again.
//!
//! This crate is unpublished, test-only workspace support and assumes the
//! standard repository layout (`crates/levitas/fixtures/<member>`); it locates the workspace
//! root from `CARGO_MANIFEST_DIR` at compile time and derives the target
//! profile directory from the current test/benchmark executable, falling back
//! to `CARGO_TARGET_DIR` or `<workspace>/target`. Callers must run from a
//! Cargo-built test or benchmark executable in this workspace. The function
//! shells out to Cargo and returns an error when the workspace layout is
//! unexpected, Cargo cannot be invoked, the build fails, or the expected
//! artifact is missing after the build; it does not panic.

#![forbid(unsafe_code)]

use levitas_plugin_loader::library_filename;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

fn fixture_build_profile_dir() -> Result<(PathBuf, PathBuf, &'static str), String> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .ancestors()
        .nth(4)
        .ok_or_else(|| {
            format!(
                "plugin test support expects crates/levitas/fixtures/<member> layout, got {}",
                manifest_dir.display()
            )
        })?
        .to_path_buf();
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot locate current test/benchmark executable: {}", e))?;
    let profile_dir = exe
        .ancestors()
        .skip(1)
        .find(|ancestor| {
            matches!(
                ancestor.file_name().and_then(|name| name.to_str()),
                Some("debug") | Some("release")
            )
        })
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| {
            let fallback = if cfg!(debug_assertions) { "debug" } else { "release" };
            let base = std::env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| workspace_root.join("target"));
            base.join(fallback)
        });
    let profile: &'static str = match profile_dir.file_name().and_then(|name| name.to_str()) {
        Some("release") => "release",
        _ => "debug",
    };
    Ok((workspace_root, profile_dir, profile))
}

fn build_named_fixture(package: &str, module_name: &str) -> Result<PathBuf, String> {
    let (workspace_root, profile_dir, profile) = fixture_build_profile_dir()?;
    let target_root = profile_dir
        .parent()
        .ok_or_else(|| {
            format!(
                "target profile directory has no parent: {}",
                profile_dir.display()
            )
        })?
        .to_path_buf();
    let artifact = profile_dir.join(library_filename(module_name));
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.arg("build")
        .arg("-p")
        .arg(package)
        .current_dir(&workspace_root)
        .env("CARGO_TARGET_DIR", &target_root);
    if profile == "release" {
        cmd.arg("--release");
    }
    let status = cmd.status().map_err(|e| {
        format!(
            "failed to run cargo build -p {} in {}: {}",
            package,
            workspace_root.display(),
            e
        )
    })?;
    if !status.success() {
        return Err(format!(
            "cargo build -p {} failed with status {}",
            package, status
        ));
    }
    if !artifact.is_file() {
        return Err(format!(
            "fixture plugin artifact missing after build: {}",
            artifact.display()
        ));
    }
    Ok(artifact)
}

fn build_fixture() -> Result<PathBuf, String> {
    build_named_fixture("levitas-plugin-fixture", "lvtestplugin")
}

/// Build (once per process) and return the workspace `lvtestplugin` fixture
/// cdylib for the active Cargo profile.
///
/// The first call runs `cargo build -p levitas-plugin-fixture` (Cargo performs
/// incremental staleness checking); subsequent calls in the same process
/// return the cached path. Returns an error instead of panicking if the
/// workspace layout is unexpected, Cargo cannot run, the build fails, or the
/// artifact does not exist.
pub fn fixture_library() -> Result<PathBuf, String> {
    static ARTIFACT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    ARTIFACT.get_or_init(build_fixture).clone()
}

/// Build (once per process) and return the arity-metadata fixture cdylib
/// (module name `lvbadarity`) whose export declares `range(0, Some(usize::MAX))`.
pub fn arity_fixture_library() -> Result<PathBuf, String> {
    static ARTIFACT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    ARTIFACT
        .get_or_init(|| build_named_fixture("levitas-plugin-arity-fixture", "lvbadarity"))
        .clone()
}

/// Build (once per process) and return the workspace collision fixture cdylib
/// (module name `lvcollide`) whose value export and host type share a name.
pub fn collision_fixture_library() -> Result<PathBuf, String> {
    static ARTIFACT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    ARTIFACT
        .get_or_init(|| build_named_fixture("levitas-plugin-collision-fixture", "lvcollide"))
        .clone()
}

/// Build (once per process) and return the protocol-next collision fixture
/// cdylib (module name `lvprotocolnext`) whose host type declares both an
/// iterator hook and a `next` method.
pub fn protocol_next_fixture_library() -> Result<PathBuf, String> {
    static ARTIFACT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    ARTIFACT
        .get_or_init(|| {
            build_named_fixture("levitas-plugin-protocol-next-fixture", "lvprotocolnext")
        })
        .clone()
}

/// Build (once per process) and return the protocol-close collision fixture
/// cdylib (module name `lvprotocolclose`) whose host type declares both a
/// close hook and a `close` method.
pub fn protocol_close_fixture_library() -> Result<PathBuf, String> {
    static ARTIFACT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    ARTIFACT
        .get_or_init(|| {
            build_named_fixture("levitas-plugin-protocol-close-fixture", "lvprotocolclose")
        })
        .clone()
}

/// Build (once per process) and return the reserved-builtin-host-type fixture
/// cdylib (module name `lvreservedhost`) whose declared host type reuses the
/// reserved built-in host type name `file`.
pub fn reserved_host_type_fixture_library() -> Result<PathBuf, String> {
    static ARTIFACT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    ARTIFACT
        .get_or_init(|| {
            build_named_fixture(
                "levitas-plugin-reserved-host-type-fixture",
                "lvreservedhost",
            )
        })
        .clone()
}

/// Build (once per process) and return the entry-panic fixture cdylib
/// (module name `lvpanicentry`) whose host-type factory panics during module
/// entry setup.
pub fn entry_panic_fixture_library() -> Result<PathBuf, String> {
    static ARTIFACT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    ARTIFACT
        .get_or_init(|| {
            build_named_fixture("levitas-plugin-panic-entry-fixture", "lvpanicentry")
        })
        .clone()
}

/// Build (once per process) and return the signature-panic fixture cdylib
/// (module name `lvpanicsig`) whose signature expression panics during module
/// entry setup.
pub fn signature_panic_fixture_library() -> Result<PathBuf, String> {
    static ARTIFACT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    ARTIFACT
        .get_or_init(|| {
            build_named_fixture("levitas-plugin-panic-signature-fixture", "lvpanicsig")
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_library_builds_and_caches_workspace_cdylib() {
        let first = fixture_library().expect("fixture library must build");
        let second = fixture_library().expect("cached fixture library must be reused");
        assert_eq!(first, second);
        assert!(first.is_file(), "fixture artifact missing: {}", first.display());
        let expected = levitas_plugin_loader::library_filename("lvtestplugin");
        assert_eq!(
            first.file_name().and_then(|name| name.to_str()),
            Some(expected.as_str())
        );
    }
}

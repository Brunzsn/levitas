#![forbid(unsafe_code)]

//! Project/plugin distribution support for Levitas (SPEC §14):
//! manifests, semver requirements, dependency resolution, lockfiles, the
//! global store, tarball packaging, and local-directory registries.

pub mod archive;
pub mod context;
pub mod json;
pub mod lock;
pub mod manifest;
pub mod registry;
pub mod resolve;
pub mod semver;
pub mod store;
pub mod toml;

pub use context::{
    alias_conflicts_own_module, check_plugin_manifest_compat, find_plugin_library, lock_satisfies_manifest,
    list_plugin_libraries, relative_path_string, ResolvedPlugin, ResolvedProject,
};
pub use lock::{LockEntry, Lockfile};
pub use manifest::{
    is_valid_alias, is_valid_plugin_name, Dependency, DependencySource, Manifest, PluginInfo,
    ProjectKind,
};
pub use registry::{
    fetch_index, fetch_tarball, install_from_registry, parse_index_document, publish_to_local,
    resolve_registry, yank_in_local, IndexDependency, IndexDocument, IndexVersion, RegistryKind,
    RegistryLocation, DEFAULT_REGISTRY_URL, UNDER_CONSTRUCTION,
};
pub use resolve::{resolve_and_install, resolve_for_install_locked, ResolveOptions};
pub use semver::{Version, VersionReq};
pub use store::{
    find_store_plugin, install_tarball, levitas_home, normalize_checksum, store_plugin_dir,
};

use archive::{make_targz, TarEntry};
use manifest::MANIFEST_FILE;
use std::path::Path;

/// Compiler version used for `[plugin] levitas` compatibility checks.
pub fn compiler_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION"))
        .unwrap_or_else(|_| Version::new(0, 2, 0))
}

/// Strip Windows verbatim prefixes from a path.
pub fn strip_verbatim_prefix(path: &std::path::Path) -> std::path::PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return std::path::PathBuf::from(format!(r"\\{}", rest));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return std::path::PathBuf::from(rest);
    }
    path.to_path_buf()
}

pub fn canonicalize_clean(path: &std::path::Path) -> std::path::PathBuf {
    match std::fs::canonicalize(path) {
        Ok(p) => strip_verbatim_prefix(&p),
        Err(_) => strip_verbatim_prefix(path),
    }
}

/// Host target triple used for `prebuilt/<target-triple>/`.
pub fn host_target_triple() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        "x86" => "i686",
        "arm" => "armv7",
        "riscv64" => "riscv64gc",
        other => other,
    };
    match std::env::consts::OS {
        "windows" => {
            let env = if cfg!(target_env = "gnu") { "gnu" } else { "msvc" };
            format!("{}-pc-windows-{}", arch, env)
        }
        "macos" => format!("{}-apple-darwin", arch),
        "linux" => {
            let env = if cfg!(target_env = "musl") { "musl" } else { "gnu" };
            format!("{}-unknown-linux-{}", arch, env)
        }
        other => format!("{}-unknown-{}", arch, other),
    }
}

/// Platform shared-library filename for a single module / plugin name.
pub fn library_filename(name: &str) -> String {
    levitas_plugin_loader::library_filename(name)
}

pub fn is_shared_library_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("dll") | Some("so") | Some("dylib")
    )
}

/// Validate that every public export of a public native module declares a
/// checked typed signature (SPEC §14.5).
pub fn validate_public_native_exports(
    module: &levitas_plugin_loader::PluginModule,
    module_display: &str,
    module_public: bool,
) -> Result<(), String> {
    if !module_public {
        return Ok(());
    }
    for export in module.exports() {
        if export.name.starts_with('_') {
            continue;
        }
        let typed = match export.kind {
            levitas_plugin_loader::PluginExportKind::Constant => export.ty.is_some(),
            levitas_plugin_loader::PluginExportKind::Function
            | levitas_plugin_loader::PluginExportKind::AsyncFunction => export.sig.is_some(),
        };
        if !typed {
            return Err(format!(
                "native module '{}' export '{}' must declare a typed signature",
                module_display, export.name
            ));
        }
    }
    Ok(())
}

/// Collect the immutable plugin tarball contents: `levitas.toml` at the root,
/// the `.lv` module tree, and `prebuilt/<target-triple>/` artifacts.
pub fn collect_plugin_package(plugin_dir: &Path) -> Result<Vec<TarEntry>, String> {
    let manifest_path = plugin_dir.join(MANIFEST_FILE);
    if !manifest_path.is_file() {
        return Err(format!(
            "plugin project is missing '{}'",
            manifest_path.display()
        ));
    }
    let manifest_bytes = std::fs::read(&manifest_path)
        .map_err(|e| format!("cannot read '{}': {}", manifest_path.display(), e))?;
    let mut entries = vec![TarEntry { path: MANIFEST_FILE.to_string(), data: manifest_bytes }];
    let mut stack = vec![(plugin_dir.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<_> = rd.flatten().collect();
        children.sort_by_key(|e| e.file_name());
        for entry in children {
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            if path.is_dir() {
                if prefix.is_empty()
                    && (name == "native" || name == "target" || name.starts_with('.'))
                {
                    continue;
                }
                if !prefix.is_empty() && name.starts_with('.') {
                    continue;
                }
                if !prefix.is_empty() && path.join(MANIFEST_FILE).is_file() {
                    continue;
                }
                let next_prefix = if prefix.is_empty() {
                    name
                } else {
                    format!("{}/{}", prefix, name)
                };
                stack.push((path, next_prefix));
            } else if path.is_file() {
                let rel = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{}/{}", prefix, name)
                };
                let is_lv = path.extension().and_then(|e| e.to_str()) == Some("lv");
                let is_prebuilt = prefix == "prebuilt" || prefix.starts_with("prebuilt/");
                if is_lv || is_prebuilt {
                    let data = std::fs::read(&path)
                        .map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
                    entries.push(TarEntry { path: rel, data });
                }
            }
        }
    }
    Ok(entries)
}

/// Build the deterministic plugin tarball bytes plus `<name>-<version>.tar.gz`
/// filename and SHA-256 checksum.
pub fn build_plugin_tarball(
    plugin_dir: &Path,
    info: &PluginInfo,
) -> Result<(Vec<u8>, String, String), String> {
    let entries = collect_plugin_package(plugin_dir)?;
    let bytes = make_targz(entries)?;
    let checksum = archive::sha256_hex(&bytes);
    let filename = format!("{}-{}.tar.gz", info.name, info.version);
    Ok((bytes, filename, checksum))
}

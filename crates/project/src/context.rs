//! Resolved project/plugin graph consumed by the compile gate and runtime
//! (SPEC §9.2, §9.5, §14.1–§14.3).

use crate::lock::{LockEntry, Lockfile};
use crate::manifest::{is_valid_plugin_name, Dependency, DependencySource, Manifest, PluginInfo, ProjectKind, MANIFEST_FILE};
use crate::registry::resolve_registry;
use crate::semver::Version;
use crate::store::find_store_plugin;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSourceKind {
    Path { relative: String },
    Registry { url: String, checksum: String },
}

#[derive(Debug, Clone)]
pub struct ResolvedPlugin {
    pub name: String,
    pub version: Version,
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub info: PluginInfo,
    pub source: PluginSourceKind,
    /// Local dependency alias -> canonical plugin name (direct dependencies only).
    pub dependencies: BTreeMap<String, String>,
    /// Canonical plugin names of direct dependencies.
    pub dependency_names: Vec<String>,
}

impl ResolvedPlugin {
    pub fn root_file(&self) -> String {
        self.info.root_file()
    }

    pub fn root_module_segments(&self) -> Vec<String> {
        self.info.root_module_path().unwrap_or_default()
    }

    pub fn root_source_path(&self) -> PathBuf {
        let rel = self.root_file();
        let mut path = self.dir.clone();
        for part in rel.replace('\\', "/").split('/') {
            path.push(part);
        }
        path
    }

    pub fn source_module_path(&self, segments: &[String]) -> PathBuf {
        let mut path = self.dir.clone();
        if segments.is_empty() {
            return path;
        }
        for seg in &segments[..segments.len() - 1] {
            path.push(seg);
        }
        path.push(format!("{}.lv", segments[segments.len() - 1]));
        path
    }

    /// Display name of a source/native module inside this plugin.
    pub fn module_display(&self, segments: &[String]) -> String {
        if segments.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.name, segments.join("."))
        }
    }

    pub fn prebuilt_dir(&self) -> PathBuf {
        self.dir.join("prebuilt").join(crate::host_target_triple())
    }

    pub fn has_native_part(&self) -> bool {
        self.dir.join("prebuilt").is_dir() || self.dir.join("native").is_dir()
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedProject {
    pub root: PathBuf,
    pub root_manifest: Option<Manifest>,
    pub root_dependencies: BTreeMap<String, String>,
    pub plugins: BTreeMap<String, ResolvedPlugin>,
}

impl ResolvedProject {
    pub fn empty(root: &Path) -> Self {
        ResolvedProject {
            root: root.to_path_buf(),
            root_manifest: None,
            root_dependencies: BTreeMap::new(),
            plugins: BTreeMap::new(),
        }
    }

    pub fn plugin(&self, name: &str) -> Option<&ResolvedPlugin> {
        self.plugins.get(name)
    }

    pub fn root_plugin_info(&self) -> Option<&PluginInfo> {
        self.root_manifest.as_ref().and_then(|m| m.plugin())
    }

    /// A resolved view of the root project when the root itself is a plugin
    /// project (its source and native modules share the plugin namespace).
    pub fn root_plugin_resolved(&self) -> Option<ResolvedPlugin> {
        let manifest = self.root_manifest.as_ref()?;
        let info = manifest.plugin()?.clone();
        let mut dependency_names: Vec<String> = self
            .root_dependencies
            .values()
            .cloned()
            .collect();
        dependency_names.sort();
        dependency_names.dedup();
        Some(ResolvedPlugin {
            name: info.name.clone(),
            version: info.version.clone(),
            dir: self.root.clone(),
            manifest: manifest.clone(),
            info,
            source: PluginSourceKind::Path { relative: ".".to_string() },
            dependencies: self.root_dependencies.clone(),
            dependency_names,
        })
    }

    pub fn dependencies_for(&self, plugin: Option<&str>) -> Option<&BTreeMap<String, String>> {
        match plugin {
            None => Some(&self.root_dependencies),
            Some(name) => self.plugins.get(name).map(|p| &p.dependencies),
        }
    }

    pub fn load(root: &Path, compiler_version: &Version) -> Result<ResolvedProject, String> {
        let root = crate::canonicalize_clean(root);
        let manifest_path = root.join(MANIFEST_FILE);
        if !manifest_path.is_file() {
            return Ok(ResolvedProject::empty(&root));
        }
        let manifest = Manifest::load(&root)?;
        if let Some(info) = manifest.plugin() {
            check_compiler_compat(info, compiler_version)?;
        }
        let mut project = ResolvedProject {
            root: root.clone(),
            root_manifest: Some(manifest.clone()),
            root_dependencies: BTreeMap::new(),
            plugins: BTreeMap::new(),
        };

        // Validate root dependency aliases against root project modules.
        for alias in manifest.dependencies.keys() {
            if alias_conflicts_own_module(&root, alias) {
                return Err(format!(
                    "dependency alias '{}' conflicts with project module '{}'",
                    alias, alias
                ));
            }
        }

        if manifest.dependencies.is_empty() {
            return Ok(project);
        }

        let Some(lock) = Lockfile::load(&root)? else {
            return Err("levitas.lock is missing or out of date (run lv install)".to_string());
        };

        let mut visiting: HashSet<String> = HashSet::new();
        let mut loaded: BTreeMap<String, ResolvedPlugin> = BTreeMap::new();
        let mut root_deps = BTreeMap::new();
        for (alias, dep) in &manifest.dependencies {
            let resolved = resolve_dependency_for_context(
                dep,
                &root,
                &lock,
                &root,
                compiler_version,
            )?;
            verify_lock_entry_for_dependency(&resolved, &lock)?;
            root_deps.insert(alias.clone(), resolved.canonical_name.clone());
            ensure_plugin(
                &resolved.canonical_name,
                &lock,
                &root,
                compiler_version,
                &mut visiting,
                &mut loaded,
            )?;
        }

        // Every lock entry must be reachable from the root manifest; otherwise
        // the manifest removed a dependency without updating the lock.
        if loaded.len() != lock.entries.len()
            || lock.entries.keys().any(|name| !loaded.contains_key(name))
        {
            return Err("levitas.lock is missing or out of date (run lv install)".to_string());
        }

        project.root_dependencies = root_deps;
        project.plugins = loaded;
        Ok(project)
    }
}

fn check_compiler_compat(info: &PluginInfo, compiler_version: &Version) -> Result<(), String> {
    if !info.levitas.matches(compiler_version) {
        return Err(format!(
            "plugin '{}' requires levitas {}, current lv is {}",
            info.name, info.levitas, compiler_version
        ));
    }
    Ok(())
}

struct ResolvedDependency {
    canonical_name: String,
    version: Version,
    source: String,
    checksum: Option<String>,
    is_registry: bool,
}

fn normalize_source_path(project_root: &Path, source: &str) -> Result<PathBuf, String> {
    let rel = source
        .strip_prefix("path+")
        .ok_or_else(|| format!("invalid path source '{}'", source))?;
    if rel.starts_with('/') || rel.starts_with('\\') || (rel.len() >= 2 && rel.as_bytes()[1] == b':') {
        return Ok(crate::canonicalize_clean(Path::new(rel)));
    }
    let mut path = project_root.to_path_buf();
    for part in rel.replace('\\', "/").split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            path.pop();
        } else {
            path.push(part);
        }
    }
    Ok(crate::canonicalize_clean(&path))
}

fn resolve_dependency_for_context(
    dep: &Dependency,
    declaring_dir: &Path,
    lock: &Lockfile,
    project_root: &Path,
    compiler_version: &Version,
) -> Result<ResolvedDependency, String> {
    match &dep.source {
        DependencySource::Registry { plugin, requirement, registry } => {
            let location = resolve_registry(registry.as_deref())?;
            let source = location.lock_source();
            let Some(entry) = lock.entries.get(plugin) else {
                return Err("levitas.lock is missing or out of date (run lv install)".to_string());
            };
            if !requirement.matches(&entry.version) || entry.source != source {
                return Err("levitas.lock is missing or out of date (run lv install)".to_string());
            }
            if entry.checksum.is_none() {
                return Err("levitas.lock is missing or out of date (run lv install)".to_string());
            }
            Ok(ResolvedDependency {
                canonical_name: plugin.clone(),
                version: entry.version.clone(),
                source,
                checksum: entry.checksum.clone(),
                is_registry: true,
            })
        }
        DependencySource::Path { path, requirement } => {
            let plugin_dir = declaring_dir.join(path);
            let plugin_dir = crate::canonicalize_clean(&plugin_dir);
            let Some(plugin_manifest) = file_exists(&plugin_dir.join(MANIFEST_FILE)) else {
                return Err(format!(
                    "dependency '{}' path '{}' is not a plugin project",
                    dep.alias, path
                ));
            };
            let _ = plugin_manifest;
            let manifest = Manifest::load(&plugin_dir).map_err(|e| {
                format!("dependency '{}': {}", dep.alias, e)
            })?;
            let Some(info) = manifest.plugin() else {
                return Err(format!(
                    "dependency '{}' path '{}' is not a plugin project",
                    dep.alias, path
                ));
            };
            if let Some(req) = requirement {
                if !req.matches(&info.version) {
                    return Err(format!(
                        "plugin '{}' version {} does not satisfy requirement '{}'",
                        info.name, info.version, req
                    ));
                }
            }
            check_compiler_compat(info, compiler_version)?;
            let relative = relative_path_string(project_root, &plugin_dir);
            let expected_source = format!("path+{}", relative);
            let Some(entry) = lock.entries.get(&info.name) else {
                return Err("levitas.lock is missing or out of date (run lv install)".to_string());
            };
            if entry.version != info.version {
                return Err("levitas.lock is missing or out of date (run lv install)".to_string());
            }
            let entry_path = normalize_source_path(project_root, &entry.source)?;
            if entry_path != plugin_dir {
                return Err("levitas.lock is missing or out of date (run lv install)".to_string());
            }
            let _ = expected_source;
            Ok(ResolvedDependency {
                canonical_name: info.name.clone(),
                version: info.version.clone(),
                source: entry.source.clone(),
                checksum: entry.checksum.clone(),
                is_registry: false,
            })
        }
    }
}

fn verify_lock_entry_for_dependency(
    resolved: &ResolvedDependency,
    lock: &Lockfile,
) -> Result<(), String> {
    let Some(entry) = lock.entries.get(&resolved.canonical_name) else {
        return Err("levitas.lock is missing or out of date (run lv install)".to_string());
    };
    if entry.version != resolved.version || entry.source != resolved.source {
        return Err("levitas.lock is missing or out of date (run lv install)".to_string());
    }
    if resolved.is_registry && entry.checksum != resolved.checksum {
        return Err("levitas.lock is missing or out of date (run lv install)".to_string());
    }
    Ok(())
}

fn file_exists(path: &Path) -> Option<()> {
    if path.is_file() {
        Some(())
    } else {
        None
    }
}

fn ensure_plugin(
    name: &str,
    lock: &Lockfile,
    project_root: &Path,
    compiler_version: &Version,
    visiting: &mut HashSet<String>,
    loaded: &mut BTreeMap<String, ResolvedPlugin>,
) -> Result<(), String> {
    if loaded.contains_key(name) {
        return Ok(());
    }
    if !visiting.insert(name.to_string()) {
        // Dependency cycles are permitted at the plugin-graph level; module
        // import cycles are rejected by the compile gate with the usual
        // `circular import` diagnostic.
        return Ok(());
    }
    let Some(entry) = lock.entries.get(name) else {
        return Err("levitas.lock is missing or out of date (run lv install)".to_string());
    };
    let (dir, source_kind) = plugin_dir_from_lock(entry, project_root)?;
    let manifest = Manifest::load(&dir)?;
    let Some(info) = manifest.plugin().cloned() else {
        return Err(format!(
            "plugin '{}' {} is not a plugin project",
            entry.name, entry.version
        ));
    };
    if info.name != entry.name || info.version != entry.version {
        return Err("levitas.lock is missing or out of date (run lv install)".to_string());
    }
    check_compiler_compat(&info, compiler_version)?;
    for alias in manifest.dependencies.keys() {
        if alias_conflicts_own_module(&dir, alias) {
            return Err(format!(
                "dependency alias '{}' conflicts with project module '{}'",
                alias, alias
            ));
        }
    }
    let mut dependencies: BTreeMap<String, String> = BTreeMap::new();
    let mut dependency_names: Vec<String> = Vec::new();
    for (alias, dep) in &manifest.dependencies {
        let resolved =
            resolve_dependency_for_context(dep, &dir, lock, project_root, compiler_version)?;
        verify_lock_entry_for_dependency(&resolved, lock)?;
        dependencies.insert(alias.clone(), resolved.canonical_name.clone());
        if !dependency_names.contains(&resolved.canonical_name) {
            dependency_names.push(resolved.canonical_name.clone());
        }
    }
    dependency_names.sort();
    let mut locked_deps = entry.dependencies.clone();
    locked_deps.sort();
    locked_deps.dedup();
    if locked_deps != dependency_names {
        return Err("levitas.lock is missing or out of date (run lv install)".to_string());
    }
    for dep_name in &dependency_names {
        ensure_plugin(dep_name, lock, project_root, compiler_version, visiting, loaded)?;
    }
    visiting.remove(name);
    loaded.insert(
        name.to_string(),
        ResolvedPlugin {
            name: info.name.clone(),
            version: info.version.clone(),
            dir,
            manifest,
            info: info.clone(),
            source: source_kind,
            dependencies,
            dependency_names,
        },
    );
    Ok(())
}

fn plugin_dir_from_lock(
    entry: &LockEntry,
    project_root: &Path,
) -> Result<(PathBuf, PluginSourceKind), String> {
    if let Some(url) = entry.registry_url() {
        let Some(checksum) = entry.checksum.as_deref() else {
            return Err(format!(
                "levitas.lock entry for '{}' is missing its checksum",
                entry.name
            ));
        };
        let Some(dir) = find_store_plugin(checksum) else {
            return Err(format!(
                "plugin '{}' {} is not installed (run lv install)",
                entry.name, entry.version
            ));
        };
        Ok((
            dir,
            PluginSourceKind::Registry {
                url: url.to_string(),
                checksum: checksum.to_string(),
            },
        ))
    } else if let Some(path_text) = entry.path_text() {
        let dir = normalize_source_path(project_root, &entry.source)?;
        if !dir.join(MANIFEST_FILE).is_file() {
            return Err(format!(
                "plugin '{}' {} is not installed (path '{}' does not exist)",
                entry.name, entry.version, path_text
            ));
        }
        Ok((
            dir,
            PluginSourceKind::Path { relative: path_text.to_string() },
        ))
    } else {
        Err(format!("invalid lockfile source '{}'", entry.source))
    }
}

/// Compute a relative path using '/' separators when possible.
pub fn relative_path_string(from: &Path, to: &Path) -> String {
    let from_canon = crate::canonicalize_clean(from);
    let to_canon = crate::canonicalize_clean(to);
    let from_parts: Vec<String> = path_parts(&from_canon);
    let to_parts: Vec<String> = path_parts(&to_canon);
    let mut common = 0;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    if common == 0 {
        return to_canon.display().to_string().replace('\\', "/");
    }
    let mut out = Vec::new();
    for _ in common..from_parts.len() {
        out.push("..".to_string());
    }
    for part in &to_parts[common..] {
        out.push(part.clone());
    }
    if out.is_empty() {
        ".".to_string()
    } else {
        out.join("/")
    }
}

fn path_parts(path: &Path) -> Vec<String> {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    text.split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}


/// Check whether an existing lockfile still matches the root manifest and
/// the locked graph shape, without requiring registry store entries to be
/// installed yet (used by `lv install`).
pub fn lock_satisfies_manifest(
    root: &Path,
    manifest: &Manifest,
    lock: &Lockfile,
    compiler_version: &Version,
) -> Result<(), String> {
    let root = crate::canonicalize_clean(root);
    if let Some(info) = manifest.plugin() {
        check_compiler_compat(info, compiler_version)?;
    }
    if manifest.dependencies.is_empty() {
        if lock.entries.is_empty() {
            return Ok(());
        }
        return Err("levitas.lock is missing or out of date (run lv install)".to_string());
    }
    let mut root_names: Vec<String> = Vec::new();
    let mut root_deps: BTreeMap<String, String> = BTreeMap::new();
    for (alias, dep) in &manifest.dependencies {
        let resolved =
            resolve_dependency_for_context(dep, &root, lock, &root, compiler_version)?;
        verify_lock_entry_for_dependency(&resolved, lock)?;
        root_deps.insert(alias.clone(), resolved.canonical_name.clone());
        if !root_names.contains(&resolved.canonical_name) {
            root_names.push(resolved.canonical_name.clone());
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = root_names.clone();
    while let Some(name) = stack.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(entry) = lock.entries.get(&name) else {
            return Err("levitas.lock is missing or out of date (run lv install)".to_string());
        };
        for dep in &entry.dependencies {
            stack.push(dep.clone());
        }
        // Validate path-plugin manifests (and registry manifests already in
        // the store) against the lock graph.
        let plugin_manifest_dir = if let Some(_path) = entry.path_text() {
            Some(normalize_source_path(&root, &entry.source)?)
        } else if let Some(checksum) = entry.checksum.as_deref() {
            find_store_plugin(checksum)
        } else {
            None
        };
        if let Some(dir) = plugin_manifest_dir {
            if dir.join(MANIFEST_FILE).is_file() {
                let pman = Manifest::load(&dir)?;
                let Some(info) = pman.plugin() else {
                    return Err(format!(
                        "plugin '{}' {} is not a plugin project",
                        entry.name, entry.version
                    ));
                };
                if info.name != entry.name || info.version != entry.version {
                    return Err("levitas.lock is missing or out of date (run lv install)".to_string());
                }
                check_compiler_compat(info, compiler_version)?;
                let mut names: Vec<String> = Vec::new();
                for (_alias, dep) in &pman.dependencies {
                    let resolved =
                        resolve_dependency_for_context(dep, &dir, lock, &root, compiler_version)?;
                    verify_lock_entry_for_dependency(&resolved, lock)?;
                    if !names.contains(&resolved.canonical_name) {
                        names.push(resolved.canonical_name.clone());
                    }
                }
                names.sort();
                let mut locked = entry.dependencies.clone();
                locked.sort();
                locked.dedup();
                if names != locked {
                    return Err("levitas.lock is missing or out of date (run lv install)".to_string());
                }
            }
        }
    }
    if seen.len() != lock.entries.len()
        || lock.entries.keys().any(|name| !seen.contains(name))
    {
        return Err("levitas.lock is missing or out of date (run lv install)".to_string());
    }
    let _ = root_deps;
    Ok(())
}

pub fn alias_conflicts_own_module(dir: &Path, alias: &str) -> bool {
    if dir.join(format!("{}.lv", alias)).is_file() {
        return true;
    }
    let candidate = dir.join(alias);
    if candidate.is_dir() {
        let mut stack = vec![candidate];
        while let Some(d) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().and_then(|e| e.to_str()) == Some("lv") {
                    return true;
                }
            }
        }
    }
    false
}

/// Find the shared-library artifact for a plugin for the host target.
/// Prefers the canonical plugin-name filename and falls back to any shared
/// library in `prebuilt/<target-triple>/`.
pub fn find_plugin_library(plugin: &ResolvedPlugin) -> Option<PathBuf> {
    let dir = plugin.prebuilt_dir();
    if !dir.is_dir() {
        return None;
    }
    let preferred = dir.join(crate::library_filename(&plugin.name));
    if preferred.is_file() {
        return Some(preferred);
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && crate::is_shared_library_path(p))
        .collect();
    files.sort();
    files.into_iter().next()
}

pub fn list_plugin_libraries(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && crate::is_shared_library_path(p))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

pub fn validate_plugin_manifest_kind(manifest: &Manifest) -> Result<&PluginInfo, String> {
    match &manifest.kind {
        ProjectKind::Plugin(info) => Ok(info),
        ProjectKind::Runnable { .. } => Err("project is not a plugin project".to_string()),
    }
}

pub fn check_plugin_manifest_compat(
    info: &PluginInfo,
    compiler_version: &Version,
) -> Result<(), String> {
    check_compiler_compat(info, compiler_version)
}

pub fn plugin_name_from_manifest(dir: &Path) -> Result<PluginInfo, String> {
    let manifest = Manifest::load(dir)?;
    match manifest.kind {
        ProjectKind::Plugin(info) => Ok(info),
        ProjectKind::Runnable { .. } => Err(format!(
            "{} is not a plugin project",
            dir.display()
        )),
    }
}

/// Validate plugin naming/alias sanity helpers re-exported for tooling.
pub fn validate_dependency_alias(alias: &str) -> bool {
    crate::manifest::is_valid_alias(alias)
}

pub fn validate_plugin_name(name: &str) -> bool {
    is_valid_plugin_name(name)
}

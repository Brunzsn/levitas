//! Dependency resolution for `lv add`/`remove`/`install`/`update`
//! (SPEC §14.2/§14.3).

use crate::context::relative_path_string;
use crate::lock::{LockEntry, Lockfile};
use crate::manifest::{Dependency, DependencySource, Manifest, MANIFEST_FILE};
use crate::registry::{
    fetch_index, install_from_registry, parse_index_document, resolve_registry, IndexDocument,
    IndexVersion, RegistryLocation,
};
use crate::semver::Version;
use crate::store::{normalize_checksum, write_cached_index};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct ResolveOptions {
    pub offline: bool,
    pub locked: bool,
    /// For `lv update [plugin...]`: pin every plugin not listed to its
    /// existing locked version when possible.
    pub update_only: Option<Vec<String>>,
}

struct Requirement {
    requirement: crate::semver::VersionReq,
    imposed_by: String,
}

struct PathPlugin {
    version: Version,
    relative: String,
    dependencies: Vec<String>,
}

pub fn resolve_and_install(
    root: &Path,
    manifest: &Manifest,
    options: &ResolveOptions,
    compiler_version: &Version,
) -> Result<Lockfile, String> {
    let root = crate::canonicalize_clean(root);
    let old_lock = Lockfile::load(&root)?;

    if manifest.dependencies.is_empty() {
        let lock = Lockfile::empty();
        if options.locked && old_lock.as_ref() != Some(&lock) {
            return Err("levitas.lock would be created or changed (--locked)".to_string());
        }
        lock.write(&root)?;
        return Ok(lock);
    }

    let mut index_docs: HashMap<(String, String), IndexDocument> = HashMap::new();
    let mut selected_versions: BTreeMap<String, IndexVersion> = BTreeMap::new();
    let mut selected_locations: BTreeMap<String, RegistryLocation> = BTreeMap::new();
    let mut selected_deps: BTreeMap<String, Vec<crate::registry::IndexDependency>> = BTreeMap::new();
    let mut path_plugins: BTreeMap<String, PathPlugin> = BTreeMap::new();
    let mut plugin_sources: BTreeMap<String, PluginSourceRef> = BTreeMap::new();

    for _round in 0..128 {
        let mut requirements: BTreeMap<String, Vec<Requirement>> = BTreeMap::new();
        let mut registry_locations: BTreeMap<String, RegistryLocation> = BTreeMap::new();
        let mut traversed_paths: HashSet<String> = HashSet::new();
        let mut traversed_registry_deps: HashSet<String> = HashSet::new();
        // Recompute path plugin set deterministically each round.
        path_plugins.clear();
        plugin_sources.clear();

        fn visit_dep(
            dep: &Dependency,
            declaring_dir: &Path,
            imposed_by: &str,
            project_root: &Path,
            compiler_version: &Version,
            index_docs: &mut HashMap<(String, String), IndexDocument>,
            selected_deps: &BTreeMap<String, Vec<crate::registry::IndexDependency>>,
            requirements: &mut BTreeMap<String, Vec<Requirement>>,
            registry_locations: &mut BTreeMap<String, RegistryLocation>,
            path_plugins: &mut BTreeMap<String, PathPlugin>,
            plugin_sources: &mut BTreeMap<String, PluginSourceRef>,
            traversed_paths: &mut HashSet<String>,
            traversed_registry_deps: &mut HashSet<String>,
            options: &ResolveOptions,
        ) -> Result<(), String> {
            match &dep.source {
                DependencySource::Path { path, requirement } => {
                    let dir = declaring_dir.join(path);
                    let dir = crate::canonicalize_clean(&dir);
                    if !dir.join(MANIFEST_FILE).is_file() {
                        return Err(format!(
                            "dependency '{}' path '{}' is not a plugin project",
                            dep.alias, path
                        ));
                    }
                    let plugin_manifest = Manifest::load(&dir)?;
                    let Some(info) = plugin_manifest.plugin() else {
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
                    if !info.levitas.matches(compiler_version) {
                        return Err(format!(
                            "plugin '{}' requires levitas {}, current lv is {}",
                            info.name, info.levitas, compiler_version
                        ));
                    }
                    match plugin_sources.get(&info.name) {
                        Some(PluginSourceRef::Path(existing)) if existing == &dir => {}
                        Some(_) => {
                            return Err(format!(
                                "version conflict for plugin '{}': resolved from multiple sources",
                                info.name
                            ));
                        }
                        None => {
                            plugin_sources.insert(
                                info.name.clone(),
                                PluginSourceRef::Path(dir.clone()),
                            );
                        }
                    }
                    let relative = relative_path_string(project_root, &dir);
                    let mut dep_names: Vec<String> = Vec::new();
                    for d in plugin_manifest.dependencies.values() {
                        dep_names.push(canonical_dep_name(d, &dir)?);
                    }
                    dep_names.sort();
                    dep_names.dedup();
                    path_plugins.insert(
                        info.name.clone(),
                        PathPlugin {
                            version: info.version.clone(),
                            relative,
                            dependencies: dep_names,
                        },
                    );
                    if traversed_paths.insert(info.name.clone()) {
                        for sub in plugin_manifest.dependencies.values() {
                            visit_dep(
                                sub,
                                &dir,
                                &info.name,
                                project_root,
                                compiler_version,
                                index_docs,
                                selected_deps,
                                requirements,
                                registry_locations,
                                path_plugins,
                                plugin_sources,
                                traversed_paths,
                                traversed_registry_deps,
                                options,
                            )?;
                        }
                    }
                    Ok(())
                }
                DependencySource::Registry { plugin, requirement, registry } => {
                    let location = resolve_registry(registry.as_deref())?;
                    match plugin_sources.get(plugin) {
                        Some(PluginSourceRef::Path(_)) => {
                            return Err(format!(
                                "version conflict for plugin '{}': resolved from both a path and a registry",
                                plugin
                            ));
                        }
                        Some(PluginSourceRef::Registry(loc)) if loc != &location.spec => {
                            return Err(format!(
                                "version conflict for plugin '{}': resolved from two different registries '{}' and '{}'",
                                plugin, loc, location.spec
                            ));
                        }
                        _ => {}
                    }
                    plugin_sources.insert(
                        plugin.clone(),
                        PluginSourceRef::Registry(location.spec.clone()),
                    );
                    registry_locations.insert(plugin.clone(), location.clone());
                    requirements
                        .entry(plugin.clone())
                        .or_default()
                        .push(Requirement {
                            requirement: requirement.clone(),
                            imposed_by: imposed_by.to_string(),
                        });
                    // Include dependencies of selected (possibly transitive)
                    // versions so their constraints participate in this round.
                    let mut pending: Vec<String> = vec![plugin.clone()];
                    let mut expanded: HashSet<String> = HashSet::new();
                    while let Some(current) = pending.pop() {
                        if !expanded.insert(current.clone()) {
                            continue;
                        }
                        let Some(selected_list) = selected_deps.get(&current) else {
                            continue;
                        };
                        for sub in selected_list {
                            let sub_location = resolve_registry(sub.registry.as_deref())?;
                            match plugin_sources.get(&sub.plugin) {
                                Some(PluginSourceRef::Path(_)) => {
                                    return Err(format!(
                                        "version conflict for plugin '{}': resolved from both a path and a registry",
                                        sub.plugin
                                    ));
                                }
                                Some(PluginSourceRef::Registry(loc))
                                    if loc != &sub_location.spec =>
                                {
                                    return Err(format!(
                                        "version conflict for plugin '{}': resolved from two different registries '{}' and '{}'",
                                        sub.plugin, loc, sub_location.spec
                                    ));
                                }
                                _ => {}
                            }
                            plugin_sources.insert(
                                sub.plugin.clone(),
                                PluginSourceRef::Registry(sub_location.spec.clone()),
                            );
                            registry_locations
                                .entry(sub.plugin.clone())
                                .or_insert_with(|| sub_location.clone());
                            requirements
                                .entry(sub.plugin.clone())
                                .or_default()
                                .push(Requirement {
                                    requirement: sub.requirement.clone(),
                                    imposed_by: current.clone(),
                                });
                            pending.push(sub.plugin.clone());
                        }
                    }
                    Ok(())
                }
            }
        }

        for dep in manifest.dependencies.values() {
            visit_dep(
                dep,
                &root,
                "project",
                &root,
                compiler_version,
                &mut index_docs,
                &selected_deps,
                &mut requirements,
                &mut registry_locations,
                &mut path_plugins,
                &mut plugin_sources,
                &mut traversed_paths,
                &mut traversed_registry_deps,
                options,
            )?;
        }

        // Also mark transitive registry requirements as needed for lookup even
        // if not present in registry_locations yet.
        for name in requirements.keys() {
            if !registry_locations.contains_key(name) {
                let location = resolve_registry(None)?;
                registry_locations.insert(name.clone(), location);
            }
        }

        let mut changed = false;
        let mut new_selected: BTreeMap<String, IndexVersion> = BTreeMap::new();
        let mut new_deps: BTreeMap<String, Vec<crate::registry::IndexDependency>> = BTreeMap::new();
        for (name, reqs) in &requirements {
            let location = registry_locations
                .get(name)
                .cloned()
                .unwrap_or(resolve_registry(None)?);
            let doc_key = (location.spec.clone(), name.clone());
            if !index_docs.contains_key(&doc_key) {
                let bytes = fetch_index(&location, name, options.offline)?;
                let _ = write_cached_index(&location.spec, name, &bytes);
                let doc = parse_index_document(&bytes, name)?;
                index_docs.insert(doc_key.clone(), doc);
            }
            let doc = &index_docs[&doc_key];
            let pinned = pinned_version(name, &old_lock, options);
            let mut candidates: Vec<&IndexVersion> = doc
                .versions
                .iter()
                .filter(|v| v.name == *name)
                .filter(|v| {
                    if v.yanked {
                        if let Some(pinned) = &pinned {
                            if &v.version != pinned {
                                return false;
                            }
                        } else {
                            return false;
                        }
                    }
                    if !v.levitas.matches(compiler_version) {
                        return false;
                    }
                    reqs.iter().all(|r| r.requirement.matches(&v.version))
                })
                .collect();
            if let Some(pinned) = &pinned {
                if let Some(idx) = candidates.iter().position(|v| &v.version == pinned) {
                    let chosen = candidates[idx].clone();
                    candidates.clear();
                    new_selected.insert(name.clone(), chosen.clone());
                    new_deps.insert(name.clone(), chosen.dependencies.clone());
                    continue;
                }
            }
            if candidates.is_empty() {
                let mut details: Vec<String> = reqs
                    .iter()
                    .map(|r| format!("'{}' requires '{}'", r.imposed_by, r.requirement))
                    .collect();
                let req_matching: Vec<&IndexVersion> = doc
                    .versions
                    .iter()
                    .filter(|v| v.name == *name && reqs.iter().all(|r| r.requirement.matches(&v.version)))
                    .collect();
                if !req_matching.is_empty() {
                    if req_matching.iter().all(|v| v.yanked) {
                        details.push("all matching versions are yanked".to_string());
                    } else if req_matching
                        .iter()
                        .all(|v| !v.levitas.matches(compiler_version))
                    {
                        details.push(format!(
                            "no matching version supports levitas {}",
                            compiler_version
                        ));
                    }
                }
                return Err(format!(
                    "version conflict for plugin '{}': no version satisfies all requirements ({})",
                    name,
                    details.join("; ")
                ));
            }
            candidates.sort_by(|a, b| a.version.cmp(&b.version));
            let chosen = (*candidates.last().unwrap()).clone();
            new_deps.insert(name.clone(), chosen.dependencies.clone());
            new_selected.insert(name.clone(), chosen);
        }

        // Compare with previous selection.
        if new_selected.len() != selected_versions.len() {
            changed = true;
        }
        for (name, ver) in &new_selected {
            match selected_versions.get(name) {
                Some(old)
                    if old.version == ver.version && old.checksum == ver.checksum =>
                {
                    let old_d = selected_deps.get(name);
                    let new_d = new_deps.get(name);
                    if old_d != new_d {
                        changed = true;
                    }
                }
                _ => changed = true,
            }
        }
        selected_versions = new_selected;
        selected_locations = registry_locations;
        selected_deps = new_deps;
        if !changed {
            break;
        }
    }

    // Ensure no plugin name is both path and registry after convergence.
    for (name, source) in &plugin_sources {
        let in_registry = selected_versions.contains_key(name);
        let in_path = path_plugins.contains_key(name);
        match (source, in_registry, in_path) {
            (PluginSourceRef::Path(_), true, _) | (PluginSourceRef::Path(_), _, false) => {
                return Err(format!(
                    "version conflict for plugin '{}': resolved from multiple sources",
                    name
                ));
            }
            (PluginSourceRef::Registry(_), _, true) => {
                return Err(format!(
                    "version conflict for plugin '{}': resolved from both a path and a registry",
                    name
                ));
            }
            _ => {}
        }
    }

    // Install/fetch registry plugins and build lock entries.
    let mut entries: Vec<LockEntry> = Vec::new();
    for (name, plugin) in &path_plugins {
        entries.push(LockEntry {
            name: name.clone(),
            version: plugin.version.clone(),
            source: format!("path+{}", plugin.relative),
            checksum: None,
            dependencies: plugin.dependencies.clone(),
        });
    }
    for (name, version) in &selected_versions {
        let location = selected_locations
            .get(name)
            .cloned()
            .unwrap_or(resolve_registry(None)?);
        let checksum = normalize_checksum(&version.checksum);
        let full_checksum = format!("sha256:{}", checksum);
        let _ = install_from_registry(&location, version, options.offline)?;
        let mut deps: Vec<String> = version.dependencies.iter().map(|d| d.plugin.clone()).collect();
        deps.sort();
        deps.dedup();
        entries.push(LockEntry {
            name: name.clone(),
            version: version.version.clone(),
            source: location.lock_source(),
            checksum: Some(full_checksum),
            dependencies: deps,
        });
    }

    let lock = Lockfile::new(entries);
    if options.locked && old_lock.as_ref() != Some(&lock) {
        return Err("levitas.lock would be created or changed (--locked)".to_string());
    }
    lock.write(&root)?;
    Ok(lock)
}

enum PluginSourceRef {
    Path(PathBuf),
    Registry(String),
}

fn pinned_version(
    name: &str,
    old_lock: &Option<Lockfile>,
    options: &ResolveOptions,
) -> Option<Version> {
    let targets = options.update_only.as_ref()?;
    if targets.iter().any(|t| t == name) {
        return None;
    }
    let lock = old_lock.as_ref()?;
    let entry = lock.entries.get(name)?;
    if !entry.is_registry() {
        return None;
    }
    Some(entry.version.clone())
}

fn canonical_dep_name(dep: &Dependency, declaring_dir: &Path) -> Result<String, String> {
    match &dep.source {
        DependencySource::Registry { plugin, .. } => Ok(plugin.clone()),
        DependencySource::Path { path, .. } => {
            let dir = declaring_dir.join(path);
            let manifest = Manifest::load(&dir)?;
            manifest
                .plugin()
                .map(|p| p.name.clone())
                .ok_or_else(|| format!("dependency '{}' at '{}' is not a plugin project", dep.alias, path))
        }
    }
}

pub fn resolve_for_install_locked(
    _root: &Path,
    lock: &Lockfile,
    offline: bool,
) -> Result<(), String> {
    // Materialize every registry plugin recorded in a valid lock without
    // re-resolving versions.
    for entry in lock.entries.values() {
        if let Some(url) = entry.registry_url() {
            let location = resolve_registry_for_url(url)?;
            let checksum = entry
                .checksum
                .as_deref()
                .ok_or_else(|| format!("lockfile entry '{}' is missing checksum", entry.name))?;
            if crate::store::find_store_plugin(checksum).is_some() {
                continue;
            }
            let mut version = IndexVersion {
                name: entry.name.clone(),
                version: entry.version.clone(),
                dependencies: entry
                    .dependencies
                    .iter()
                    .map(|d| crate::registry::IndexDependency {
                        plugin: d.clone(),
                        requirement: crate::semver::VersionReq::parse(">=0.0.0").unwrap(),
                        registry: None,
                    })
                    .collect(),
                levitas: crate::semver::VersionReq::parse(">=0.0.0").unwrap(),
                checksum: format!("sha256:{}", normalize_checksum(checksum)),
                targets: Vec::new(),
                yanked: false,
                tarball: None,
            };
            // Try downloading using the lock's exact tarball URL/checksum.
            let bytes = if let Some(cached) = crate::store::read_cached_tarball(&version.checksum) {
                cached
            } else if offline {
                return Err(format!(
                    "plugin '{}' {} is not installed (run lv install)",
                    entry.name, entry.version
                ));
            } else {
                // Only index metadata knows the tarball location; fetch the
                // index for this exact version if available.
                let index_bytes = fetch_index(&location, &entry.name, false)?;
                let doc = parse_index_document(&index_bytes, &entry.name)?;
                let Some(found) = doc.versions.into_iter().find(|v| v.version == entry.version) else {
                    return Err(format!(
                        "plugin '{}' {} was not found in registry '{}'",
                        entry.name, entry.version, location.spec
                    ));
                };
                if normalize_checksum(&found.checksum) != normalize_checksum(checksum) {
                    return Err("checksum mismatch between lockfile and registry index".to_string());
                }
                version = found;
                crate::registry::fetch_tarball(&location, &version, false)?
            };
            let dir = crate::store::install_tarball(&bytes, &version.checksum)?;
            let _ = crate::store::write_cached_tarball(&version.checksum, &bytes);
            let _ = dir;
        }
    }
    Ok(())
}

fn resolve_registry_for_url(url: &str) -> Result<RegistryLocation, String> {
    if url.starts_with("https://") || url.starts_with("http://") {
        return Ok(RegistryLocation {
            spec: url.to_string(),
            kind: crate::registry::RegistryKind::Http(url.to_string()),
        });
    }
    let path = PathBuf::from(url);
    let canonical = crate::canonicalize_clean(&path);
    Ok(RegistryLocation::local(canonical))
}

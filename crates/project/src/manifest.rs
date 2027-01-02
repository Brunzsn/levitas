//! `levitas.toml` project/plugin manifest parsing and validation (SPEC §14.1).

use crate::semver::{Version, VersionReq};
use crate::toml::{self, TomlTable, TomlValue};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const MANIFEST_FILE: &str = "levitas.toml";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginInfo {
    pub name: String,
    pub version: Version,
    pub levitas: VersionReq,
    /// Explicit `[plugin] root`, if present; default is `<name>.lv`.
    pub root: Option<String>,
    pub description: Option<String>,
    pub license: Option<String>,
}

impl PluginInfo {
    pub fn root_file(&self) -> String {
        self.root
            .clone()
            .unwrap_or_else(|| format!("{}.lv", self.name))
    }

    /// Root module path components (validated public module path, no `_`).
    pub fn root_module_path(&self) -> Result<Vec<String>, String> {
        let file = self.root_file();
        let rel = file.strip_suffix(".lv").unwrap_or(&file);
        let segments: Vec<String> = rel.split('/').map(|s| s.to_string()).collect();
        for seg in &segments {
            if !is_module_segment(seg) || seg.starts_with('_') {
                return Err(format!(
                    "invalid plugin root module '{}': root must be a public module path",
                    file
                ));
            }
        }
        Ok(segments)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectKind {
    Runnable { entry: String },
    Plugin(PluginInfo),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencySource {
    Registry {
        /// Canonical plugin name (may differ from the local alias).
        plugin: String,
        requirement: VersionReq,
        registry: Option<String>,
    },
    Path {
        /// Path as written in the manifest (relative to the manifest dir).
        path: String,
        requirement: Option<VersionReq>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub alias: String,
    pub source: DependencySource,
}

impl Dependency {
    /// Canonical plugin name when it is known syntactically (registry deps).
    pub fn registry_plugin_name(&self) -> Option<&str> {
        match &self.source {
            DependencySource::Registry { plugin, .. } => Some(plugin),
            DependencySource::Path { .. } => None,
        }
    }

    pub fn requirement(&self) -> Option<&VersionReq> {
        match &self.source {
            DependencySource::Registry { requirement, .. } => Some(requirement),
            DependencySource::Path { requirement, .. } => requirement.as_ref(),
        }
    }

    pub fn path(&self) -> Option<&str> {
        match &self.source {
            DependencySource::Path { path, .. } => Some(path),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub dir: PathBuf,
    pub path: PathBuf,
    pub kind: ProjectKind,
    /// Whether an `[app]` table was present (used when rewriting manifests).
    pub app_table_present: bool,
    pub dependencies: BTreeMap<String, Dependency>,
}

impl Manifest {
    pub fn plugin(&self) -> Option<&PluginInfo> {
        match &self.kind {
            ProjectKind::Plugin(info) => Some(info),
            _ => None,
        }
    }

    pub fn is_plugin(&self) -> bool {
        matches!(self.kind, ProjectKind::Plugin(_))
    }

    pub fn entry_file(&self) -> String {
        match &self.kind {
            ProjectKind::Runnable { entry } => entry.clone(),
            ProjectKind::Plugin(info) => info.root_file(),
        }
    }

    pub fn parse(dir: &Path, text: &str) -> Result<Manifest, String> {
        let path = dir.join(MANIFEST_FILE);
        let root = toml::parse(text).map_err(|e| format!("{}: malformed manifest: {}", path.display(), e))?;

        for key in root.entries.keys() {
            if key == "app" || key == "plugin" || key == "dependencies" || key == "lint" || key == "tooling" || key == "registries" {
                continue;
            }
            // Unknown top-level tables are tooling configuration; scalar or
            // unknown keys at top level are rejected to catch misspellings.
            if let Some(TomlValue::Table(_)) = root.entries.get(key) {
                continue;
            }
            return Err(format!("{}: unknown key '{}' at top level", path.display(), key));
        }

        let plugin_table = match root.get("plugin") {
            Some(TomlValue::Table(t)) => Some(t),
            Some(_) => return Err(format!("{}: [plugin] must be a table", path.display())),
            None => None,
        };
        let app_table_present = root.get("app").is_some();
        let app_table = match root.get("app") {
            Some(TomlValue::Table(t)) => Some(t),
            Some(_) => return Err(format!("{}: [app] must be a table", path.display())),
            None => None,
        };

        let kind = if let Some(plugin) = plugin_table {
            ProjectKind::Plugin(parse_plugin_table(plugin, &path)?)
        } else {
            let mut entry = "main.lv".to_string();
            if let Some(app) = app_table {
                for (key, value) in &app.entries {
                    match key.as_str() {
                        "entry" => {
                            let Some(s) = value.as_str() else {
                                return Err(format!("{}: [app] entry must be a string", path.display()));
                            };
                            if s.is_empty() {
                                return Err(format!("{}: [app] entry must not be empty", path.display()));
                            }
                            entry = s.to_string();
                        }
                        other => {
                            return Err(format!("{}: unknown key '{}' in [app]", path.display(), other));
                        }
                    }
                }
            }
            ProjectKind::Runnable { entry }
        };

        let mut dependencies = BTreeMap::new();
        if let Some(deps_value) = root.get("dependencies") {
            let Some(deps_table) = deps_value.as_table() else {
                return Err(format!("{}: [dependencies] must be a table", path.display()));
            };
            for (alias, value) in &deps_table.entries {
                if !is_valid_alias(alias) {
                    return Err(format!("{}: invalid dependency alias '{}'", path.display(), alias));
                }
                let source = parse_dependency_value(alias, value, &path)?;
                dependencies.insert(
                    alias.clone(),
                    Dependency { alias: alias.clone(), source },
                );
            }
        }

        Ok(Manifest { dir: dir.to_path_buf(), path, kind, app_table_present, dependencies })
    }

    pub fn load(dir: &Path) -> Result<Manifest, String> {
        let path = dir.join(MANIFEST_FILE);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read manifest '{}': {}", path.display(), e))?;
        Manifest::parse(dir, &text)
    }

    /// Find the nearest ancestor directory containing `levitas.toml`.
    pub fn find_upward(start: &Path) -> Option<PathBuf> {
        let mut dir = Some(start);
        while let Some(d) = dir {
            if d.join(MANIFEST_FILE).is_file() {
                return Some(d.to_path_buf());
            }
            dir = d.parent();
        }
        None
    }

    /// Canonical deterministic TOML serialization (used by `lv add`/`lv remove`).
    pub fn to_toml(&self) -> String {
        let mut out = String::new();
        match &self.kind {
            ProjectKind::Plugin(info) => {
                out.push_str("[plugin]\n");
                out.push_str(&format!("name = {}\n", toml::quote_string(&info.name)));
                out.push_str(&format!("version = {}\n", toml::quote_string(&info.version.to_string())));
                out.push_str(&format!("levitas = {}\n", toml::quote_string(info.levitas.raw())));
                if let Some(root) = &info.root {
                    out.push_str(&format!("root = {}\n", toml::quote_string(root)));
                }
                if let Some(desc) = &info.description {
                    out.push_str(&format!("description = {}\n", toml::quote_string(desc)));
                }
                if let Some(license) = &info.license {
                    out.push_str(&format!("license = {}\n", toml::quote_string(license)));
                }
            }
            ProjectKind::Runnable { entry } => {
                if self.app_table_present || entry != "main.lv" {
                    out.push_str("[app]\n");
                    out.push_str(&format!("entry = {}\n", toml::quote_string(entry)));
                }
            }
        }
        if !self.dependencies.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("[dependencies]\n");
            for (alias, dep) in &self.dependencies {
                match &dep.source {
                    DependencySource::Registry { plugin, requirement, registry } => {
                        if plugin == alias && registry.is_none() {
                            out.push_str(&format!(
                                "{} = {}\n",
                                alias,
                                toml::quote_string(requirement.raw())
                            ));
                        } else {
                            let mut fields = Vec::new();
                            if plugin != alias {
                                fields.push(format!("plugin = {}", toml::quote_string(plugin)));
                            }
                            fields.push(format!("version = {}", toml::quote_string(requirement.raw())));
                            if let Some(reg) = registry {
                                fields.push(format!("registry = {}", toml::quote_string(reg)));
                            }
                            out.push_str(&format!("{} = {{ {} }}\n", alias, fields.join(", ")));
                        }
                    }
                    DependencySource::Path { path, requirement } => {
                        let mut fields = vec![format!("path = {}", toml::quote_string(path))];
                        if let Some(req) = requirement {
                            fields.push(format!("version = {}", toml::quote_string(req.raw())));
                        }
                        out.push_str(&format!("{} = {{ {} }}\n", alias, fields.join(", ")));
                    }
                }
            }
        }
        out
    }

    pub fn write(&self) -> Result<(), String> {
        std::fs::write(&self.path, self.to_toml())
            .map_err(|e| format!("cannot write manifest '{}': {}", self.path.display(), e))
    }
}

fn parse_plugin_table(table: &TomlTable, path: &Path) -> Result<PluginInfo, String> {
    let mut name: Option<String> = None;
    let mut version: Option<Version> = None;
    let mut levitas: Option<VersionReq> = None;
    let mut root: Option<String> = None;
    let mut description: Option<String> = None;
    let mut license: Option<String> = None;
    for (key, value) in &table.entries {
        match key.as_str() {
            "name" => {
                let Some(s) = value.as_str() else {
                    return Err(format!("{}: [plugin] name must be a string", path.display()));
                };
                if !is_valid_plugin_name(s) {
                    return Err(format!("{}: invalid plugin name '{}'", path.display(), s));
                }
                name = Some(s.to_string());
            }
            "version" => {
                let Some(s) = value.as_str() else {
                    return Err(format!("{}: [plugin] version must be a string", path.display()));
                };
                version = Some(Version::parse(s).map_err(|e| format!("{}: {}", path.display(), e))?);
            }
            "levitas" => {
                let Some(s) = value.as_str() else {
                    return Err(format!("{}: [plugin] levitas must be a string", path.display()));
                };
                levitas = Some(VersionReq::parse(s).map_err(|e| format!("{}: {}", path.display(), e))?);
            }
            "root" => {
                let Some(s) = value.as_str() else {
                    return Err(format!("{}: [plugin] root must be a string", path.display()));
                };
                if s.is_empty() || s.contains('\\') || s.starts_with('/') {
                    return Err(format!("{}: invalid plugin root module '{}'", path.display(), s));
                }
                root = Some(s.to_string());
            }
            "description" => {
                let Some(s) = value.as_str() else {
                    return Err(format!("{}: [plugin] description must be a string", path.display()));
                };
                description = Some(s.to_string());
            }
            "license" => {
                let Some(s) = value.as_str() else {
                    return Err(format!("{}: [plugin] license must be a string", path.display()));
                };
                license = Some(s.to_string());
            }
            other => {
                return Err(format!("{}: unknown key '{}' in [plugin]", path.display(), other));
            }
        }
    }
    let name = name.ok_or_else(|| format!("{}: [plugin] is missing required key 'name'", path.display()))?;
    let version = version.ok_or_else(|| format!("{}: [plugin] is missing required key 'version'", path.display()))?;
    let levitas = levitas.ok_or_else(|| format!("{}: [plugin] is missing required key 'levitas'", path.display()))?;
    let info = PluginInfo { name, version, levitas, root, description, license };
    // Validate root module path eagerly for plugin manifests.
    info.root_module_path().map_err(|e| format!("{}: {}", path.display(), e))?;
    Ok(info)
}

fn parse_dependency_value(alias: &str, value: &TomlValue, path: &Path) -> Result<DependencySource, String> {
    match value {
        TomlValue::String(req) => {
            let requirement = VersionReq::parse(req)
                .map_err(|e| format!("{}: dependency '{}': {}", path.display(), alias, e))?;
            Ok(DependencySource::Registry {
                plugin: alias.to_string(),
                requirement,
                registry: None,
            })
        }
        TomlValue::Table(table) => {
            let mut version: Option<&str> = None;
            let mut plugin: Option<&str> = None;
            let mut registry: Option<&str> = None;
            let mut dep_path: Option<&str> = None;
            for (key, val) in &table.entries {
                match key.as_str() {
                    "version" => {
                        let Some(s) = val.as_str() else {
                            return Err(format!("{}: dependency '{}' version must be a string", path.display(), alias));
                        };
                        version = Some(s);
                    }
                    "plugin" => {
                        let Some(s) = val.as_str() else {
                            return Err(format!("{}: dependency '{}' plugin must be a string", path.display(), alias));
                        };
                        plugin = Some(s);
                    }
                    "registry" => {
                        let Some(s) = val.as_str() else {
                            return Err(format!("{}: dependency '{}' registry must be a string", path.display(), alias));
                        };
                        registry = Some(s);
                    }
                    "path" => {
                        let Some(s) = val.as_str() else {
                            return Err(format!("{}: dependency '{}' path must be a string", path.display(), alias));
                        };
                        dep_path = Some(s);
                    }
                    other => {
                        return Err(format!(
                            "{}: unknown key '{}' for dependency '{}'",
                            path.display(),
                            other,
                            alias
                        ));
                    }
                }
            }
            if let Some(p) = dep_path {
                if plugin.is_some() || registry.is_some() {
                    return Err(format!(
                        "{}: path dependency '{}' cannot also specify plugin or registry",
                        path.display(),
                        alias
                    ));
                }
                if p.is_empty() {
                    return Err(format!("{}: path dependency '{}' has empty path", path.display(), alias));
                }
                let requirement = match version {
                    Some(v) => Some(
                        VersionReq::parse(v)
                            .map_err(|e| format!("{}: dependency '{}': {}", path.display(), alias, e))?,
                    ),
                    None => None,
                };
                Ok(DependencySource::Path { path: p.to_string(), requirement })
            } else {
                let Some(v) = version else {
                    return Err(format!(
                        "{}: dependency '{}' must specify a version or path",
                        path.display(),
                        alias
                    ));
                };
                let requirement = VersionReq::parse(v)
                    .map_err(|e| format!("{}: dependency '{}': {}", path.display(), alias, e))?;
                let plugin_name = plugin.unwrap_or(alias);
                if !is_valid_plugin_name(plugin_name) {
                    return Err(format!("{}: invalid plugin name '{}'", path.display(), plugin_name));
                }
                if let Some(reg) = registry {
                    if reg.is_empty() {
                        return Err(format!("{}: dependency '{}' has empty registry name", path.display(), alias));
                    }
                }
                Ok(DependencySource::Registry {
                    plugin: plugin_name.to_string(),
                    requirement,
                    registry: registry.map(str::to_string),
                })
            }
        }
        _ => Err(format!(
            "{}: dependency '{}' must be a version string or table",
            path.display(),
            alias
        )),
    }
}

pub fn is_valid_plugin_name(name: &str) -> bool {
    if name.is_empty() || name == "std" || is_keyword(name) {
        return false;
    }
    let bytes = name.as_bytes();
    if !(bytes[0].is_ascii_lowercase()) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

pub fn is_valid_alias(alias: &str) -> bool {
    if alias.is_empty() || alias == "std" || is_keyword(alias) || alias.starts_with('_') {
        return false;
    }
    let mut chars = alias.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn is_module_segment(seg: &str) -> bool {
    !seg.is_empty()
        && {
            let mut chars = seg.chars();
            matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
}

pub fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "import"
            | "from"
            | "as"
            | "export"
            | "function"
            | "async"
            | "await"
            | "if"
            | "else"
            | "while"
            | "for"
            | "in"
            | "return"
            | "break"
            | "continue"
            | "true"
            | "false"
            | "none"
            | "and"
            | "or"
            | "not"
            | "record"
            | "try"
            | "catch"
            | "finally"
            | "throw"
            | "enum"
            | "match"
            | "elif"
            | "is"
    )
}

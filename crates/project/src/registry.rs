//! Registry configuration, local-directory registry transport, index
//! parsing, and publishing/yanking (SPEC §14.4).
//!
//! Network HTTP transport and registry server behavior are under
//! construction; commands that need an HTTP registry return an explicit
//! under-construction error.

use crate::archive::sha256_hex;
use crate::json::{self, JsonValue};
use crate::manifest::is_valid_plugin_name;
use crate::semver::{Version, VersionReq};
use crate::store::{
    install_tarball, read_cached_index, read_cached_tarball, write_cached_index,
    write_cached_tarball,
};
use crate::toml::{self, TomlTable, TomlValue};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const DEFAULT_REGISTRY_URL: &str = "https://plugins.levitas.dev";
pub const UNDER_CONSTRUCTION: &str = "HTTP registry access and registry servers are under construction";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryKind {
    Local(PathBuf),
    Http(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryLocation {
    /// Registry identifier used in lockfile source strings.
    pub spec: String,
    pub kind: RegistryKind,
}

impl RegistryLocation {
    pub fn local(location: PathBuf) -> Self {
        let spec = location.display().to_string();
        RegistryLocation { spec, kind: RegistryKind::Local(location) }
    }

    pub fn default_url() -> Self {
        RegistryLocation {
            spec: DEFAULT_REGISTRY_URL.to_string(),
            kind: RegistryKind::Http(DEFAULT_REGISTRY_URL.to_string()),
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self.kind, RegistryKind::Local(_))
    }

    pub fn lock_source(&self) -> String {
        format!("registry+{}", self.spec)
    }
}

fn config_path() -> PathBuf {
    crate::store::levitas_home().join("config.toml")
}

fn config_registries() -> Result<(BTreeMap<String, String>, PathBuf), String> {
    let mut path = config_path();
    if !path.is_file() && crate::store::levitas_home().join("config").is_file() {
        path = crate::store::levitas_home().join("config");
    }
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    if !path.is_file() {
        return Ok((BTreeMap::new(), dir));
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read user configuration '{}': {}", path.display(), e))?;
    let root = toml::parse(&text)
        .map_err(|e| format!("malformed user configuration '{}': {}", path.display(), e))?;
    let mut out = BTreeMap::new();
    if let Some(TomlValue::Table(table)) = root.get("registries") {
        for (name, value) in &table.entries {
            if let Some(s) = value.as_str() {
                out.insert(name.clone(), s.to_string());
            } else if let Some(entry_table) = value.as_table() {
                if let Some(s) = entry_table
                    .get("url")
                    .or_else(|| entry_table.get("path"))
                    .or_else(|| entry_table.get("location"))
                    .and_then(TomlValue::as_str)
                {
                    out.insert(name.clone(), s.to_string());
                } else {
                    return Err(format!(
                        "registry '{}' in user configuration must be a string, url, or path",
                        name
                    ));
                }
            } else {
                return Err(format!("registry '{}' in user configuration must be a string", name));
            }
        }
    }
    if let Some(TomlValue::Table(table)) = root.get("registry") {
        for (name, value) in &table.entries {
            let Some(s) = value.as_str() else {
                return Err(format!("registry '{}' in user configuration must be a string", name));
            };
            out.entry(name.clone()).or_insert_with(|| s.to_string());
        }
    }
    if let Some(value) = root.get("default_registry").and_then(|v| v.as_str()) {
        out.entry("default".to_string()).or_insert_with(|| value.to_string());
    }
    Ok((out, dir))
}

fn make_location(raw: &str, base: &Path) -> Result<RegistryLocation, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("empty registry location".to_string());
    }
    if raw.starts_with("https://") || raw.starts_with("http://") {
        return Ok(RegistryLocation { spec: raw.to_string(), kind: RegistryKind::Http(raw.to_string()) });
    }
    let path_text = raw.strip_prefix("file://").unwrap_or(raw);
    let path = PathBuf::from(path_text);
    let path = if path.is_absolute() {
        path
    } else {
        base.join(path)
    };
    let canonical = crate::canonicalize_clean(&if path.is_absolute() { path } else { base.join(path) });
    Ok(RegistryLocation::local(canonical))
}

fn looks_like_path(text: &str) -> bool {
    text.starts_with('.')
        || text.starts_with('/')
        || text.starts_with('\\')
        || text.contains('/')
        || text.contains('\\')
        || (text.len() >= 2 && text.as_bytes()[1] == b':')
}

/// Resolve a registry name (or `None` for the default registry) from user
/// configuration and environment variables. `LEVITAS_REGISTRY` overrides the
/// default URL and `LEVITAS_REGISTRY_<NAME>` selects a named registry.
pub fn resolve_registry(name: Option<&str>) -> Result<RegistryLocation, String> {
    let selected = name.unwrap_or("default");
    let config_base = config_registries()?;
    if selected == "default" {
        if let Ok(raw) = std::env::var("LEVITAS_REGISTRY") {
            if !raw.trim().is_empty() {
                let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                return make_location(&raw, &base);
            }
        }
        if let Some(raw) = config_base.0.get("default") {
            return make_location(raw, &config_base.1);
        }
        if let Ok(raw) = std::env::var("LEVITAS_DEFAULT_REGISTRY") {
            if !raw.trim().is_empty() {
                let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                return make_location(&raw, &base);
            }
        }
        return Ok(RegistryLocation::default_url());
    }
    let upper = selected.to_ascii_uppercase().replace('-', "_");
    for key in [
        format!("LEVITAS_REGISTRY_{}", upper),
        format!("LEVITAS_REGISTRY_{}", selected),
    ] {
        if let Ok(raw) = std::env::var(&key) {
            if !raw.trim().is_empty() {
                let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                return make_location(&raw, &base);
            }
        }
    }
    if let Some(raw) = config_base.0.get(selected) {
        return make_location(raw, &config_base.1);
    }
    if looks_like_path(selected) {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        return make_location(selected, &base);
    }
    Err(format!("unknown registry '{}'", selected))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexDependency {
    pub plugin: String,
    pub requirement: VersionReq,
    pub registry: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexVersion {
    pub name: String,
    pub version: Version,
    pub dependencies: Vec<IndexDependency>,
    pub levitas: VersionReq,
    pub checksum: String,
    pub targets: Vec<String>,
    pub yanked: bool,
    pub tarball: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexDocument {
    pub name: String,
    pub versions: Vec<IndexVersion>,
}

pub fn parse_index_document(bytes: &[u8], expected_name: &str) -> Result<IndexDocument, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "registry index is not UTF-8".to_string())?;
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let value = json::parse(text).map_err(|e| format!("malformed registry index JSON: {}", e))?;
        let value = if value.as_array().is_some() {
            let mut root = BTreeMap::new();
            root.insert("name".to_string(), JsonValue::String(expected_name.to_string()));
            root.insert("versions".to_string(), value);
            JsonValue::Object(root)
        } else {
            value
        };
        parse_json_index(&value, expected_name)
    } else {
        let table = toml::parse(text).map_err(|e| format!("malformed registry index TOML: {}", e))?;
        parse_toml_index(&table, expected_name)
    }
}

fn parse_checksum_value(checksum: &str) -> String {
    let raw = checksum.trim();
    if raw.starts_with("sha256:") {
        raw.to_string()
    } else {
        format!("sha256:{}", raw)
    }
}

fn parse_json_dep(value: &JsonValue) -> Result<IndexDependency, String> {
    let plugin = value
        .get("name")
        .or_else(|| value.get("plugin"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "registry index dependency is missing name".to_string())?
        .to_string();
    if !is_valid_plugin_name(&plugin) {
        return Err(format!("registry index has invalid dependency plugin name '{}'", plugin));
    }
    let req_text = value
        .get("requirement")
        .or_else(|| value.get("version"))
        .or_else(|| value.get("req"))
        .or_else(|| value.get("version_req"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("registry index dependency '{}' is missing requirement", plugin))?;
    let requirement = VersionReq::parse(req_text)?;
    let registry = value.get("registry").and_then(JsonValue::as_str).map(str::to_string);
    Ok(IndexDependency { plugin, requirement, registry })
}

fn parse_json_deps(value: Option<&JsonValue>) -> Result<Vec<IndexDependency>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if let Some(arr) = value.as_array() {
        let mut out = Vec::new();
        for item in arr {
            out.push(parse_json_dep(item)?);
        }
        return Ok(out);
    }
    if let Some(obj) = value.as_object() {
        let mut out = Vec::new();
        for (plugin, val) in obj {
            if let Some(req) = val.as_str() {
                if !is_valid_plugin_name(plugin) {
                    return Err(format!("registry index has invalid dependency plugin name '{}'", plugin));
                }
                out.push(IndexDependency {
                    plugin: plugin.clone(),
                    requirement: VersionReq::parse(req)?,
                    registry: None,
                });
            } else {
                out.push(parse_json_dep(val)?);
            }
        }
        return Ok(out);
    }
    Err("registry index dependencies must be an array or object".to_string())
}

fn parse_json_index(value: &JsonValue, expected_name: &str) -> Result<IndexDocument, String> {
    let root = value
        .as_object()
        .ok_or_else(|| "registry index root must be a JSON object".to_string())?;
    let name = root
        .get("name")
        .and_then(JsonValue::as_str)
        .unwrap_or(expected_name)
        .to_string();
    if name != expected_name {
        return Err(format!(
            "registry index for '{}' declares plugin name '{}'",
            expected_name, name
        ));
    }
    let versions_value = root
        .get("versions")
        .or_else(|| root.get("version"))
        .ok_or_else(|| format!("registry index for '{}' has no versions", name))?;
    let entries: Vec<(Option<&str>, &JsonValue)> = if let Some(array) = versions_value.as_array() {
        array.iter().map(|item| (None, item)).collect()
    } else if let Some(obj) = versions_value.as_object() {
        obj.iter().map(|(k, v)| (Some(k.as_str()), v)).collect()
    } else {
        return Err("registry index versions must be an array or object".to_string());
    };
    let mut versions = Vec::new();
    for (key_version, item) in entries {
        let version_text = item
            .get("version")
            .and_then(JsonValue::as_str)
            .or(key_version)
            .ok_or_else(|| format!("registry index version entry for '{}' is missing version", name))?;
        let version = Version::parse(version_text)?;
        let entry_name = item
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or(&name)
            .to_string();
        let dependencies = parse_json_deps(item.get("dependencies").or_else(|| item.get("deps")))?;
        let levitas_text = item
            .get("levitas")
            .and_then(JsonValue::as_str)
            .unwrap_or(">=0.0.0");
        let levitas = VersionReq::parse(levitas_text)?;
        let checksum_raw = item
            .get("checksum")
            .or_else(|| item.get("sha256"))
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("registry index version {} is missing checksum", version))?;
        let checksum = parse_checksum_value(checksum_raw);
        let targets = item
            .get("targets")
            .or_else(|| item.get("target_triples"))
            .or_else(|| item.get("native_targets"))
            .or_else(|| item.get("supported_targets"))
            .and_then(JsonValue::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let yanked = item.get("yanked").and_then(JsonValue::as_bool).unwrap_or(false);
        let tarball = item.get("tarball").and_then(JsonValue::as_str).map(str::to_string);
        versions.push(IndexVersion {
            name: entry_name,
            version,
            dependencies,
            levitas,
            checksum,
            targets,
            yanked,
            tarball,
        });
    }
    Ok(IndexDocument { name, versions })
}

fn parse_toml_dep(value: &TomlValue) -> Result<IndexDependency, String> {
    let Some(table) = value.as_table() else {
        return Err("registry index dependency entry must be a table".to_string());
    };
    let plugin = table
        .get("name")
        .or_else(|| table.get("plugin"))
        .and_then(TomlValue::as_str)
        .ok_or_else(|| "registry index dependency is missing name".to_string())?
        .to_string();
    if !is_valid_plugin_name(&plugin) {
        return Err(format!("registry index has invalid dependency plugin name '{}'", plugin));
    }
    let req_text = table
        .get("requirement")
        .or_else(|| table.get("version"))
        .or_else(|| table.get("req"))
        .and_then(TomlValue::as_str)
        .ok_or_else(|| format!("registry index dependency '{}' is missing requirement", plugin))?;
    let requirement = VersionReq::parse(req_text)?;
    let registry = table.get("registry").and_then(TomlValue::as_str).map(str::to_string);
    Ok(IndexDependency { plugin, requirement, registry })
}

fn parse_toml_deps(value: Option<&TomlValue>) -> Result<Vec<IndexDependency>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    match value {
        TomlValue::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                out.push(parse_toml_dep(item)?);
            }
            Ok(out)
        }
        TomlValue::Table(table) => {
            let mut out = Vec::new();
            for (plugin, val) in &table.entries {
                match val {
                    TomlValue::String(req) => {
                        if !is_valid_plugin_name(plugin) {
                            return Err(format!("registry index has invalid dependency plugin name '{}'", plugin));
                        }
                        out.push(IndexDependency {
                            plugin: plugin.clone(),
                            requirement: VersionReq::parse(req)?,
                            registry: None,
                        });
                    }
                    _ => out.push(parse_toml_dep(val)?),
                }
            }
            Ok(out)
        }
        _ => Err("registry index dependencies must be an array or table".to_string()),
    }
}

fn parse_toml_version_entry(
    table: &TomlTable,
    root_name: &str,
) -> Result<IndexVersion, String> {
    let version_text = table
        .get("version")
        .and_then(TomlValue::as_str)
        .ok_or_else(|| format!("registry index version entry for '{}' is missing version", root_name))?;
    let version = Version::parse(version_text)?;
    let name = table
        .get("name")
        .and_then(TomlValue::as_str)
        .unwrap_or(root_name)
        .to_string();
    let dependencies = parse_toml_deps(table.get("dependencies").or_else(|| table.get("deps")))?;
    let levitas_text = table
        .get("levitas")
        .and_then(TomlValue::as_str)
        .unwrap_or(">=0.0.0");
    let levitas = VersionReq::parse(levitas_text)?;
    let checksum_raw = table
        .get("checksum")
        .and_then(TomlValue::as_str)
        .ok_or_else(|| format!("registry index version {} is missing checksum", version))?;
    let checksum = parse_checksum_value(checksum_raw);
    let targets = table
        .get("targets")
        .or_else(|| table.get("target_triples"))
        .or_else(|| table.get("native_targets"))
        .or_else(|| table.get("supported_targets"))
        .and_then(TomlValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let yanked = table.get("yanked").and_then(TomlValue::as_bool).unwrap_or(false);
    let tarball = table.get("tarball").and_then(TomlValue::as_str).map(str::to_string);
    Ok(IndexVersion {
        name,
        version,
        dependencies,
        levitas,
        checksum,
        targets,
        yanked,
        tarball,
    })
}

fn parse_toml_index(table: &TomlTable, expected_name: &str) -> Result<IndexDocument, String> {
    let name = table
        .get("name")
        .and_then(TomlValue::as_str)
        .unwrap_or(expected_name)
        .to_string();
    if name != expected_name {
        return Err(format!(
            "registry index for '{}' declares plugin name '{}'",
            expected_name, name
        ));
    }
    let mut versions = Vec::new();
    if let Some(value) = table.get("versions").or_else(|| table.get("version")) {
        match value {
            TomlValue::Array(items) => {
                for item in items {
                    let Some(t) = item.as_table() else {
                        return Err("registry index version entry must be a table".to_string());
                    };
                    versions.push(parse_toml_version_entry(t, &name)?);
                }
            }
            TomlValue::Table(t) => {
                versions.push(parse_toml_version_entry(t, &name)?);
            }
            _ => return Err("registry index versions must be an array of tables".to_string()),
        }
    } else {
        return Err(format!("registry index for '{}' has no versions", name));
    }
    Ok(IndexDocument { name, versions })
}

fn local_index_candidates(root: &Path, plugin: &str) -> Vec<PathBuf> {
    let prefix = if plugin.len() >= 2 { &plugin[..2] } else { plugin };
    vec![
        root.join("index").join(format!("{}.json", plugin)),
        root.join("index").join(plugin),
        root.join("index").join(format!("{}.toml", plugin)),
        root.join("index").join(plugin).join("index.json"),
        root.join("index").join(plugin).join("index.toml"),
        root.join("index").join(prefix).join(plugin),
        root.join("index").join(prefix).join(format!("{}.json", plugin)),
        root.join(format!("{}.json", plugin)),
        root.join(format!("{}.toml", plugin)),
    ]
}

pub fn fetch_index(
    location: &RegistryLocation,
    plugin: &str,
    offline: bool,
) -> Result<Vec<u8>, String> {
    if offline {
        if let Some(cached) = read_cached_index(&location.spec, plugin) {
            return Ok(cached);
        }
        return Err(format!(
            "cannot fetch registry index for plugin '{}' while offline (run lv install online first)",
            plugin
        ));
    }
    match &location.kind {
        RegistryKind::Local(root) => {
            for candidate in local_index_candidates(root, plugin) {
                if candidate.is_file() {
                    let bytes = std::fs::read(&candidate)
                        .map_err(|e| format!("cannot read registry index '{}': {}", candidate.display(), e))?;
                    let _ = write_cached_index(&location.spec, plugin, &bytes);
                    return Ok(bytes);
                }
            }
            if let Some(cached) = read_cached_index(&location.spec, plugin) {
                return Ok(cached);
            }
            Err(format!(
                "plugin '{}' was not found in registry '{}'",
                plugin, location.spec
            ))
        }
        RegistryKind::Http(_) => Err(format!(
            "cannot fetch registry index for plugin '{}': {}",
            plugin, UNDER_CONSTRUCTION
        )),
    }
}

fn local_tarball_candidates(root: &Path, version: &IndexVersion) -> Vec<PathBuf> {
    let name = &version.name;
    let ver = version.version.to_string();
    let mut out = Vec::new();
    if let Some(rel) = &version.tarball {
        out.push(root.join(rel));
    }
    let hex = crate::store::normalize_checksum(&version.checksum);
    out.push(root.join("tarballs").join(name).join(format!("{}.tar.gz", ver)));
    out.push(root.join("tarballs").join(name).join(format!("{}-{}.tar.gz", name, ver)));
    out.push(root.join("tarballs").join(format!("{}-{}.tar.gz", name, ver)));
    out.push(root.join("tarballs").join(format!("{}.tar.gz", hex)));
    out.push(root.join(name).join(format!("{}-{}.tar.gz", name, ver)));
    out.push(root.join(name).join(format!("{}.tar.gz", ver)));
    out.push(root.join(format!("{}-{}.tar.gz", name, ver)));
    out.push(root.join(format!("{}.tar.gz", hex)));
    out
}

pub fn fetch_tarball(
    location: &RegistryLocation,
    version: &IndexVersion,
    offline: bool,
) -> Result<Vec<u8>, String> {
    if let Some(bytes) = read_cached_tarball(&version.checksum) {
        return Ok(bytes);
    }
    if offline {
        return Err(format!(
            "plugin '{}' {} is not installed (run lv install)",
            version.name, version.version
        ));
    }
    match &location.kind {
        RegistryKind::Local(root) => {
            for candidate in local_tarball_candidates(root, version) {
                if candidate.is_file() {
                    let bytes = std::fs::read(&candidate)
                        .map_err(|e| format!("cannot read tarball '{}': {}", candidate.display(), e))?;
                    let _ = write_cached_tarball(&version.checksum, &bytes);
                    return Ok(bytes);
                }
            }
            Err(format!(
                "tarball for plugin '{}' {} was not found in registry '{}'",
                version.name, version.version, location.spec
            ))
        }
        RegistryKind::Http(_) => Err(format!(
            "cannot download plugin '{}' {}: {}",
            version.name, version.version, UNDER_CONSTRUCTION
        )),
    }
}

pub fn install_from_registry(
    location: &RegistryLocation,
    version: &IndexVersion,
    offline: bool,
) -> Result<PathBuf, String> {
    let bytes = fetch_tarball(location, version, offline)?;
    let dir = install_tarball(&bytes, &version.checksum)?;
    let _ = write_cached_tarball(&version.checksum, &bytes);
    Ok(dir)
}

fn serialize_index_json(doc: &IndexDocument) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"name\": \"{}\",\n", json::escape(&doc.name)));
    out.push_str("  \"versions\": [\n");
    let mut sorted = doc.versions.clone();
    sorted.sort_by(|a, b| a.version.cmp(&b.version));
    for (i, v) in sorted.iter().enumerate() {
        out.push_str("    {\n");
        out.push_str(&format!("      \"name\": \"{}\",\n", json::escape(&v.name)));
        out.push_str(&format!("      \"version\": \"{}\",\n", v.version));
        out.push_str(&format!("      \"levitas\": \"{}\",\n", json::escape(v.levitas.raw())));
        out.push_str(&format!("      \"checksum\": \"{}\",\n", json::escape(&v.checksum)));
        out.push_str(&format!("      \"yanked\": {},\n", if v.yanked { "true" } else { "false" }));
        out.push_str("      \"targets\": [");
        for (ti, target) in v.targets.iter().enumerate() {
            if ti > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("\"{}\"", json::escape(target)));
        }
        out.push_str("],\n");
        if let Some(tarball) = &v.tarball {
            out.push_str(&format!("      \"tarball\": \"{}\",\n", json::escape(tarball)));
        }
        out.push_str("      \"dependencies\": [");
        for (di, dep) in v.dependencies.iter().enumerate() {
            if di > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "\n        {{\"name\": \"{}\", \"requirement\": \"{}\"{}}}",
                json::escape(&dep.plugin),
                json::escape(dep.requirement.raw()),
                dep.registry
                    .as_ref()
                    .map(|r| format!(", \"registry\": \"{}\"", json::escape(r)))
                    .unwrap_or_default()
            ));
        }
        if !v.dependencies.is_empty() {
            out.push_str("\n      ");
        }
        out.push_str("]\n");
        out.push_str("    }");
        if i + 1 < sorted.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ]\n}\n");
    out
}

fn write_local_index(root: &Path, doc: &IndexDocument) -> Result<(), String> {
    let dir = root.join("index");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create registry index directory '{}': {}", dir.display(), e))?;
    let path = dir.join(format!("{}.json", doc.name));
    std::fs::write(&path, serialize_index_json(doc))
        .map_err(|e| format!("cannot write registry index '{}': {}", path.display(), e))
}

pub fn publish_to_local(
    location: &RegistryLocation,
    doc_entry: IndexVersion,
    tarball: &[u8],
) -> Result<PathBuf, String> {
    let RegistryKind::Local(root) = &location.kind else {
        return Err(format!("cannot publish plugin: {}", UNDER_CONSTRUCTION));
    };
    let actual = format!("sha256:{}", sha256_hex(tarball));
    if crate::store::normalize_checksum(&doc_entry.checksum) != crate::store::normalize_checksum(&actual) {
        return Err("internal error: publish checksum does not match tarball".to_string());
    }
    let mut doc = match parse_index_document(
        &std::fs::read(local_index_candidates(root, &doc_entry.name).into_iter().find(|p| p.is_file()).unwrap_or_else(|| root.join("index").join(format!("{}.json", doc_entry.name))))
            .unwrap_or_default(),
        &doc_entry.name,
    ) {
        Ok(doc) => doc,
        Err(_) => IndexDocument { name: doc_entry.name.clone(), versions: Vec::new() },
    };
    if doc.versions.iter().any(|v| v.version == doc_entry.version) {
        return Err(format!(
            "plugin '{}' version {} is already published (published versions are immutable)",
            doc_entry.name, doc_entry.version
        ));
    }
    let ver_text = doc_entry.version.to_string();
    let tarball_name = format!("{}-{}.tar.gz", doc_entry.name, ver_text);
    let tarballs_dir = root.join("tarballs");
    std::fs::create_dir_all(&tarballs_dir)
        .map_err(|e| format!("cannot create registry tarball directory '{}': {}", tarballs_dir.display(), e))?;
    let artifact_path = tarballs_dir.join(&tarball_name);
    if artifact_path.exists() {
        return Err(format!("registry tarball already exists: '{}'", artifact_path.display()));
    }
    std::fs::write(&artifact_path, tarball)
        .map_err(|e| format!("cannot write registry tarball '{}': {}", artifact_path.display(), e))?;
    let mut entry = doc_entry;
    entry.tarball = Some(format!("tarballs/{}", tarball_name));
    doc.versions.push(entry);
    write_local_index(root, &doc)?;
    Ok(artifact_path)
}

pub fn yank_in_local(
    location: &RegistryLocation,
    name: &str,
    version: &Version,
) -> Result<(), String> {
    let RegistryKind::Local(root) = &location.kind else {
        return Err(format!("cannot yank plugin: {}", UNDER_CONSTRUCTION));
    };
    let candidate = local_index_candidates(root, name)
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| format!("plugin '{}' was not found in registry '{}'", name, location.spec))?;
    let bytes = std::fs::read(&candidate)
        .map_err(|e| format!("cannot read registry index '{}': {}", candidate.display(), e))?;
    let mut doc = parse_index_document(&bytes, name)?;
    let Some(entry) = doc.versions.iter_mut().find(|v| &v.version == version) else {
        return Err(format!(
            "plugin '{}' version {} was not found in registry '{}'",
            name, version, location.spec
        ));
    };
    entry.yanked = true;
    write_local_index(root, &doc)
}

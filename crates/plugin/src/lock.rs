//! `levitas.lock` parsing and deterministic serialization (SPEC §14.3).

use crate::manifest::is_valid_plugin_name;
use crate::semver::Version;
use crate::toml::{self, TomlValue};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const LOCK_FILE: &str = "levitas.lock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockEntry {
    pub name: String,
    pub version: Version,
    /// `registry+URL` or `path+RELATIVE_PATH`.
    pub source: String,
    /// `sha256:<hex>` for registry plugins; omitted for path plugins.
    pub checksum: Option<String>,
    /// Canonical names of direct dependencies.
    pub dependencies: Vec<String>,
}

impl LockEntry {
    pub fn is_registry(&self) -> bool {
        self.source.starts_with("registry+")
    }

    pub fn registry_url(&self) -> Option<&str> {
        self.source.strip_prefix("registry+")
    }

    pub fn path_text(&self) -> Option<&str> {
        self.source.strip_prefix("path+")
    }

    pub fn checksum_hex(&self) -> Option<&str> {
        let raw = self.checksum.as_deref()?;
        raw.strip_prefix("sha256:").or(Some(raw))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lockfile {
    pub version: u32,
    pub entries: BTreeMap<String, LockEntry>,
}

impl Lockfile {
    pub fn new(entries: impl IntoIterator<Item = LockEntry>) -> Self {
        let mut map = BTreeMap::new();
        for entry in entries {
            map.insert(entry.name.clone(), entry);
        }
        Lockfile { version: 1, entries: map }
    }

    pub fn empty() -> Self {
        Lockfile { version: 1, entries: BTreeMap::new() }
    }

    pub fn path(root: &Path) -> PathBuf {
        root.join(LOCK_FILE)
    }

    pub fn exists(root: &Path) -> bool {
        Lockfile::path(root).is_file()
    }

    pub fn load(root: &Path) -> Result<Option<Lockfile>, String> {
        let path = Lockfile::path(root);
        if !path.is_file() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
        let lock = Lockfile::parse(&text)
            .map_err(|e| format!("levitas.lock is missing or out of date (run lv install): {}", e))?;
        Ok(Some(lock))
    }

    pub fn parse(text: &str) -> Result<Lockfile, String> {
        let root = toml::parse(text).map_err(|e| format!("malformed lockfile: {}", e))?;
        let version = match root.get("version") {
            Some(TomlValue::Integer(v)) => *v,
            Some(_) => return Err("lockfile version must be an integer".to_string()),
            None => return Err("lockfile is missing version".to_string()),
        };
        if version != 1 {
            return Err(format!("unsupported lockfile version {}", version));
        }
        let mut entries = BTreeMap::new();
        if let Some(plugins) = root.get("plugin") {
            let Some(array) = plugins.as_array() else {
                return Err("lockfile [[plugin]] must be an array of tables".to_string());
            };
            for value in array {
                let Some(table) = value.as_table() else {
                    return Err("lockfile [[plugin]] entry must be a table".to_string());
                };
                let mut name: Option<String> = None;
                let mut ver: Option<Version> = None;
                let mut source: Option<String> = None;
                let mut checksum: Option<String> = None;
                let mut dependencies: Option<Vec<String>> = None;
                for (key, val) in &table.entries {
                    match key.as_str() {
                        "name" => {
                            let Some(s) = val.as_str() else {
                                return Err("lockfile plugin name must be a string".to_string());
                            };
                            if !is_valid_plugin_name(s) {
                                return Err(format!("lockfile has invalid plugin name '{}'", s));
                            }
                            name = Some(s.to_string());
                        }
                        "version" => {
                            let Some(s) = val.as_str() else {
                                return Err("lockfile plugin version must be a string".to_string());
                            };
                            ver = Some(Version::parse(s)?);
                        }
                        "source" => {
                            let Some(s) = val.as_str() else {
                                return Err("lockfile plugin source must be a string".to_string());
                            };
                            if !(s.starts_with("registry+") || s.starts_with("path+")) {
                                return Err(format!("lockfile has invalid plugin source '{}'", s));
                            }
                            source = Some(s.to_string());
                        }
                        "checksum" => {
                            let Some(s) = val.as_str() else {
                                return Err("lockfile checksum must be a string".to_string());
                            };
                            checksum = Some(s.to_string());
                        }
                        "dependencies" => {
                            let Some(arr) = val.as_array() else {
                                return Err("lockfile dependencies must be an array".to_string());
                            };
                            let mut deps = Vec::new();
                            for dep in arr {
                                let Some(s) = dep.as_str() else {
                                    return Err("lockfile dependency names must be strings".to_string());
                                };
                                deps.push(s.to_string());
                            }
                            deps.sort();
                            dependencies = Some(deps);
                        }
                        other => {
                            return Err(format!("unknown key '{}' in lockfile plugin entry", other));
                        }
                    }
                }
                let name = name.ok_or_else(|| "lockfile plugin entry missing name".to_string())?;
                let version = ver.ok_or_else(|| "lockfile plugin entry missing version".to_string())?;
                let source = source.ok_or_else(|| "lockfile plugin entry missing source".to_string())?;
                let entry = LockEntry {
                    name: name.clone(),
                    version,
                    source,
                    checksum,
                    dependencies: dependencies.unwrap_or_default(),
                };
                if entries.insert(name.clone(), entry).is_some() {
                    return Err(format!("duplicate lockfile plugin entry '{}'", name));
                }
            }
        }
        // Reject unknown top-level keys.
        for key in root.entries.keys() {
            if key != "version" && key != "plugin" {
                return Err(format!("unknown lockfile key '{}'", key));
            }
        }
        Ok(Lockfile { version: 1, entries })
    }

    pub fn to_toml(&self) -> String {
        let mut out = String::from("version = 1\n");
        for entry in self.entries.values() {
            out.push_str("\n[[plugin]]\n");
            out.push_str(&format!("name = {}\n", toml::quote_string(&entry.name)));
            out.push_str(&format!("version = {}\n", toml::quote_string(&entry.version.to_string())));
            out.push_str(&format!("source = {}\n", toml::quote_string(&entry.source)));
            if let Some(checksum) = &entry.checksum {
                out.push_str(&format!("checksum = {}\n", toml::quote_string(checksum)));
            }
            let mut deps = entry.dependencies.clone();
            deps.sort();
            let items: Vec<String> = deps.iter().map(|d| toml::quote_string(d)).collect();
            out.push_str(&format!("dependencies = [{}]\n", items.join(", ")));
        }
        out
    }

    pub fn write(&self, root: &Path) -> Result<(), String> {
        let path = Lockfile::path(root);
        std::fs::write(&path, self.to_toml())
            .map_err(|e| format!("cannot write '{}': {}", path.display(), e))
    }
}

//! Global plugin store and cache layout (SPEC §14.3).

use crate::archive::{read_targz, sha256_hex};
use std::path::{Component, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub fn levitas_home() -> PathBuf {
    if let Some(home) = std::env::var_os("LEVITAS_HOME") {
        if !home.is_empty() {
            return PathBuf::from(home);
        }
    }
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("levitas");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(profile).join(".levitas");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Library/Application Support/levitas");
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("levitas");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".local/share/levitas");
    }
    std::env::temp_dir().join("levitas-home")
}

pub fn store_root() -> PathBuf {
    levitas_home().join("store")
}

pub fn tarball_cache_root() -> PathBuf {
    levitas_home().join("tarballs")
}

pub fn index_cache_root() -> PathBuf {
    levitas_home().join("index")
}

pub fn normalize_checksum(checksum: &str) -> String {
    checksum
        .trim()
        .strip_prefix("sha256:")
        .unwrap_or(checksum.trim())
        .to_ascii_lowercase()
}

pub fn store_plugin_dir(checksum: &str) -> PathBuf {
    store_root().join(normalize_checksum(checksum))
}

/// Locate an already-installed store plugin tree by checksum.
pub fn find_store_plugin(checksum: &str) -> Option<PathBuf> {
    let hex = normalize_checksum(checksum);
    let candidates = [
        store_root().join(&hex),
        store_root().join(format!("sha256:{}", hex)),
    ];
    for candidate in candidates {
        if candidate.join(crate::manifest::MANIFEST_FILE).is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn cached_tarball_path(checksum: &str) -> PathBuf {
    tarball_cache_root().join(format!("{}.tar.gz", normalize_checksum(checksum)))
}

pub fn read_cached_tarball(checksum: &str) -> Option<Vec<u8>> {
    std::fs::read(cached_tarball_path(checksum)).ok()
}

pub fn write_cached_tarball(checksum: &str, bytes: &[u8]) -> Result<(), String> {
    let path = cached_tarball_path(checksum);
    if path.is_file() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create cache directory '{}': {}", parent.display(), e))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", next_id()));
    std::fs::write(&tmp, bytes)
        .map_err(|e| format!("cannot write tarball cache '{}': {}", tmp.display(), e))?;
    match std::fs::rename(&tmp, &path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if path.is_file() {
                Ok(())
            } else {
                Err(format!("cannot cache tarball '{}': {}", path.display(), e))
            }
        }
    }
}

fn index_key(location: &str) -> String {
    sha256_hex(location.as_bytes())
}

pub fn read_cached_index(location: &str, plugin: &str) -> Option<Vec<u8>> {
    let dir = index_cache_root().join(index_key(location));
    std::fs::read(dir.join(format!("{}.idx", plugin))).ok()
}

pub fn write_cached_index(location: &str, plugin: &str, bytes: &[u8]) -> Result<(), String> {
    let dir = index_cache_root().join(index_key(location));
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create index cache '{}': {}", dir.display(), e))?;
    let path = dir.join(format!("{}.idx", plugin));
    let tmp = dir.join(format!("{}.tmp-{}", plugin, next_id()));
    std::fs::write(&tmp, bytes)
        .map_err(|e| format!("cannot write index cache '{}': {}", tmp.display(), e))?;
    match std::fs::rename(&tmp, &path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("cannot cache index '{}': {}", path.display(), e))
        }
    }
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn safe_entry_path(path: &str) -> Result<PathBuf, String> {
    if path.is_empty() {
        return Err("tarball contains an empty path".to_string());
    }
    let normalized = path.replace('\\', "/");
    if normalized.starts_with('/') || normalized.contains(':') {
        return Err(format!("tarball contains an unsafe path '{}'", path));
    }
    let mut out = PathBuf::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(format!("tarball contains an unsafe path '{}'", path));
        }
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        return Err(format!("tarball contains an unsafe path '{}'", path));
    }
    if out
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!("tarball contains an unsafe path '{}'", path));
    }
    Ok(out)
}

/// Verify tarball checksum, reject unsafe entries, and atomically unpack into
/// the content-addressed global store. Returns the plugin tree directory.
pub fn install_tarball(bytes: &[u8], checksum: &str) -> Result<PathBuf, String> {
    let expected = normalize_checksum(checksum);
    let actual = sha256_hex(bytes);
    if actual != expected {
        return Err(format!(
            "checksum mismatch for plugin tarball: expected sha256:{}, got sha256:{}",
            expected, actual
        ));
    }
    let entries = read_targz(bytes)?;
    let dest = store_plugin_dir(&expected);
    if dest.join(crate::manifest::MANIFEST_FILE).is_file() {
        return Ok(dest);
    }
    let store = store_root();
    std::fs::create_dir_all(&store)
        .map_err(|e| format!("cannot create store '{}': {}", store.display(), e))?;
    let tmp = store.join(format!(".tmp-{}-{}", std::process::id(), next_id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)
        .map_err(|e| format!("cannot create store temp dir '{}': {}", tmp.display(), e))?;
    let write_result = (|| -> Result<(), String> {
        for entry in entries {
            let rel = safe_entry_path(&entry.path)?;
            let out = tmp.join(rel);
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create '{}': {}", parent.display(), e))?;
            }
            std::fs::write(&out, &entry.data)
                .map_err(|e| format!("cannot write '{}': {}", out.display(), e))?;
        }
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if dest.exists() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Ok(dest);
    }
    match std::fs::rename(&tmp, &dest) {
        Ok(()) => Ok(dest),
        Err(_) if dest.join(crate::manifest::MANIFEST_FILE).is_file() => {
            let _ = std::fs::remove_dir_all(&tmp);
            Ok(dest)
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmp);
            Err(format!("cannot finalize store entry '{}': {}", dest.display(), e))
        }
    }
}

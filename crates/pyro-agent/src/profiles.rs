//! Stored identities (`~/.pyro/profiles/<name>.json` + `<name>.identity.json`)
//! and generic Playwright-compatible `storageState` save/load (`pyro state save/load`).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageEntry {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OriginStorage {
    pub origin: String,
    #[serde(default)]
    pub local_storage: Vec<StorageEntry>,
}

/// Playwright `storageState` JSON (plus optional Pyro `login` metadata).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageState {
    #[serde(default)]
    pub cookies: Vec<Value>,
    #[serde(default)]
    pub origins: Vec<OriginStorage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<Value>,
}

/// Optional `<name>.identity.json` settings matching `packages/pyro/src/agent/profiles.ts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityConfig {
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub viewport: Option<ViewportSize>,
    #[serde(default)]
    pub device_scale_factor: Option<f64>,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub timezone_id: Option<String>,
    #[serde(default)]
    pub proxy: Option<Value>,
    #[serde(default)]
    pub extra_http_headers: Option<std::collections::HashMap<String, String>>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ViewportSize {
    pub width: u32,
    pub height: u32,
}

pub fn default_profile_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("PYRO_PROFILE_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".pyro").join("profiles")
}

pub fn validate_profile_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        || name.starts_with('.')
    {
        return Err(format!("invalid profile name '{name}'"));
    }
    Ok(())
}

pub fn load_profile(
    profile_dir: &Path,
    name: &str,
) -> Result<(StorageState, Option<IdentityConfig>), String> {
    validate_profile_name(name)?;
    let state_path = profile_dir.join(format!("{name}.json"));
    let raw = fs::read_to_string(&state_path)
        .map_err(|e| format!("cannot read profile '{}' ({}): {e}", name, state_path.display()))?;
    let state: StorageState = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid profile JSON '{}': {e}", state_path.display()))?;

    let id_path = profile_dir.join(format!("{name}.identity.json"));
    let identity = if id_path.exists() {
        let id_raw = fs::read_to_string(&id_path)
            .map_err(|e| format!("cannot read identity '{}': {e}", id_path.display()))?;
        Some(
            serde_json::from_str(&id_raw)
                .map_err(|e| format!("invalid identity JSON '{}': {e}", id_path.display()))?,
        )
    } else {
        None
    };
    Ok((state, identity))
}

pub fn save_profile(profile_dir: &Path, name: &str, state: &StorageState) -> Result<PathBuf, String> {
    validate_profile_name(name)?;
    fs::create_dir_all(profile_dir)
        .map_err(|e| format!("cannot create profile dir '{}': {e}", profile_dir.display()))?;
    let _ = fs::set_permissions(profile_dir, fs::Permissions::from_mode(0o700));
    let state_path = profile_dir.join(format!("{name}.json"));
    write_secret_json(&state_path, state)?;
    Ok(state_path)
}

pub fn list_profiles(profile_dir: &Path) -> Result<Vec<String>, String> {
    if !profile_dir.exists() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    let entries = fs::read_dir(profile_dir)
        .map_err(|e| format!("cannot list '{}': {e}", profile_dir.display()))?;
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let s = fname.to_string_lossy();
        if let Some(stem) = s.strip_suffix(".json") {
            if !stem.ends_with(".identity") {
                names.push(stem.to_string());
            }
        }
    }
    names.sort();
    Ok(names)
}

pub fn delete_profile(profile_dir: &Path, name: &str, all: bool) -> Result<(), String> {
    validate_profile_name(name)?;
    let state_path = profile_dir.join(format!("{name}.json"));
    if state_path.exists() {
        fs::remove_file(&state_path)
            .map_err(|e| format!("cannot delete '{}': {e}", state_path.display()))?;
    } else {
        return Err(format!("profile '{name}' does not exist"));
    }
    if all {
        let id_path = profile_dir.join(format!("{name}.identity.json"));
        if id_path.exists() {
            let _ = fs::remove_file(&id_path);
        }
    }
    Ok(())
}

pub fn write_secret_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(value).map_err(|e| format!("serialize JSON: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &data).map_err(|e| format!("write '{}': {e}", tmp.display()))?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    fs::rename(&tmp, path).map_err(|e| format!("rename '{}': {e}", path.display()))?;
    Ok(())
}

pub fn load_state_file(path: &Path) -> Result<StorageState, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("cannot read state file '{}': {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("invalid state JSON '{}': {e}", path.display()))
}

pub fn save_state_file(path: &Path, state: &StorageState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create '{}': {e}", parent.display()))?;
        }
    }
    write_secret_json(path, state)
}

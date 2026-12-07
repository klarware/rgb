use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::schedule::ScheduleEntry;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceState {
    pub script: Option<String>,
    pub led_count: Option<usize>,
    pub playing: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub devices: BTreeMap<String, DeviceState>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    pub selected_device_id: Option<String>,
    pub active_profile: Option<String>,
    pub devices: BTreeMap<String, DeviceState>,
    pub profiles: BTreeMap<String, Profile>,
    pub schedules: Vec<ScheduleEntry>,
}

/// Default location for `state.json`, adjacent to the scripts directory
/// (`%APPDATA%\klar-rgb\state.json` on Windows, `~/.config/klar-rgb/state.json` on Linux).
pub fn default_state_path(scripts_dir: &Path) -> PathBuf {
    scripts_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(scripts_dir)
        .join("state.json")
}

/// Store scripts inside `scripts_dir` as bare filenames for portability, and external scripts as full paths.
pub fn encode_script_path(scripts_dir: &Path, script_path: &Path) -> String {
    if script_path.parent() == Some(scripts_dir)
        && let Some(name) = script_path.file_name()
    {
        return name.to_string_lossy().into_owned();
    }
    script_path.to_string_lossy().into_owned()
}

/// Resolve a saved script reference back to an existing file path.
/// Bare filenames are resolved strictly inside `scripts_dir` so CWD files cannot hijack them.
pub fn resolve_script_path(scripts_dir: &Path, saved: &str) -> Option<PathBuf> {
    let direct = PathBuf::from(saved);
    if direct.is_absolute() && direct.is_file() {
        return Some(direct);
    }
    let in_dir = scripts_dir.join(saved);
    if in_dir.is_file() {
        return Some(in_dir);
    }
    None
}

impl AppState {
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&raw) {
            Ok(state) => state,
            Err(e) => {
                crate::diag::error(&format!("Failed to parse {}: {e}", path.display()));
                Self::default()
            }
        }
    }

    pub fn save_profile(&mut self, raw_name: &str) -> Option<String> {
        let name = raw_name.trim();
        if name.is_empty() {
            return None;
        }
        let owned = name.to_owned();
        self.profiles.insert(
            owned.clone(),
            Profile {
                devices: self.devices.clone(),
            },
        );
        self.active_profile = Some(owned.clone());
        Some(owned)
    }

    pub fn apply_profile(&mut self, name: &str) -> bool {
        let Some(profile) = self.profiles.get(name).cloned() else {
            return false;
        };
        for (dev_id, dev_state) in profile.devices {
            self.devices.insert(dev_id, dev_state);
        }
        self.active_profile = Some(name.to_owned());
        true
    }

    pub fn delete_profile(&mut self, name: &str) -> bool {
        let removed = self.profiles.remove(name).is_some();
        if removed {
            if self.active_profile.as_deref() == Some(name) {
                self.active_profile = None;
            }
            self.schedules.retain(|s| s.profile != name);
        }
        removed
    }

    pub fn add_schedule(&mut self, hour: u8, minute: u8, profile: &str) -> bool {
        if hour >= 24 || minute >= 60 || !self.profiles.contains_key(profile) {
            return false;
        }
        self.schedules
            .retain(|s| !(s.hour == hour && s.minute == minute));
        self.schedules.push(ScheduleEntry {
            hour,
            minute,
            profile: profile.to_owned(),
        });
        self.schedules.sort();
        true
    }

    pub fn remove_schedule(&mut self, index: usize) -> bool {
        if index < self.schedules.len() {
            self.schedules.remove(index);
            true
        } else {
            false
        }
    }

    pub fn profile_names(&self) -> Vec<String> {
        self.profiles.keys().cloned().collect()
    }

    pub fn save(&self, path: &Path) -> Result<(), CoreError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, &json).is_ok() {
            if fs::rename(&tmp, path).is_ok() {
                return Ok(());
            }
            let _ = fs::remove_file(&tmp);
        }
        fs::write(path, json)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_state_roundtrips_json_and_resolves_scripts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let scripts_dir = dir.path().join("scripts");
        fs::create_dir_all(&scripts_dir).expect("mkdir");
        let script_file = scripts_dir.join("breathing.rhai");
        fs::write(&script_file, "fn tick(t, leds) { 0.0 }").expect("write script");

        let state_path = default_state_path(&scripts_dir);
        assert_eq!(state_path, dir.path().join("state.json"));

        let encoded = encode_script_path(&scripts_dir, &script_file);
        assert_eq!(encoded, "breathing.rhai");
        assert_eq!(
            resolve_script_path(&scripts_dir, &encoded),
            Some(script_file)
        );

        let mut state = AppState {
            selected_device_id: Some("alienware:187c:1015".to_owned()),
            active_profile: None,
            devices: BTreeMap::new(),
            profiles: BTreeMap::new(),
            schedules: Vec::new(),
        };
        state.devices.insert(
            "alienware:187c:1015".to_owned(),
            DeviceState {
                script: Some(encoded),
                led_count: Some(3),
                playing: Some(true),
            },
        );
        assert_eq!(state.save_profile("  Gaming  "), Some("Gaming".to_owned()));
        state.devices.insert(
            "alienware:187c:1015".to_owned(),
            DeviceState {
                script: Some("solid.rhai".to_owned()),
                led_count: Some(3),
                playing: Some(false),
            },
        );
        assert!(state.apply_profile("Gaming"));
        assert_eq!(
            state.devices["alienware:187c:1015"].script.as_deref(),
            Some("breathing.rhai")
        );
        assert_eq!(state.profile_names(), vec!["Gaming".to_owned()]);

        state.save(&state_path).expect("save");
        let mut loaded = AppState::load(&state_path);
        assert_eq!(loaded, state);
        assert!(loaded.delete_profile("Gaming"));
        assert!(loaded.active_profile.is_none());
        assert!(loaded.profile_names().is_empty());
    }

    #[test]
    fn app_state_recovers_from_missing_and_malformed_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("does_not_exist.json");
        assert_eq!(AppState::load(&missing), AppState::default());

        let corrupt = dir.path().join("corrupt.json");
        fs::write(&corrupt, "{ not valid json !!!").expect("write");
        assert_eq!(AppState::load(&corrupt), AppState::default());

        assert_eq!(resolve_script_path(dir.path(), "nonexistent.rhai"), None);
    }
}

//! Atomically persisted settings for Usage Monitor Lite.
#![allow(unsafe_code, reason = "calls Win32 MoveFileExW for atomic saves")]

use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

use crate::models::CodexCreditsState;
use crate::providers::{ProviderId, ProviderSet};

pub const POLL_30_SEC: u32 = 30_000;
pub const POLL_1_MIN: u32 = 60_000;
pub const POLL_5_MIN: u32 = 300_000;
pub const POLL_15_MIN: u32 = 900_000;
pub const POLL_1_HOUR: u32 = 3_600_000;

pub const ALLOWED_POLL_INTERVALS: [u32; 5] = [
    POLL_30_SEC,
    POLL_1_MIN,
    POLL_5_MIN,
    POLL_15_MIN,
    POLL_1_HOUR,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetStyle {
    #[default]
    ClassicV1,
    FluentQuad,
    ClassicVertical,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsFile {
    pub accounts: crate::accounts::AccountSettings,
    pub style: WidgetStyle,
    pub show_claude_code: bool,
    pub show_codex: bool,
    pub show_antigravity: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_antigravity_gemini: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_antigravity_external: Option<bool>,
    pub poll_interval_ms: u32,
    /// Show remaining quota (100 - used) instead of used quota.
    pub usage_countdown: bool,
    /// Lock widget position on taskbar (prevent dragging).
    pub lock_taskbar: bool,
    /// Horizontal offset in physical pixels left of the system tray.
    pub tray_offset: i32,
    /// True when the user dragged the widget out of the taskbar to float on screen.
    pub floating: bool,
    /// Saved screen coordinates when floating.
    pub float_x: i32,
    pub float_y: i32,
    /// Preferred monitor GDI device name (e.g. `\\.\DISPLAY1`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_device: Option<String>,
}

impl Default for SettingsFile {
    fn default() -> Self {
        Self {
            accounts: Default::default(),
            style: WidgetStyle::ClassicV1,
            show_claude_code: true,
            show_codex: true,
            show_antigravity: true,
            show_antigravity_gemini: Some(true),
            show_antigravity_external: Some(true),
            poll_interval_ms: POLL_1_MIN,
            usage_countdown: false,
            lock_taskbar: false,
            tray_offset: 0,
            floating: false,
            float_x: 0,
            float_y: 0,
            monitor_device: None,
        }
    }
}

impl SettingsFile {
    pub fn normalize(&mut self) {
        self.accounts.claude.normalize();
        self.accounts.codex.normalize();
        if !ALLOWED_POLL_INTERVALS.contains(&self.poll_interval_ms) {
            self.poll_interval_ms = POLL_1_MIN;
        }
        if self.show_antigravity_gemini.is_none() {
            self.show_antigravity_gemini = Some(self.show_antigravity);
        }
        if self.show_antigravity_external.is_none() {
            self.show_antigravity_external = Some(self.show_antigravity);
        }
        self.show_antigravity = self.show_antigravity_gemini.unwrap_or(false)
            || self.show_antigravity_external.unwrap_or(false);
        if self.enabled_providers().is_empty() {
            self.show_claude_code = true;
        }
        if self.tray_offset < 0 {
            self.tray_offset = 0;
        }
    }

    pub fn enabled_providers(&self) -> ProviderSet {
        ProviderSet::from_enabled(
            ProviderId::ALL
                .into_iter()
                .filter(|provider| self.provider_enabled(*provider)),
        )
    }

    pub fn provider_enabled(&self, provider: ProviderId) -> bool {
        match provider {
            ProviderId::Claude => self.show_claude_code,
            ProviderId::Codex => self.show_codex,
            ProviderId::Antigravity => {
                self.antigravity_gemini_enabled() || self.antigravity_external_enabled()
            }
        }
    }

    pub fn antigravity_gemini_enabled(&self) -> bool {
        self.show_antigravity_gemini
            .unwrap_or(self.show_antigravity)
    }

    pub fn antigravity_external_enabled(&self) -> bool {
        self.show_antigravity_external
            .unwrap_or(self.show_antigravity)
    }

    pub fn toggle_provider(&mut self, provider: ProviderId) -> bool {
        match provider {
            ProviderId::Claude => {
                if self.show_claude_code && self.enabled_providers().len() <= 1 {
                    return false;
                }
                self.show_claude_code = !self.show_claude_code;
                true
            }
            ProviderId::Codex => {
                if self.show_codex && self.enabled_providers().len() <= 1 {
                    return false;
                }
                self.show_codex = !self.show_codex;
                true
            }
            ProviderId::Antigravity => {
                let enabled = self.provider_enabled(ProviderId::Antigravity);
                if enabled && self.enabled_providers().len() <= 1 {
                    return false;
                }
                let next = !enabled;
                self.show_antigravity = next;
                self.show_antigravity_gemini = Some(next);
                self.show_antigravity_external = Some(next);
                true
            }
        }
    }

    pub fn toggle_antigravity_gemini(&mut self) -> bool {
        let next = !self.antigravity_gemini_enabled();
        let external = self.antigravity_external_enabled();
        if !next && !external && !self.show_claude_code && !self.show_codex {
            return false;
        }
        self.show_antigravity_gemini = Some(next);
        self.show_antigravity_external = Some(external);
        self.show_antigravity = next || external;
        true
    }

    pub fn toggle_antigravity_external(&mut self) -> bool {
        let next = !self.antigravity_external_enabled();
        let gemini = self.antigravity_gemini_enabled();
        if !next && !gemini && !self.show_claude_code && !self.show_codex {
            return false;
        }
        self.show_antigravity_external = Some(next);
        self.show_antigravity_gemini = Some(gemini);
        self.show_antigravity = gemini || next;
        true
    }
}

#[cfg(not(test))]
pub fn app_data_directory() -> PathBuf {
    let root = crate::known_folders::roaming_app_data_dir()
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    root.join("UsageMonitorLite")
}

#[cfg(test)]
pub fn app_data_directory() -> PathBuf {
    use std::time::{SystemTime, UNIX_EPOCH};
    thread_local! {
        static DIRECTORY: TestAppData = TestAppData::new();
    }
    struct TestAppData(PathBuf);
    impl TestAppData {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            loop {
                let path = std::env::temp_dir().join(format!(
                    "uml-test-{}-{stamp}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                match std::fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create test settings directory: {error}"),
                }
            }
        }
    }
    impl Drop for TestAppData {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    DIRECTORY.with(|directory| directory.0.clone())
}

pub fn settings_path() -> PathBuf {
    app_data_directory().join("settings.json")
}

/// Optional read-only import from the upstream ClaudeCodeUsageMonitor settings
/// on first launch so the user's provider toggles and accounts carry over.
#[cfg(not(test))]
fn upstream_settings_path() -> Option<PathBuf> {
    let root = crate::known_folders::roaming_app_data_dir()
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))?;
    let path = root.join("ClaudeCodeUsageMonitor").join("settings.json");
    path.is_file().then_some(path)
}

#[cfg(test)]
fn upstream_settings_path() -> Option<PathBuf> {
    None
}

fn import_from_json(content: &str) -> Option<SettingsFile> {
    let value: serde_json::Value = serde_json::from_str(content).ok()?;
    let mut settings: SettingsFile = serde_json::from_value(value.clone()).ok()?;
    if let Some(placement) = value.get("placement_override") {
        if let Some(offset) = placement.get("tray_offset").and_then(|v| v.as_i64()) {
            if offset >= 0 {
                settings.tray_offset = offset as i32;
            }
        }
        if let Some(device) = placement.get("monitor_device").and_then(|v| v.as_str()) {
            if !device.is_empty() {
                settings.monitor_device = Some(device.to_string());
            }
        }
    }
    settings.normalize();
    Some(settings)
}

pub fn load_settings() -> SettingsFile {
    let path = settings_path();
    if let Ok(content) = std::fs::read_to_string(&path) {
        if let Ok(mut settings) = serde_json::from_str::<SettingsFile>(&content) {
            settings.normalize();
            return settings;
        }
    }
    if let Some(upstream) = upstream_settings_path() {
        if let Ok(content) = std::fs::read_to_string(&upstream) {
            if let Some(settings) = import_from_json(&content) {
                let _ = save_settings(&settings);
                return settings;
            }
        }
    }
    let mut settings = SettingsFile::default();
    settings.normalize();
    let _ = save_settings(&settings);
    settings
}

pub fn save_settings(settings: &SettingsFile) -> Result<(), String> {
    let mut normalized = settings.clone();
    normalized.normalize();
    write_json_atomic(&settings_path(), &normalized)
}

pub fn codex_credits_path() -> PathBuf {
    app_data_directory().join("codex-credits.json")
}

pub fn load_codex_credits() -> Option<CodexCreditsState> {
    read_json(&codex_credits_path())
}

pub fn save_codex_credits(state: &CodexCreditsState) -> Result<(), String> {
    write_json_atomic(&codex_credits_path(), state)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let parent = path.parent().ok_or("Invalid settings path")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("state.json");
    let temporary = parent.join(format!(".{file_name}.{}.tmp", std::process::id()));
    let json = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&temporary).map_err(|error| error.to_string())?;
        file.write_all(&json).map_err(|error| error.to_string())?;
        file.sync_all().map_err(|error| error.to_string())?;
    }
    let source = wide_path(&temporary);
    let destination = wide_path(path);
    // SAFETY: both buffers are NUL-terminated UTF-16 paths from wide_path and outlive the call.
    let moved = unsafe {
        MoveFileExW(
            PCWSTR::from_raw(source.as_ptr()),
            PCWSTR::from_raw(destination.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if let Err(error) = moved {
        let _ = std::fs::remove_file(&temporary);
        return Err(error.to_string());
    }
    Ok(())
}

fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_upstream_settings_cleanly() {
        let upstream = r#"{
            "show_claude_code": true,
            "show_codex": true,
            "show_antigravity": true,
            "show_antigravity_gemini": true,
            "show_antigravity_external": false,
            "poll_interval_ms": 300000,
            "usage_countdown": true,
            "lock_taskbar": true,
            "placement_override": {
                "nest": "taskbar",
                "tray_offset": 42,
                "monitor_device": "\\\\.\\DISPLAY1"
            }
        }"#;
        let settings = import_from_json(upstream).expect("valid upstream JSON");
        assert!(settings.show_claude_code);
        assert!(settings.show_codex);
        assert!(settings.show_antigravity);
        assert!(settings.antigravity_gemini_enabled());
        assert!(!settings.antigravity_external_enabled());
        assert_eq!(settings.poll_interval_ms, POLL_5_MIN);
        assert!(settings.usage_countdown);
        assert!(settings.lock_taskbar);
        assert_eq!(settings.tray_offset, 42);
        assert_eq!(settings.monitor_device.as_deref(), Some(r"\\.\DISPLAY1"));
    }

    #[test]
    fn refuses_to_disable_last_provider() {
        let mut settings = SettingsFile {
            show_claude_code: true,
            show_codex: false,
            show_antigravity: false,
            show_antigravity_gemini: Some(false),
            show_antigravity_external: Some(false),
            ..Default::default()
        };
        assert!(!settings.toggle_provider(ProviderId::Claude));
        assert!(settings.show_claude_code);
    }
}

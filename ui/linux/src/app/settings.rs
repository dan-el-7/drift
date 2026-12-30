//! What the user picked, in `settings.json` (the same names as on Windows).
use std::path::{Path, PathBuf};

use gtk::{gio, glib};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "PascalCase", default)]
pub struct Settings {
    pub name: String,
    pub look: String,
    pub details: bool,
    /// Visible to everyone nearby all the time.
    pub always_visible: bool,
    /// Visible to trusted Drift devices only.
    pub trusted_only: bool,
    /// How transfers travel: direct | dual | wifi.
    pub mode: String,
    pub compress: bool,
    /// Closing the window leaves Drift running, ready to receive.
    pub keep_running: bool,
    /// Start, in the background, when the user signs in.
    pub open_at_sign_in: bool,
    /// The newest helper version the user was told about, so each one is mentioned once.
    pub helper_told: u32,
    pub folder: PathBuf,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            name: device_name(),
            look: "ink".into(),
            details: false,
            always_visible: false,
            trusted_only: false,
            mode: "direct".into(),
            compress: true,
            keep_running: false,
            open_at_sign_in: false,
            helper_told: 0,
            folder: glib::user_special_dir(glib::UserDirectory::Downloads).unwrap_or_else(|| glib::home_dir().join("Downloads")),
        }
    }
}

/// The computer's name as its owner wrote it ("Dan's laptop"), else its network name.
fn device_name() -> String {
    let info = std::fs::read_to_string("/etc/machine-info").unwrap_or_default();
    let pretty = info.lines().find_map(|l| l.strip_prefix("PRETTY_HOSTNAME=")).map(|v| v.trim().trim_matches(['"', '\'']).to_string());
    let host = glib::host_name();
    let name = pretty.filter(|p| !p.is_empty()).or_else(bluetooth_name).unwrap_or_else(|| host.split('.').next().unwrap_or("").into());
    let name: String = name.chars().take(24).collect();
    if name.is_empty() || name == "localhost" { "Linux PC".into() } else { name }
}

/// The same name from BlueZ, which uses it for Bluetooth: a sandboxed app can't read the file above.
fn bluetooth_name() -> Option<String> {
    let bus = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE).ok()?;
    let all = bus
        .call_sync(Some("org.bluez"), "/", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects", None, None, gio::DBusCallFlags::NO_AUTO_START, 1000, gio::Cancellable::NONE)
        .ok()?;
    let (_, adapter) = super::desktop::bluetooth_adapters(&all).into_iter().next()?;
    adapter.lookup::<String>("Alias").ok().flatten().filter(|n| !n.is_empty())
}

impl Settings {
    pub fn load(dir: &Path) -> Self {
        std::fs::read(dir.join("settings.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) {
        let _ = std::fs::create_dir_all(dir);
        if let Ok(b) = serde_json::to_vec_pretty(self) {
            // aside first, so a crash can't leave half a file
            let tmp = dir.join("settings.json.tmp");
            if std::fs::write(&tmp, b).is_ok() {
                let _ = std::fs::rename(tmp, dir.join("settings.json"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_and_old_files_still_load() {
        let dir = std::env::temp_dir().join(format!("drift-settings-{}", std::process::id()));
        let s = Settings { name: "Desk".into(), trusted_only: true, ..Default::default() };
        s.save(&dir);
        let back = Settings::load(&dir);
        assert_eq!((back.name.as_str(), back.trusted_only, back.compress), ("Desk", true, true));
        std::fs::write(dir.join("settings.json"), r#"{"Name":"Old"}"#).unwrap();
        assert_eq!((Settings::load(&dir).name.as_str(), Settings::load(&dir).mode.as_str()), ("Old", "direct"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

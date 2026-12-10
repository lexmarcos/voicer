//! User settings, persisted as `settings.json` in the data dir.

use std::path::Path;

use serde::{Deserialize, Serialize};
use voicer_core::audio::io::WavFormat;
use voicer_core::isolation::audiocpp::Backend;
use voicer_core::isolation::components::RuntimeFlavor;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub runtime: RuntimeFlavor,
    pub backend: Backend,
    pub reduce_motion: bool,
    pub export_format: WavFormat,
}

impl Settings {
    pub fn load(dir: &Path) -> Settings {
        let mut s: Settings = std::fs::read(dir.join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if std::env::var_os("VOICER_REDUCED_MOTION").is_some() || system_reduce_motion() {
            s.reduce_motion = true;
        }
        s
    }

    pub fn save(&self, dir: &Path) {
        let tmp = dir.join("settings.json.tmp");
        if let Ok(b) = serde_json::to_vec_pretty(self)
            && std::fs::write(&tmp, b).is_ok()
        {
            let _ = std::fs::rename(tmp, dir.join("settings.json"));
        }
    }
}

/// GNOME's "animations off" switch; anything else (or an error) means motion is fine.
fn system_reduce_motion() -> bool {
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "enable-animations"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "false")
        .unwrap_or(false)
}

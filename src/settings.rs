use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const VERSION: u32 = 1;
const MAX_BYTES: u64 = 64 * 1024;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub schema_version: u32,
    pub show_tray: bool,
    pub topmost: bool,
    pub focus_on_open: bool,
    pub mute_videos: bool,
    pub close_on_lost_focus: bool,
    pub close_on_space_hold: bool,
    pub show_in_taskbar: bool,
    pub show_transition: bool,
    pub show_reload: bool,
    pub auto_reload: bool,
    pub theme: Theme,
    pub text: TextSettings,
    pub extension_allowlist: Vec<String>,
    pub extension_blocklist: Vec<String>,
    pub allowlist_enabled: bool,
    pub viewers: BTreeMap<String, crate::viewer::ViewerOverride>,
    /// Approval pins the entire package manifest, including the binary digests.
    pub trusted_manifests: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct TextSettings {
    #[serde(alias = "WordWrap")]
    pub wrap: bool,
    #[serde(alias = "ShowLineNumbers")]
    pub line_numbers: bool,
    #[serde(alias = "UseFormatDetector")]
    pub highlight: bool,
    #[serde(alias = "FontSize")]
    pub font_size: u16,
}

impl Default for TextSettings {
    fn default() -> Self {
        Self {
            wrap: true,
            line_numbers: true,
            highlight: true,
            font_size: 14,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: VERSION,
            show_tray: true,
            topmost: true,
            focus_on_open: false,
            mute_videos: true,
            close_on_lost_focus: false,
            close_on_space_hold: true,
            show_in_taskbar: false,
            show_transition: true,
            show_reload: false,
            auto_reload: false,
            theme: Theme::System,
            text: TextSettings::default(),
            extension_allowlist: Vec::new(),
            extension_blocklist: vec!["insv".into()],
            allowlist_enabled: false,
            viewers: BTreeMap::new(),
            trusted_manifests: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn read(path: &Path) -> io::Result<Self> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "settings exceed the size limit",
            ));
        }
        let mut settings: Self = serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        if settings.schema_version != VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported settings schema",
            ));
        }
        if settings.viewers.len() > 64 || settings.trusted_manifests.len() > 32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many viewer entries",
            ));
        }
        settings.extension_allowlist = normalized(&settings.extension_allowlist);
        settings.extension_blocklist = normalized(&settings.extension_blocklist);
        Ok(settings)
    }

    pub fn write(&self, path: &Path) -> io::Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let temp = parent.join(format!(
            ".settings-{}-{}.tmp",
            std::process::id(),
            TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        let result = (|| {
            let mut versioned = self.clone();
            versioned.schema_version = VERSION;
            versioned.extension_allowlist = normalized(&versioned.extension_allowlist);
            versioned.extension_blocklist = normalized(&versioned.extension_blocklist);
            let data = serde_json::to_vec_pretty(&versioned)?;
            if data.len() as u64 > MAX_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "settings exceed the size limit",
                ));
            }
            file.write_all(&data)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    pub fn allows_file(&self, path: &Path) -> bool {
        let Some(extension) = path
            .extension()
            .and_then(OsStr::to_str)
            .filter(|s| !s.is_empty())
        else {
            return true;
        };
        if self.allowlist_enabled {
            self.extension_allowlist.is_empty()
                || self
                    .extension_allowlist
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case(extension))
        } else {
            self.extension_blocklist
                .iter()
                .all(|value| !value.eq_ignore_ascii_case(extension))
        }
    }
}

fn normalized(entries: &[String]) -> Vec<String> {
    let mut result: Vec<String> = entries
        .iter()
        .flat_map(|entry| entry.split([',', ';']))
        .map(|entry| entry.trim().strip_prefix('.').unwrap_or(entry.trim()))
        .filter(|entry| {
            !entry.is_empty()
                && entry.len() <= 64
                && entry
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
        })
        .map(str::to_ascii_lowercase)
        .collect();
    result.sort_unstable();
    result.dedup();
    result
}

pub fn data_directory() -> io::Result<PathBuf> {
    if let Some(override_path) = std::env::var_os("QUICKLOOK_WRUST_DATA_DIR") {
        return std::path::absolute(PathBuf::from(override_path));
    }
    let executable = std::env::current_exe()?;
    if let Some(parent) = executable.parent()
        && parent.join("portable.lock").is_file()
    {
        return Ok(parent.join("UserData"));
    }
    std::env::var_os("APPDATA")
        .map(|path| PathBuf::from(path).join("QuickLook-WRust"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatible_text_keys_and_missing_preferences() {
        let settings: Settings = serde_json::from_str(
            r#"{"text":{"WordWrap":false,"FontSize":18,"ShowLineNumbers":false}}"#,
        )
        .unwrap();
        assert_eq!(
            settings.text,
            TextSettings {
                wrap: false,
                line_numbers: false,
                font_size: 18,
                highlight: true
            }
        );
        assert_eq!(
            serde_json::from_str::<Settings>("{}").unwrap().text,
            TextSettings::default()
        );
    }

    #[test]
    fn existing_settings_keep_topmost_overrides_and_require_plugin_opt_in() {
        let defaults: Settings = serde_json::from_str(r#"{"schema_version":1}"#).unwrap();
        assert!(defaults.topmost);
        assert!(defaults.trusted_manifests.is_empty());
        assert!(defaults.viewers.is_empty());
        let saved: Settings = serde_json::from_str(r#"{"topmost":false}"#).unwrap();
        assert!(!saved.topmost);
    }

    #[test]
    fn normalizes_and_deduplicates_extensions() {
        assert_eq!(normalized(&[" .TxT;md,.txt ,../bad".into()]), ["md", "txt"]);
        let settings = Settings::default();
        assert!(!settings.allows_file(Path::new("video.INSV")));
        assert!(settings.allows_file(Path::new("README")));
    }

    #[test]
    fn settings_replace_atomically_and_invalid_input_is_reported() {
        let directory = std::env::temp_dir().join(format!(
            "rusty-quicklook-test-{}-{}",
            std::process::id(),
            TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let file = directory.join("settings.json");
        let mut settings = Settings::default();
        settings.write(&file).unwrap();
        settings.auto_reload = true;
        settings.write(&file).unwrap();
        assert!(Settings::read(&file).unwrap().auto_reload);
        fs::write(&file, "{").unwrap();
        assert_eq!(
            Settings::read(&file).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::remove_file(file).unwrap();
        fs::remove_dir(directory).unwrap();
    }
}

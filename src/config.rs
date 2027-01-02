use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::keys;

pub const APP_DIR_NAME: &str = "MightyClicker";
pub const CONFIG_FILE_NAME: &str = "config.toml";
pub const MAX_BINDS: usize = 32;
pub const CPS_MIN: u32 = 1;
pub const CPS_MAX: u32 = 1000;
pub const DEFAULT_TARGET_PROCESS: &str = "RobloxPlayerBeta.exe";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Global on/off key (single key, e.g. "F2").
    pub toggle_key: String,
    pub autoclicker: Autoclicker,
    pub dash: Dash,
    pub remap: Remap,
    pub target: Target,
    pub ui: Ui,
    pub tray: Tray,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Autoclicker {
    pub enabled: bool,
    /// `true` = no artificial CPS limit ("Unlimited" mode).
    pub unlimited: bool,
    pub cps: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dash {
    pub enabled: bool,
    pub unlimited: bool,
    pub presses_per_second: u32,
}

impl Default for Dash {
    fn default() -> Self {
        Self {
            enabled: false,
            unlimited: false,
            presses_per_second: 20,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Remap {
    pub enabled: bool,
    pub binds: Vec<Bind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bind {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Target {
    /// Modify input only while a target window is in the foreground.
    pub active_window_only: bool,
    /// Executable file names (case-insensitive) that identify the target application.
    pub processes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    En,
    Ru,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    pub language: Language,
    pub start_minimized: bool,
    /// Small always-on-top status pill in the bottom-right corner of the desktop.
    #[serde(default = "default_true")]
    pub overlay: bool,
}

fn default_true() -> bool {
    true
}

/// What happens when the user closes the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseAction {
    /// Disable everything, then hide to tray (default: no surprise autoclicking).
    DisableAndHide,
    /// Hide to tray, keep the current state.
    Hide,
    /// Quit the application.
    Exit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tray {
    pub close_action: CloseAction,
    pub minimize_to_tray: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            toggle_key: "F2".to_string(),
            autoclicker: Autoclicker {
                enabled: true,
                unlimited: false,
                cps: 100,
            },
            dash: Dash::default(),
            remap: Remap {
                enabled: true,
                binds: vec![
                    Bind {
                        from: "E".into(),
                        to: "5".into(),
                    },
                    Bind {
                        from: "X".into(),
                        to: "6".into(),
                    },
                    Bind {
                        from: "C".into(),
                        to: "7".into(),
                    },
                ],
            },
            target: Target {
                active_window_only: true,
                processes: vec![DEFAULT_TARGET_PROCESS.to_string()],
            },
            ui: Ui {
                language: Language::En,
                start_minimized: false,
                overlay: true,
            },
            tray: Tray {
                close_action: CloseAction::DisableAndHide,
                minimize_to_tray: true,
            },
        }
    }
}

impl Default for Autoclicker {
    fn default() -> Self {
        Config::default().autoclicker
    }
}
impl Default for Remap {
    fn default() -> Self {
        Config::default().remap
    }
}
impl Default for Target {
    fn default() -> Self {
        Config::default().target
    }
}
impl Default for Ui {
    fn default() -> Self {
        Config::default().ui
    }
}
impl Default for Tray {
    fn default() -> Self {
        Config::default().tray
    }
}

/// A human-readable problem found while loading/validating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning(pub String);

impl Config {
    pub fn dash_conflict(&self) -> bool {
        self.dash.enabled
            && (self.toggle_key == "Q"
                || (self.remap.enabled
                    && self
                        .remap
                        .binds
                        .iter()
                        .any(|b| b.from == "Q" || b.to == "Q")))
    }

    /// Validates and canonicalises the configuration. Invalid values fall back to
    /// defaults/are dropped; every correction is reported as a warning.
    pub fn normalized(mut self) -> (Config, Vec<Warning>) {
        let mut warnings = Vec::new();

        match keys::parse(&self.toggle_key) {
            Some(vk) => {
                let canonical = keys::config_name(vk);
                if canonical != self.toggle_key {
                    self.toggle_key = canonical;
                }
            }
            None => {
                warnings.push(Warning(format!(
                    "Неизвестная клавиша переключателя {:?}, используется F2",
                    self.toggle_key
                )));
                self.toggle_key = "F2".into();
            }
        }
        let toggle_vk = keys::parse(&self.toggle_key).expect("canonical toggle key");

        if self.autoclicker.cps < CPS_MIN || self.autoclicker.cps > CPS_MAX {
            warnings.push(Warning(format!(
                "CPS {} вне диапазона {}..={}, ограничен",
                self.autoclicker.cps, CPS_MIN, CPS_MAX
            )));
            self.autoclicker.cps = self.autoclicker.cps.clamp(CPS_MIN, CPS_MAX);
        }

        let mut cleaned: Vec<Bind> = Vec::new();
        for bind in self.remap.binds.drain(..) {
            let (Some(from), Some(to)) = (keys::parse(&bind.from), keys::parse(&bind.to)) else {
                warnings.push(Warning(format!(
                    "Бинд {:?} → {:?} пропущен: неизвестная клавиша",
                    bind.from, bind.to
                )));
                continue;
            };
            if from == to {
                warnings.push(Warning(format!(
                    "Бинд {} → {} пропущен: клавиши совпадают",
                    keys::display_name(from),
                    keys::display_name(to)
                )));
                continue;
            }
            if from == toggle_vk {
                warnings.push(Warning(format!(
                    "Бинд {} → {} пропущен: {} — клавиша переключателя",
                    keys::display_name(from),
                    keys::display_name(to),
                    keys::display_name(from)
                )));
                continue;
            }
            if cleaned.iter().any(|b| b.from == keys::config_name(from)) {
                warnings.push(Warning(format!(
                    "Бинд {} → {} пропущен: {} уже переназначена",
                    keys::display_name(from),
                    keys::display_name(to),
                    keys::display_name(from)
                )));
                continue;
            }
            if cleaned.len() >= MAX_BINDS {
                warnings.push(Warning(format!(
                    "Превышен лимит биндов ({MAX_BINDS}), лишние пропущены"
                )));
                break;
            }
            cleaned.push(Bind {
                from: keys::config_name(from),
                to: keys::config_name(to),
            });
        }
        self.remap.binds = cleaned;
        self.dash.presses_per_second = self.dash.presses_per_second.clamp(CPS_MIN, CPS_MAX);
        if self.dash_conflict() {
            self.dash.enabled = false;
            warnings.push(Warning(
                match self.ui.language {
                    Language::En => "Q is already assigned. Dash spam is off.",
                    Language::Ru => "Q уже назначена. Спам-дэш выключен.",
                }
                .into(),
            ));
        }

        let mut processes = Vec::new();
        for p in self.target.processes.drain(..) {
            let p = p.trim();
            if p.is_empty() {
                continue;
            }
            let name = Path::new(p)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(p)
                .to_string();
            if !processes
                .iter()
                .any(|x: &String| x.eq_ignore_ascii_case(&name))
            {
                processes.push(name);
            }
        }
        if processes.is_empty() {
            processes.push(DEFAULT_TARGET_PROCESS.to_string());
        }
        self.target.processes = processes;

        (self, warnings)
    }

    /// Parses TOML text (used for loading and tests).
    pub fn from_toml(text: &str) -> Result<Config, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn to_toml(&self) -> String {
        let mut out = String::new();
        out.push_str(
            "# MightyClicker configuration. Edit while the app is closed, or use the UI.\n",
        );
        out.push_str("# Key names: letters, digits, F1-F24, Space, Enter, Esc, Ctrl, Shift, Alt, LBracket, Num0...\n\n");
        out.push_str(&toml::to_string_pretty(self).expect("config serialises"));
        out
    }
}

/// Result of loading the configuration from disk.
pub struct Loaded {
    pub config: Config,
    pub warnings: Vec<Warning>,
    /// The existing file was unreadable and has been replaced by defaults.
    pub recovered: bool,
    /// The file did not exist and defaults were written.
    pub created: bool,
}

pub fn default_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(APP_DIR_NAME)
}

pub fn default_path() -> PathBuf {
    default_dir().join(CONFIG_FILE_NAME)
}

pub fn load(path: &Path) -> Loaded {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let (config, warnings) = Config::default().normalized();
            if let Err(err) = save(&config, path) {
                return Loaded {
                    config,
                    warnings: warnings
                        .into_iter()
                        .chain([Warning(format!("Не удалось сохранить конфигурацию: {err}"))])
                        .collect(),
                    recovered: false,
                    created: false,
                };
            }
            return Loaded {
                config,
                warnings,
                recovered: false,
                created: true,
            };
        }
        Err(e) => {
            return Loaded {
                config: Config::default().normalized().0,
                warnings: vec![Warning(format!(
                    "Не удалось прочитать {}: {e}",
                    path.display()
                ))],
                recovered: false,
                created: false,
            };
        }
    };
    match Config::from_toml(&text) {
        Ok(cfg) => {
            let (config, warnings) = cfg.normalized();
            Loaded {
                config,
                warnings,
                recovered: false,
                created: false,
            }
        }
        Err(err) => {
            let backup = backup_corrupt(path);
            let (config, warnings) = Config::default().normalized();
            let mut warnings = warnings;
            warnings.push(Warning(format!(
                "Конфигурация повреждена ({err}); восстановлена по умолчанию, старый файл сохранён как {}",
                backup.display()
            )));
            let _ = save(&config, path);
            Loaded {
                config,
                warnings,
                recovered: true,
                created: false,
            }
        }
    }
}

fn backup_corrupt(path: &Path) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut backup = path.to_path_buf();
    backup.set_extension(format!("toml.corrupt-{ts}"));
    let mut n = 0;
    while backup.exists() && n < 100 {
        backup.set_extension(format!("toml.corrupt-{ts}-{n}"));
        n += 1;
    }
    if fs::copy(path, &backup).is_err() {
        let _ = fs::remove_file(path);
    }
    backup
}

/// Atomic save: write to a temp file in the same directory, then rename over the target.
pub fn save(config: &Config, path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(config.to_toml().as_bytes())?;
        f.flush()?;
    }
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_toml_round_trip() {
        let cfg = Config::default();
        let text = cfg.to_toml();
        let parsed = Config::from_toml(&text).unwrap();
        assert_eq!(parsed, cfg);
        assert!(text.contains("[[remap.binds]]"));
    }

    #[test]
    fn normalisation_fixes_conflicts() {
        let cfg = Config::from_toml(
            r#"
            toggle_key = "e"
            [autoclicker]
            cps = 5000
            [[remap.binds]]
            from = "E"
            to = "5"
            [[remap.binds]]
            from = "e"
            to = "8"
            [[remap.binds]]
            from = "Q"
            to = "q"
            [[remap.binds]]
            from = "F9"
            to = "bogus"
        "#,
        )
        .unwrap();
        let (cfg, warnings) = cfg.normalized();
        assert_eq!(cfg.toggle_key, "E");
        assert_eq!(cfg.autoclicker.cps, CPS_MAX);
        assert_eq!(cfg.remap.binds.len(), 0);
        assert!(warnings.len() >= 4, "{warnings:?}");
    }

    #[test]
    fn unknown_fields_are_tolerated() {
        let cfg = Config::from_toml("toggle_key = \"F3\"\nfuture_option = 42\n").unwrap();
        assert_eq!(cfg.toggle_key, "F3");
    }

    #[test]
    fn partial_file_uses_defaults() {
        let cfg = Config::from_toml("[autoclicker]\ncps = 42\n").unwrap();
        assert_eq!(cfg.autoclicker.cps, 42);
        assert_eq!(cfg.remap.binds.len(), 3);
        assert_eq!(cfg.target.processes, vec!["RobloxPlayerBeta.exe"]);
    }

    #[test]
    fn old_ui_settings_keep_overlay_and_default_to_english() {
        let mut cfg = Config::from_toml("[ui]\noverlay = false").unwrap();
        assert_eq!(cfg.ui.language, Language::En);
        assert!(!cfg.ui.overlay);
        cfg.ui.language = Language::Ru;
        assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
    }

    #[test]
    fn dash_settings_and_conflicts() {
        let mut cfg = Config::from_toml("[autoclicker]\ncps = 314").unwrap();
        assert!(!cfg.dash.enabled);
        cfg.dash.enabled = true;
        cfg.dash.presses_per_second = 0;
        let (mut cfg, _) = cfg.normalized();
        assert_eq!(cfg.dash.presses_per_second, 1);
        assert_eq!(cfg.autoclicker.cps, 314);
        assert_eq!(Config::from_toml(&cfg.to_toml()).unwrap(), cfg);
        cfg.dash.presses_per_second = 1001;
        cfg.remap.binds[0].to = "Q".into();
        assert!(cfg.dash_conflict());
        cfg.remap.enabled = false;
        assert!(!cfg.dash_conflict());
        cfg.toggle_key = "Q".into();
        let (cfg, warnings) = cfg.normalized();
        assert!(!cfg.dash.enabled);
        assert_eq!(cfg.dash.presses_per_second, 1000);
        assert!(!warnings.is_empty());
    }

    #[test]
    fn save_and_load() {
        let dir = std::env::temp_dir().join(format!("mc-cfg-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let cfg = Config::default();
        save(&cfg, &path).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.config, cfg);
        assert!(!loaded.recovered && !loaded.created);
        std::fs::write(&path, "toggle_key = [broken").unwrap();
        let loaded = load(&path);
        assert!(loaded.recovered);
        assert_eq!(loaded.config, Config::default());
        assert!(loaded.warnings.iter().any(|w| w.0.contains("повреждена")));
        assert!(
            dir.join(path.with_extension("toml.corrupt-0")).exists() || {
                std::fs::read_dir(&dir)
                    .unwrap()
                    .any(|e| e.unwrap().file_name().to_string_lossy().contains("corrupt"))
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn vk_constants_match_windows() {
        // Keep our own numeric constants honest (values from Win32 winuser.h).
        assert_eq!(keys::parse("F2"), Some(0x71));
        assert_eq!(keys::parse("5"), Some(0x35));
        assert_eq!(keys::parse("X"), Some(0x58));
    }
}

//! Theming and the TUI's own settings: the colour palette the UI renders with,
//! and what it remembers between runs — the chosen theme and the download
//! directory.
//!
//! The palette is a set of named *roles*, not free-form colours: colour is
//! reserved for meaning (the focused pane, the folder you are in, an asset's
//! processing status), so every theme keeps the same roles and only the hues
//! change. A theme can never make a status the wrong colour, because the role
//! a colour plays is fixed and only the palette varies.
//!
//! The chosen theme is the TUI's own setting, kept in a config file beside
//! PCLI2's — the two are separate, because the theme is not PCLI2's concern.
//! A missing or unparseable config is not an error: the default theme is used
//! instead, so the UI always has a palette.

use std::path::PathBuf;

use ratatui::style::Color;
use serde::{Deserialize, Serialize};

/// A colour palette: the named roles the UI draws with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// The name the theme is known by: shown in the theme picker and persisted
    /// between runs.
    pub name: &'static str,
    /// The focused pane's border, the folder you are in, the cursor, the
    /// in-flight spinner.
    pub accent: Color,
    /// Chrome that is not the point: tree guide lines, breadcrumb separators,
    /// the unfocused pane's border, quiet status text.
    pub muted: Color,
    /// Errors and failures.
    pub danger: Color,
    /// Work in flight and warnings.
    pub warning: Color,
    /// Finished work.
    pub success: Color,
    /// The assembly gear badge.
    pub badge: Color,
}

/// The built-in themes, in the order the theme picker lists them. The first is
/// the default: the palette the UI shipped with before theming, so a missing
/// or unknown theme name renders exactly as before.
pub const THEMES: &[Theme] = &[
    Theme {
        name: "default",
        accent: Color::Cyan,
        muted: Color::DarkGray,
        danger: Color::Red,
        warning: Color::Yellow,
        success: Color::Green,
        badge: Color::Magenta,
    },
    Theme {
        name: "nord",
        accent: Color::Rgb(136, 192, 208),
        muted: Color::Rgb(102, 116, 142),
        danger: Color::Rgb(191, 97, 106),
        warning: Color::Rgb(235, 203, 139),
        success: Color::Rgb(163, 190, 140),
        badge: Color::Rgb(180, 142, 173),
    },
    Theme {
        name: "gruvbox",
        accent: Color::Rgb(131, 165, 152),
        muted: Color::Rgb(146, 131, 117),
        danger: Color::Rgb(251, 73, 52),
        warning: Color::Rgb(250, 189, 47),
        success: Color::Rgb(184, 187, 38),
        badge: Color::Rgb(211, 134, 134),
    },
    Theme {
        name: "tokyo-night",
        accent: Color::Rgb(125, 207, 255),
        muted: Color::Rgb(86, 95, 137),
        danger: Color::Rgb(247, 118, 142),
        warning: Color::Rgb(224, 175, 104),
        success: Color::Rgb(158, 206, 106),
        badge: Color::Rgb(187, 154, 247),
    },
];

impl Default for Theme {
    fn default() -> Self {
        THEMES[0]
    }
}

impl Theme {
    /// The theme with this name, or the default when the name is unknown or
    /// missing — so a stale or hand-edited config never leaves the UI
    /// colourless.
    pub fn by_name(name: &str) -> Self {
        THEMES
            .iter()
            .find(|theme| theme.name == name)
            .copied()
            .unwrap_or_default()
    }
}

/// The TUI's own configuration — what it is not PCLI2's. It is kept in a file
/// beside PCLI2's config, under its own name, so the two never interfere.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TuiConfig {
    /// The theme's name. Unset means the default theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// The directory downloads go to. Unset means the platform's download
    /// directory (~/Downloads). A leading `~` is expanded to the home
    /// directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_dir: Option<String>,
}

impl TuiConfig {
    /// Read the config from its file, or the default when it is missing or
    /// cannot be read or parsed.
    fn load() -> Self {
        let Some(path) = config_path() else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_norway::from_str(&text).unwrap_or_default()
    }

    /// Write the config to its file, creating the directory when it is not
    /// there yet.
    fn save(&self) -> Result<(), String> {
        let path = config_path().ok_or("could not resolve the config directory")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("could not create the config directory: {e}"))?;
        }
        let data = serde_norway::to_string(self)
            .map_err(|e| format!("could not serialise the config: {e}"))?;
        std::fs::write(&path, data.as_bytes())
            .map_err(|e| format!("could not write the config: {e}"))
    }
}

/// The directory the TUI keeps its config in, or `None` when it cannot be
/// resolved. `PCLI2_TUI_CONFIG_DIR` overrides it, mirroring how PCLI2's own
/// config directory is overridden (`PCLI2_CONFIG_DIR`) for tests.
fn config_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("PCLI2_TUI_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    dirs::config_dir().map(|dir| dir.join("pcli2-tui"))
}

/// The path of the TUI's config file.
fn config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("config.yml"))
}

/// The theme the config names, or the default when it is unset, unknown, or
/// the config cannot be read at all.
pub fn load_theme() -> Theme {
    TuiConfig::load()
        .theme
        .as_deref()
        .map(Theme::by_name)
        .unwrap_or_default()
}

/// Remember `name` as the theme, writing it to the config. Returns an error
/// message when the config cannot be written.
pub fn save_theme(name: &str) -> Result<(), String> {
    let mut config = TuiConfig::load();
    config.theme = Some(name.to_string());
    config.save()
}

/// The directory downloads go to: the config's `download_dir` when it names a
/// non-empty one, else the platform's download directory (`~/Downloads`), else
/// the home directory. A leading `~` in the configured value is expanded to the
/// home directory, so `~/models` and `/Users/me/models` mean the same thing.
pub fn load_download_dir() -> PathBuf {
    let configured = TuiConfig::load()
        .download_dir
        .map(|dir| expand_tilde(&dir))
        .filter(|dir| !dir.as_os_str().is_empty());
    if let Some(dir) = configured {
        return dir;
    }
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Expand a leading `~` (or `~/`) to the home directory. A value that does not
/// start with `~` is used as it is.
fn expand_tilde(dir: &str) -> PathBuf {
    match dir {
        "~" => dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")),
        _ if dir.starts_with("~/") => dirs::home_dir()
            .map(|home| home.join(&dir[2..]))
            .unwrap_or_else(|| PathBuf::from(dir)),
        _ => PathBuf::from(dir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::with_temp_tui_config;

    #[test]
    fn the_default_theme_is_the_first_one_listed() {
        assert_eq!(Theme::default(), THEMES[0]);
        assert_eq!(Theme::default().name, "default");
    }

    #[test]
    fn by_name_finds_each_theme_and_falls_back_for_an_unknown_one() {
        for theme in THEMES {
            assert_eq!(Theme::by_name(theme.name), *theme);
        }
        // An unknown or empty name is the default, never a panic or a blank.
        assert_eq!(Theme::by_name("no-such-theme"), Theme::default());
        assert_eq!(Theme::by_name(""), Theme::default());
    }

    #[test]
    fn every_theme_has_a_distinct_name() {
        let mut names: Vec<&str> = THEMES.iter().map(|theme| theme.name).collect();
        let before = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), before, "theme names must be unique");
    }

    #[test]
    fn a_missing_config_leaves_the_default_theme() {
        // The temp directory holds no config: the default is what a first run
        // (or a config that was never written) gets.
        with_temp_tui_config(|| {
            assert_eq!(load_theme(), Theme::default());
        });
    }

    #[test]
    fn saving_a_theme_remembers_it_for_the_next_run() {
        with_temp_tui_config(|| {
            save_theme("nord").expect("save the theme");
            // What the next run reads is what this run wrote.
            assert_eq!(load_theme(), Theme::by_name("nord"));
        });
    }

    #[test]
    fn saving_over_the_previous_choice_keeps_only_the_latest() {
        with_temp_tui_config(|| {
            save_theme("nord").expect("save nord");
            save_theme("gruvbox").expect("save gruvbox");
            assert_eq!(load_theme(), Theme::by_name("gruvbox"));
        });
    }

    #[test]
    fn the_default_download_dir_is_the_platform_one() {
        // With no config naming a directory, the platform's download directory
        // (~/Downloads) is what downloads go to.
        with_temp_tui_config(|| {
            let dir = load_download_dir();
            let expected = dirs::download_dir()
                .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")));
            assert_eq!(Some(dir), expected);
        });
    }

    #[test]
    fn a_configured_download_dir_wins_and_a_tilde_is_expanded() {
        with_temp_tui_config(|| {
            // Write a config naming a directory, then read it back.
            let mut config = TuiConfig::load();
            config.download_dir = Some("~/models".to_string());
            config.save().expect("save the config");

            let dir = load_download_dir();
            let home = dirs::home_dir().expect("a home directory");
            assert_eq!(dir, home.join("models"));
        });
    }

    #[test]
    fn an_empty_download_dir_falls_back_to_the_platform_one() {
        with_temp_tui_config(|| {
            let mut config = TuiConfig::load();
            config.download_dir = Some(String::new());
            config.save().expect("save the config");

            let expected = dirs::download_dir()
                .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")));
            assert_eq!(Some(load_download_dir()), expected);
        });
    }

    #[test]
    fn expand_tilde_leaves_other_paths_alone() {
        let home = dirs::home_dir().expect("a home directory");
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/x"), home.join("x"));
        assert_eq!(
            expand_tilde("/abs/path"),
            std::path::PathBuf::from("/abs/path")
        );
        assert_eq!(
            expand_tilde("relative"),
            std::path::PathBuf::from("relative")
        );
        // A `~` that is not the whole first segment is not the home directory.
        assert_eq!(expand_tilde("~user/x"), std::path::PathBuf::from("~user/x"));
    }
}

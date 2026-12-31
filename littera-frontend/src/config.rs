//! User configuration, read from the same TOML file as the rust build.
//!
//! Unknown keys are ignored (the rust build warns about them) and a missing
//! file means defaults, so a `config.toml` written for littera works here.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Font settings, mirroring `littera-config`'s `[font]` table.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct FontConfig {
    /// Fallback list; empty means the platform default list.
    pub family: Vec<String>,
    pub size: f32,
    /// Multiplier over the font's line box.
    pub line_height: f32,
}

impl Default for FontConfig {
    fn default() -> FontConfig {
        FontConfig {
            family: Vec::new(),
            size: 14.0,
            line_height: 1.25,
        }
    }
}

impl FontConfig {
    /// First family to ask for, or an empty string for the platform default.
    pub fn requested_family(&self) -> &str {
        self.family.first().map(|s| s.as_str()).unwrap_or("")
    }
}

/// Colors, parsed from the `[colors]` table like the rust build.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub foreground: String,
    pub background: String,
    pub cursor: String,
    pub selection: String,
    /// Optional 16-color overrides, `#rrggbb`.
    pub palette: Vec<String>,
}

impl Default for ThemeConfig {
    fn default() -> ThemeConfig {
        ThemeConfig {
            foreground: "#d8d8d8".into(),
            background: "#141416".into(),
            cursor: "#d8d8d8".into(),
            selection: "#3a4a6a".into(),
            palette: Vec::new(),
        }
    }
}

/// Window chrome, mirroring `littera-config`'s `[window]` table.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct WindowConfig {
    pub padding_x: f32,
    pub padding_y: f32,
}

impl Default for WindowConfig {
    fn default() -> WindowConfig {
        WindowConfig {
            padding_x: 8.0,
            padding_y: 8.0,
        }
    }
}

/// Cursor look, mirroring `littera-config`'s `[cursor]` table.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct CursorConfig {
    /// block | bar | underline
    pub style: String,
    pub blink: bool,
}

impl Default for CursorConfig {
    fn default() -> CursorConfig {
        CursorConfig {
            style: "block".into(),
            blink: false,
        }
    }
}

/// Bell behaviour, mirroring `littera-config`'s `[bell]` table.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct BellConfig {
    /// Shell command run when the bell rings; None disables it.
    pub command: Option<String>,
    /// Visual bell flash duration in milliseconds; 0 disables the flash.
    pub duration_ms: u64,
    pub color: String,
}

impl Default for BellConfig {
    fn default() -> BellConfig {
        BellConfig {
            command: None,
            duration_ms: 0,
            color: "#ffffff".into(),
        }
    }
}

/// Selection behaviour, mirroring `littera-config`'s `[selection]` table.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct SelectionConfig {
    /// Copy to the clipboard as soon as a selection is finished.
    pub save_to_clipboard: bool,
    /// Characters that split words on double click.
    pub semantic_escape_chars: String,
}

impl Default for SelectionConfig {
    fn default() -> SelectionConfig {
        SelectionConfig {
            save_to_clipboard: false,
            // Same default as the rust build.
            semantic_escape_chars: ",|`\\\"' ()[]{}<>\t".into(),
        }
    }
}

/// Runtime knobs that map onto frontend and core behaviour.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Config {
    pub font: FontConfig,
    #[serde(rename = "colors")]
    pub theme: ThemeConfig,
    pub window: WindowConfig,
    pub cursor: CursorConfig,
    /// Lines kept in the scrollback.
    pub scrollback: usize,
    /// Shell command; None means `$SHELL` or `/bin/sh`.
    pub shell: Option<String>,
    /// Ask before quitting while shells are still running.
    pub confirm_exit: bool,
    /// OSC 52 policy: "only_copy" | "disabled" | "copy_paste".
    pub osc52: String,
    /// `TERM` value handed to the shell.
    pub term: String,
    /// Lines scrolled per wheel notch.
    pub mouse: MouseConfig,
    pub selection: SelectionConfig,
    pub bell: BellConfig,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct MouseConfig {
    pub scroll_multiplier: u32,
}

impl Default for MouseConfig {
    fn default() -> MouseConfig {
        MouseConfig {
            scroll_multiplier: 3,
        }
    }
}

impl Default for Config {
    fn default() -> Config {
        Config {
            font: FontConfig::default(),
            theme: ThemeConfig::default(),
            window: WindowConfig::default(),
            cursor: CursorConfig::default(),
            scrollback: 10_000,
            shell: None,
            confirm_exit: true,
            osc52: "only_copy".into(),
            term: "xterm-256color".into(),
            mouse: MouseConfig::default(),
            selection: SelectionConfig::default(),
            bell: BellConfig::default(),
        }
    }
}

/// Path of the config file: `$LITTERA_CONFIG`, then the platform default.
pub fn default_path() -> Option<PathBuf> {
    if let Some(path) = non_empty_env("LITTERA_CONFIG") {
        return Some(path);
    }
    #[cfg(windows)]
    {
        let appdata = non_empty_env("APPDATA")?;
        Some(appdata.join("littera").join("config.toml"))
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = non_empty_env("XDG_CONFIG_HOME") {
            return Some(xdg.join("littera").join("config.toml"));
        }
        let home = non_empty_env("HOME")?;
        #[cfg(target_os = "macos")]
        {
            let mac_path = home
                .join("Library")
                .join("Application Support")
                .join("littera")
                .join("config.toml");
            if mac_path.exists() {
                return Some(mac_path);
            }
        }
        Some(home.join(".config").join("littera").join("config.toml"))
    }
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    match std::env::var_os(name) {
        Some(v) if !v.is_empty() => Some(PathBuf::from(v)),
        _ => None,
    }
}

/// Load a config file. Missing file means defaults; bad TOML is an error.
pub fn load(path: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Parse config text, clamping values into sane ranges.
pub fn parse(text: &str) -> Result<Config, String> {
    let mut cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
    if !cfg.font.size.is_finite() || cfg.font.size < 4.0 || cfg.font.size > 96.0 {
        cfg.font.size = 14.0;
    }
    if !cfg.font.line_height.is_finite() || cfg.font.line_height < 0.8 || cfg.font.line_height > 3.0
    {
        cfg.font.line_height = 1.25;
    }
    if cfg.scrollback > 1_000_000 {
        cfg.scrollback = 1_000_000;
    }
    if !matches!(cfg.osc52.as_str(), "only_copy" | "disabled" | "copy_paste") {
        cfg.osc52 = "only_copy".into();
    }
    if !cfg.window.padding_x.is_finite()
        || cfg.window.padding_x < 0.0
        || cfg.window.padding_x > 64.0
    {
        cfg.window.padding_x = 8.0;
    }
    if !cfg.window.padding_y.is_finite()
        || cfg.window.padding_y < 0.0
        || cfg.window.padding_y > 64.0
    {
        cfg.window.padding_y = 8.0;
    }
    let style = cfg.cursor.style.to_ascii_lowercase();
    cfg.cursor.style = match style.as_str() {
        "block" | "bar" | "underline" => style,
        _ => "block".into(),
    };
    Ok(cfg)
}

/// Load the config from its default location, falling back to defaults on any
/// problem (the error is returned for reporting, never fatal).
pub fn load_default() -> (Config, Vec<String>) {
    let Some(path) = default_path() else {
        return (Config::default(), Vec::new());
    };
    match load(&path) {
        Ok(cfg) => (cfg, Vec::new()),
        Err(message) => (
            Config::default(),
            vec![format!("config: {message}; using defaults")],
        ),
    }
}

/// Parse `#rrggbb` (or `#rgb`) into an RGB triple.
pub fn parse_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
    let expand = |s: &str| -> Option<u8> { u8::from_str_radix(s, 16).ok() };
    match hex.len() {
        3 => {
            let r = expand(&hex[0..1])?;
            let g = expand(&hex[1..2])?;
            let b = expand(&hex[2..3])?;
            Some([r * 17, g * 17, b * 17])
        }
        6 => Some([
            expand(&hex[0..2])?,
            expand(&hex[2..4])?,
            expand(&hex[4..6])?,
        ]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_the_file_is_missing() {
        let cfg = load(Path::new("/nonexistent/littera/config.toml")).unwrap();
        assert_eq!(cfg, Config::default());
        assert_eq!(cfg.font.size, 14.0);
        assert_eq!(cfg.scrollback, 10_000);
        assert!(cfg.confirm_exit);
    }

    #[test]
    fn parses_the_rust_build_config_shape() {
        let text = r##"
            scrollback = 5000
            shell = "/bin/bash"
            confirm_exit = false
            osc52 = "disabled"

            [font]
            family = ["JetBrains Mono", "monospace"]
            size = 16.0
            line_height = 1.3
            ligatures = false

            [colors]
            foreground = "#ffffff"
            background = "#000000"
            cursor = "#ffcc00"
            selection = "#334455"
            palette = ["#000000", "#cc0000"]

            [window]
            padding_x = 8.0
            padding_y = 8.0

            [mouse]
            scroll_multiplier = 5

            [vi]
            enabled = false
        "##;
        let cfg = parse(text).unwrap();
        assert_eq!(cfg.scrollback, 5000);
        assert_eq!(cfg.shell.as_deref(), Some("/bin/bash"));
        assert!(!cfg.confirm_exit);
        assert_eq!(cfg.osc52, "disabled");
        assert_eq!(cfg.font.family, vec!["JetBrains Mono", "monospace"]);
        assert_eq!(cfg.font.requested_family(), "JetBrains Mono");
        assert_eq!(cfg.font.size, 16.0);
        assert_eq!(cfg.theme.foreground, "#ffffff");
        assert_eq!(cfg.theme.selection, "#334455");
        assert_eq!(cfg.theme.palette.len(), 2);
        assert_eq!(cfg.mouse.scroll_multiplier, 5);
    }

    #[test]
    fn partial_config_keeps_defaults_for_missing_keys() {
        let cfg = parse("[font]\nsize = 18.0\n").unwrap();
        assert_eq!(cfg.font.size, 18.0);
        assert_eq!(cfg.font.line_height, 1.25);
        assert_eq!(cfg.theme.background, "#141416");
        assert_eq!(cfg.scrollback, 10_000);
    }

    #[test]
    fn bell_table_is_parsed_with_defaults() {
        let cfg = parse("").unwrap();
        assert_eq!(cfg.bell.duration_ms, 0);
        assert_eq!(cfg.bell.color, "#ffffff");
        assert!(cfg.bell.command.is_none());
        let custom =
            parse("[bell]\ncommand = \"paplay x.wav\"\nduration_ms = 120\ncolor = \"#ff0000\"\n")
                .unwrap();
        assert_eq!(custom.bell.command.as_deref(), Some("paplay x.wav"));
        assert_eq!(custom.bell.duration_ms, 120);
        assert_eq!(custom.bell.color, "#ff0000");
    }

    #[test]
    fn selection_save_to_clipboard_is_read() {
        assert!(!parse("").unwrap().selection.save_to_clipboard);
        let cfg = parse("[selection]\nsave_to_clipboard = true\n").unwrap();
        assert!(cfg.selection.save_to_clipboard);
        // The word separators default to the rust build's set.
        assert!(cfg.selection.semantic_escape_chars.contains(','));
        assert!(cfg.selection.semantic_escape_chars.contains('('));
        let custom = parse("[selection]\nsemantic_escape_chars = \" ,\"\n").unwrap();
        assert_eq!(custom.selection.semantic_escape_chars, " ,");
    }

    #[test]
    fn term_defaults_and_can_be_overridden() {
        assert_eq!(parse("").unwrap().term, "xterm-256color");
        let cfg = parse("term = \"xterm-kitty\"\n").unwrap();
        assert_eq!(cfg.term, "xterm-kitty");
    }

    #[test]
    fn window_and_cursor_tables_are_parsed() {
        let text = "[window]\npadding_x = 12.0\npadding_y = 4.0\n\n[cursor]\nstyle = \"Bar\"\nblink = true\n";
        let cfg = parse(text).unwrap();
        assert_eq!(cfg.window.padding_x, 12.0);
        assert_eq!(cfg.window.padding_y, 4.0);
        assert_eq!(cfg.cursor.style, "bar");
        assert!(cfg.cursor.blink);
    }

    #[test]
    fn bad_padding_and_cursor_style_fall_back_to_defaults() {
        let text =
            "[window]\npadding_x = -5.0\npadding_y = 500.0\n\n[cursor]\nstyle = \"spiral\"\n";
        let cfg = parse(text).unwrap();
        assert_eq!(cfg.window.padding_x, 8.0);
        assert_eq!(cfg.window.padding_y, 8.0);
        assert_eq!(cfg.cursor.style, "block");
        assert!(!cfg.cursor.blink);
    }

    #[test]
    fn out_of_range_values_are_clamped_or_reset() {
        let cfg =
            parse("scrollback = 99999999\n[font]\nsize = 400.0\nline_height = 0.1\n").unwrap();
        assert_eq!(cfg.font.size, 14.0);
        assert_eq!(cfg.font.line_height, 1.25);
        assert_eq!(cfg.scrollback, 1_000_000);
    }

    #[test]
    fn invalid_toml_is_an_error_not_a_panic() {
        assert!(parse("[font\nsize = 12").is_err());
    }

    #[test]
    fn colors_parse_three_and_six_digit_hex() {
        assert_eq!(parse_color("#ff8800"), Some([0xff, 0x88, 0x00]));
        assert_eq!(parse_color("ff8800"), Some([0xff, 0x88, 0x00]));
        assert_eq!(parse_color("#abc"), Some([0xaa, 0xbb, 0xcc]));
        assert_eq!(parse_color("nope"), None);
    }
}

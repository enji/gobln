//! TOML configuration and keybind parsing for `hob-wm`.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use xkeysym::Keysym;

/// Top-level `config.toml` structure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub layout: LayoutConfig,
    pub input: InputConfig,
    pub commands: CommandsConfig,
    pub rules: RulesConfig,
    pub keybinds: KeybindsConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            layout: LayoutConfig::default(),
            input: InputConfig::default(),
            commands: CommandsConfig::default(),
            rules: RulesConfig::default(),
            keybinds: KeybindsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutConfig {
    pub default_split_ratio: f64,
    pub new_window_order: Vec<PlacementSlot>,
    pub floating_default_size: [u32; 2],
    pub floating_return_target: String,
    pub keep_empty_panel: bool,
    /// Front -> Back order (reversed when compositing back-to-front).
    pub z_order: Vec<ZLayer>,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            default_split_ratio: 0.5,
            new_window_order: vec![
                PlacementSlot::Left,
                PlacementSlot::Right,
                PlacementSlot::RightTab,
            ],
            floating_default_size: [800, 600],
            floating_return_target: "right_current_tab".to_string(),
            keep_empty_panel: true,
            z_order: vec![
                ZLayer::FloatingChildren,
                ZLayer::Floating,
                ZLayer::ActivePanelChildren,
                ZLayer::InactivePanelChildren,
                ZLayer::Panels,
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementSlot {
    Left,
    Right,
    RightTab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZLayer {
    FloatingChildren,
    Floating,
    ActivePanelChildren,
    InactivePanelChildren,
    Panels,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    pub mod_key: String,
    pub middle_click_paste: bool,
    pub persist_clipboard: bool,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            mod_key: "super".to_string(),
            middle_click_paste: false,
            persist_clipboard: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandsConfig {
    pub terminal: String,
    pub launcher: String,
    pub screenshot_full: String,
    pub screenshot_window: String,
}

impl Default for CommandsConfig {
    fn default() -> Self {
        Self {
            terminal: "alacritty".to_string(),
            launcher: "fuzzel".to_string(),
            screenshot_full: "grim -".to_string(),
            screenshot_window: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RulesConfig {
    pub float: Vec<WindowRule>,
}

impl Default for RulesConfig {
    fn default() -> Self {
        Self {
            float: vec![
                WindowRule {
                    app_id: "crawl-tiles".to_string(),
                },
                WindowRule {
                    app_id: "RimWorld".to_string(),
                },
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRule {
    pub app_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindsConfig {
    pub toggle_fullscreen: String,
    pub focus_toggle_lr: String,
    pub focus_next_tab: String,
    pub focus_prev_tab: String,
    pub swap_tab_next: String,
    pub swap_tab_prev: String,
    pub move_to_other_panel: String,
    pub close_window: String,
    pub split_shrink: String,
    pub split_grow: String,
    pub spawn_terminal: String,
    pub spawn_launcher: String,
    pub reload_config: String,
    pub quit_wm: String,
}

impl Default for KeybindsConfig {
    fn default() -> Self {
        Self {
            toggle_fullscreen: "Mod+f".to_string(),
            focus_toggle_lr: "F14".to_string(),
            focus_next_tab: "Mod+Down".to_string(),
            focus_prev_tab: "Mod+Up".to_string(),
            swap_tab_next: "Mod+Shift+Down".to_string(),
            swap_tab_prev: "Mod+Shift+Up".to_string(),
            move_to_other_panel: "Mod+F14".to_string(),
            close_window: "F13".to_string(),
            split_shrink: "Mod+Alt+Left".to_string(),
            split_grow: "Mod+Alt+Right".to_string(),
            spawn_terminal: "Mod+Return".to_string(),
            spawn_launcher: "Mod+Space".to_string(),
            reload_config: "Mod+Shift+q".to_string(),
            quit_wm: "Mod+q".to_string(),
        }
    }
}

/// Action triggered by an intercepted WM keybind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WmAction {
    ToggleFullscreen,
    FocusToggleLr,
    FocusNextTab,
    FocusPrevTab,
    SwapTabNext,
    SwapTabPrev,
    MoveToOtherPanel,
    CloseWindow,
    SplitShrink,
    SplitGrow,
    SpawnTerminal,
    SpawnLauncher,
    ReloadConfig,
    QuitWm,
}

/// Active modifier state used for matching keybinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModState {
    pub super_key: bool,
    pub alt: bool,
    pub shift: bool,
    pub ctrl: bool,
}

/// Parsed single keybind combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyCombo {
    pub mod_key: bool,
    pub alt: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub keysym: u32,
}

impl KeyCombo {
    pub fn matches(&self, mod_name: &str, mods: ModState, keysym: u32) -> bool {
        let want_super = self.mod_key && !mod_name.eq_ignore_ascii_case("alt");
        let want_alt = self.alt || (self.mod_key && mod_name.eq_ignore_ascii_case("alt"));
        let sym_eq = if keysym == self.keysym {
            true
        } else {
            // Normalize ASCII case when Shift is held (e.g. `Q` vs `q`, `F` vs `f`).
            lower_ascii_keysym(keysym) == lower_ascii_keysym(self.keysym)
        };
        sym_eq
            && mods.super_key == want_super
            && mods.alt == want_alt
            && mods.shift == self.shift
            && mods.ctrl == self.ctrl
    }
}

fn lower_ascii_keysym(sym: u32) -> u32 {
    if (b'A' as u32..=b'Z' as u32).contains(&sym) {
        sym + 32
    } else {
        sym
    }
}

pub fn parse_key_combo(spec: &str) -> Result<KeyCombo, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("empty keybind specification".to_string());
    }
    let mut combo = KeyCombo {
        mod_key: false,
        alt: false,
        shift: false,
        ctrl: false,
        keysym: 0,
    };
    let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
    let (key_part, mod_parts) = parts
        .split_last()
        .ok_or_else(|| format!("invalid keybind `{spec}`"))?;
    for m in mod_parts {
        match m.to_ascii_lowercase().as_str() {
            "mod" | "super" | "logo" => combo.mod_key = true,
            "alt" => combo.alt = true,
            "shift" => combo.shift = true,
            "ctrl" | "control" => combo.ctrl = true,
            other => return Err(format!("unknown modifier `{other}` in keybind `{spec}`")),
        }
    }
    combo.keysym = parse_keysym(key_part)?;
    Ok(combo)
}

fn parse_keysym(name: &str) -> Result<u32, String> {
    let sym = match name.to_ascii_lowercase().as_str() {
        "return" | "enter" => Keysym::Return.raw(),
        "space" => Keysym::space.raw(),
        "up" => Keysym::Up.raw(),
        "down" => Keysym::Down.raw(),
        "left" => Keysym::Left.raw(),
        "right" => Keysym::Right.raw(),
        "escape" | "esc" => Keysym::Escape.raw(),
        "tab" => Keysym::Tab.raw(),
        "f1" => Keysym::F1.raw(),
        "f2" => Keysym::F2.raw(),
        "f3" => Keysym::F3.raw(),
        "f4" => Keysym::F4.raw(),
        "f5" => Keysym::F5.raw(),
        "f6" => Keysym::F6.raw(),
        "f7" => Keysym::F7.raw(),
        "f8" => Keysym::F8.raw(),
        "f9" => Keysym::F9.raw(),
        "f10" => Keysym::F10.raw(),
        "f11" => Keysym::F11.raw(),
        "f12" => Keysym::F12.raw(),
        "f13" => Keysym::F13.raw(),
        "f14" => Keysym::F14.raw(),
        "f15" => Keysym::F15.raw(),
        "f16" => Keysym::F16.raw(),
        other if other.len() == 1 => other.as_bytes()[0] as u32,
        other => return Err(format!("unknown keysym `{other}`")),
    };
    Ok(sym)
}

/// Compiled keybind table for fast lookup inside input handling.
#[derive(Debug, Clone)]
pub struct CompiledKeybinds {
    pub mod_key: String,
    entries: Vec<(KeyCombo, WmAction)>,
}

impl CompiledKeybinds {
    pub fn compile(cfg: &Config) -> Result<Self, String> {
        let kb = &cfg.keybinds;
        let pairs = [
            (&kb.toggle_fullscreen, WmAction::ToggleFullscreen),
            (&kb.focus_toggle_lr, WmAction::FocusToggleLr),
            (&kb.focus_next_tab, WmAction::FocusNextTab),
            (&kb.focus_prev_tab, WmAction::FocusPrevTab),
            (&kb.swap_tab_next, WmAction::SwapTabNext),
            (&kb.swap_tab_prev, WmAction::SwapTabPrev),
            (&kb.move_to_other_panel, WmAction::MoveToOtherPanel),
            (&kb.close_window, WmAction::CloseWindow),
            (&kb.split_shrink, WmAction::SplitShrink),
            (&kb.split_grow, WmAction::SplitGrow),
            (&kb.spawn_terminal, WmAction::SpawnTerminal),
            (&kb.spawn_launcher, WmAction::SpawnLauncher),
            (&kb.reload_config, WmAction::ReloadConfig),
            (&kb.quit_wm, WmAction::QuitWm),
        ];
        let mut entries = Vec::with_capacity(pairs.len());
        for (spec, action) in pairs {
            if spec.trim().is_empty() {
                continue;
            }
            entries.push((parse_key_combo(spec)?, action));
        }
        Ok(Self {
            mod_key: cfg.input.mod_key.clone(),
            entries,
        })
    }

    pub fn match_action(&self, mods: ModState, keysym: u32) -> Option<WmAction> {
        self.entries
            .iter()
            .find(|(combo, _)| combo.matches(&self.mod_key, mods, keysym))
            .map(|(_, action)| *action)
    }
}

/// Returns the default user config path: `~/.config/hob-wm/config.toml`.
pub fn default_config_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("hob-wm").join("config.toml"));
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config").join("hob-wm").join("config.toml"))
}

/// Loads `config.toml` from `path`, falling back to compiled-in defaults if missing.
pub fn load_config_from_path(path: Option<&PathBuf>) -> Result<Config, String> {
    let Some(path) = path else {
        return Ok(Config::default());
    };
    if !path.exists() {
        return Ok(Config::default());
    }
    let content = fs::read_to_string(path)
        .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
    parse_config_str(&content)
}

pub fn parse_config_str(src: &str) -> Result<Config, String> {
    let cfg: Config = toml::from_str(src).map_err(|e| format!("invalid config.toml: {e}"))?;
    // Validate keybinds eagerly so reload rejects broken specs before swapping.
    let _ = CompiledKeybinds::compile(&cfg)?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_and_keybinds_parse_and_match() {
        let cfg = Config::default();
        assert_eq!(cfg.layout.default_split_ratio, 0.5);
        assert!(cfg.layout.keep_empty_panel);
        assert_eq!(cfg.keybinds.quit_wm, "Mod+q");
        assert_eq!(cfg.keybinds.reload_config, "Mod+Shift+q");
        assert_eq!(cfg.rules.float.len(), 2);

        let compiled = CompiledKeybinds::compile(&cfg).unwrap();
        assert_eq!(
            compiled.match_action(
                ModState {
                    super_key: true,
                    ..ModState::default()
                },
                b'q' as u32
            ),
            Some(WmAction::QuitWm)
        );
        assert_eq!(
            compiled.match_action(
                ModState {
                    super_key: true,
                    shift: true,
                    ..ModState::default()
                },
                b'Q' as u32
            ),
            Some(WmAction::ReloadConfig)
        );
        assert_eq!(
            compiled.match_action(ModState::default(), Keysym::F13.raw()),
            Some(WmAction::CloseWindow)
        );
        assert_eq!(
            compiled.match_action(ModState::default(), Keysym::F14.raw()),
            Some(WmAction::FocusToggleLr)
        );
        assert_eq!(
            compiled.match_action(
                ModState {
                    super_key: true,
                    ..ModState::default()
                },
                Keysym::F14.raw()
            ),
            Some(WmAction::MoveToOtherPanel)
        );
    }

    #[test]
    fn partial_toml_override_and_invalid_reload_rejection() {
        let src = r#"
[layout]
default_split_ratio = 0.65
z_order = ["floating", "panels", "floating_children", "active_panel_children", "inactive_panel_children"]

[input]
mod_key = "alt"

[keybinds]
quit_wm = "Mod+q"
reload_config = "Mod+Shift+q"
"#;
        let cfg = parse_config_str(src).unwrap();
        assert_eq!(cfg.layout.default_split_ratio, 0.65);
        assert_eq!(cfg.layout.z_order[0], ZLayer::Floating);
        assert_eq!(cfg.input.mod_key, "alt");
        let compiled = CompiledKeybinds::compile(&cfg).unwrap();
        assert_eq!(
            compiled.match_action(
                ModState {
                    alt: true,
                    ..ModState::default()
                },
                b'q' as u32
            ),
            Some(WmAction::QuitWm)
        );

        assert!(parse_config_str("[layout]\ndefault_split_ratio = \"bad\"").is_err());
        assert!(parse_config_str("[keybinds]\nquit_wm = \"Mod+NoSuchKey\"").is_err());
    }
}

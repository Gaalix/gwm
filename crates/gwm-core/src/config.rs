//! Pure configuration schema (`config.toml`), keybinding matching, and static window rules.

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::geometry::{NormalizedRect, SnapPreset};
use crate::memory::PersistedMode;

/// Named shell commands referenced by built-in keybindings.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandConfig {
    /// Application launcher HUD command (bound to `Super+Space` by default).
    pub launcher: String,
    /// Window switcher / quick action palette command (bound to `Super+Shift+Space` by default).
    pub palette: String,
    /// Default terminal emulator command (bound to `Super+Return` by default).
    pub terminal: String,
}

impl Default for CommandConfig {
    fn default() -> Self {
        Self {
            launcher: String::from("fuzzel"),
            palette: String::from("gwm-palette.sh"),
            terminal: String::from("foot"),
        }
    }
}

/// Pointer acceleration profile passed to `libinput`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccelProfile {
    /// Raw 1:1 unaccelerated pointer motion (default for precision desktop & gaming).
    #[default]
    Flat,
    /// Dynamic speed-dependent pointer acceleration.
    Adaptive,
}

/// Live-reloadable `libinput` pointer and XKB keyboard settings under `[input]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    /// Pointer acceleration profile (`"flat"` default, or `"adaptive"`).
    pub accel_profile: AccelProfile,
    /// Pointer speed in `libinput`'s `[-1.0, 1.0]` range (`0.0` default).
    pub pointer_speed: f64,
    /// Invert scroll axis direction when `true` (`false` default).
    pub natural_scroll: bool,
    /// XKB keyboard layout(s), e.g. `"us"` or `"us,il"` (empty string uses system default).
    pub xkb_layout: String,
    /// Optional XKB layout variant, e.g. `"intl"` (empty string uses layout default).
    pub xkb_variant: String,
    /// Optional comma-separated XKB options, e.g. `"caps:escape"`.
    pub xkb_options: Option<String>,
    /// Keyboard repeat delay in milliseconds (`200` default).
    pub repeat_delay: i32,
    /// Keyboard repeat rate in keys per second (`25` default).
    pub repeat_rate: i32,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            accel_profile: AccelProfile::Flat,
            pointer_speed: 0.0,
            natural_scroll: false,
            xkb_layout: String::new(),
            xkb_variant: String::new(),
            xkb_options: None,
            repeat_delay: 200,
            repeat_rate: 25,
        }
    }
}

impl InputConfig {
    /// Returns [`Self::pointer_speed`] clamped to `libinput`'s valid `[-1.0, 1.0]` range
    /// (falling back to `0.0` if non-finite).
    #[must_use]
    pub fn clamped_pointer_speed(&self) -> f64 {
        if self.pointer_speed.is_finite() {
            self.pointer_speed.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Idle power-management settings under `[idle]`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IdleConfig {
    /// Seconds of input inactivity before parking outputs via DPMS (`None` disables auto-DPMS).
    pub dpms_timeout_secs: Option<u64>,
}

impl IdleConfig {
    /// Returns the active DPMS idle timeout in seconds, treating `Some(0)` as disabled (`None`).
    #[must_use]
    pub const fn effective_dpms_timeout_secs(&self) -> Option<u64> {
        match self.dpms_timeout_secs {
            Some(secs) if secs > 0 => Some(secs),
            _ => None,
        }
    }
}

/// Keyboard modifier keys supported in [`KeybindingSpec`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modifier {
    /// Super / Meta / Logo modifier key.
    #[serde(alias = "Super", alias = "logo", alias = "meta")]
    Super,
    /// Shift modifier key.
    #[serde(alias = "Shift")]
    Shift,
    /// Alt / Mod1 modifier key.
    #[serde(alias = "Alt", alias = "mod1")]
    Alt,
    /// Control modifier key.
    #[serde(alias = "Ctrl", alias = "control", alias = "Control")]
    Ctrl,
}

/// Compact bitmask of currently pressed modifiers for zero-allocation keybinding matching.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct ModifierFlags(u8);

impl ModifierFlags {
    /// No modifiers pressed.
    pub const NONE: Self = Self(0);
    /// Super / Logo modifier bit.
    pub const SUPER: Self = Self(1 << 0);
    /// Shift modifier bit.
    pub const SHIFT: Self = Self(1 << 1);
    /// Alt / Mod1 modifier bit.
    pub const ALT: Self = Self(1 << 2);
    /// Control modifier bit.
    pub const CTRL: Self = Self(1 << 3);

    /// Combines two modifier flag sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `true` if every bit in `flag` is set in `self`.
    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    /// Conditionally sets [`Self::SUPER`].
    #[must_use]
    pub const fn with_super(self, active: bool) -> Self {
        if active {
            self.union(Self::SUPER)
        } else {
            self
        }
    }

    /// Conditionally sets [`Self::SHIFT`].
    #[must_use]
    pub const fn with_shift(self, active: bool) -> Self {
        if active {
            self.union(Self::SHIFT)
        } else {
            self
        }
    }

    /// Conditionally sets [`Self::ALT`].
    #[must_use]
    pub const fn with_alt(self, active: bool) -> Self {
        if active { self.union(Self::ALT) } else { self }
    }

    /// Conditionally sets [`Self::CTRL`].
    #[must_use]
    pub const fn with_ctrl(self, active: bool) -> Self {
        if active { self.union(Self::CTRL) } else { self }
    }

    /// Builds a bitmask from a slice of [`Modifier`] values.
    #[must_use]
    pub fn from_modifiers(modifiers: &[Modifier]) -> Self {
        let mut bits = 0_u8;
        for modifier in modifiers {
            bits |= match modifier {
                Modifier::Super => Self::SUPER.0,
                Modifier::Shift => Self::SHIFT.0,
                Modifier::Alt => Self::ALT.0,
                Modifier::Ctrl => Self::CTRL.0,
            };
        }
        Self(bits)
    }
}

/// Typed compositor action executed when a [`KeybindingSpec`] matches.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyAction {
    /// Launch `commands.launcher` (`Super+Space`).
    SpawnLauncher,
    /// Launch `commands.palette` (`Super+Shift+Space`).
    SpawnPalette,
    /// Launch `commands.terminal` (`Super+Return`).
    SpawnTerminal,
    /// Spawn an arbitrary shell command string.
    Spawn(String),
    /// Cycle keyboard focus forward in MRU order (`Alt+Tab`).
    FocusNext,
    /// Cycle keyboard focus backward in MRU order (`Alt+Shift+Tab`).
    FocusPrev,
    /// Atomically swap all windows between primary and secondary outputs (`Super+S`, `Super+Tab`).
    SwapOutputs,
    /// Move the focused window to the other monitor (`Super+O`).
    MoveToOtherOutput,
    /// Toggle maximized state on the focused window (`Super+M`).
    ToggleMaximize,
    /// Toggle fullscreen state on the focused window (`Super+F`).
    ToggleFullscreen,
    /// Snap the focused window to a [`SnapPreset`] (`Super+1..4`).
    Snap(SnapPreset),
    /// Request the focused window to close (`Super+Q`).
    CloseFocused,
    /// Cleanly shut down the compositor (`Super+Shift+Q`).
    Quit,
    /// Live-reload `config.toml` (`Super+Shift+R`).
    ReloadConfig,
    /// Toggle display power (DPMS sleep/wake) without altering window layout.
    DpmsToggle,
}

/// Single keybinding rule mapping modifiers + key name to a [`KeyAction`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KeybindingSpec {
    /// Required modifiers for this binding (e.g. `["super"]`, `["alt", "shift"]`).
    #[serde(default)]
    pub modifiers: Vec<Modifier>,
    /// Case-insensitive key name (e.g. `"Space"`, `"Return"`, `"Tab"`, `"s"`, `"1"`, `"q"`).
    pub key: String,
    /// Action triggered when this binding matches.
    pub action: KeyAction,
}

impl KeybindingSpec {
    /// Convenience constructor for building a [`KeybindingSpec`].
    #[must_use]
    pub fn new(
        modifiers: impl Into<Vec<Modifier>>,
        key: impl Into<String>,
        action: KeyAction,
    ) -> Self {
        Self {
            modifiers: modifiers.into(),
            key: key.into(),
            action,
        }
    }

    /// Returns `true` if `mods` and `key_name` match this binding (zero heap allocations).
    #[must_use]
    pub fn matches(&self, mods: ModifierFlags, key_name: &str) -> bool {
        if ModifierFlags::from_modifiers(&self.modifiers) != mods {
            return false;
        }
        canonical_key_alias(&self.key).eq_ignore_ascii_case(canonical_key_alias(key_name))
    }
}

/// Normalizes common XKB key aliases (such as `ISO_Left_Tab` -> `Tab`) without allocating.
fn canonical_key_alias(key: &str) -> &str {
    if key.eq_ignore_ascii_case("iso_left_tab") {
        "tab"
    } else if key.eq_ignore_ascii_case("enter") || key.eq_ignore_ascii_case("kp_enter") {
        "return"
    } else if key.eq_ignore_ascii_case("esc") {
        "escape"
    } else if key == " " {
        "space"
    } else {
        key
    }
}

/// Flat presentation mode enum for ergonomic TOML `[[window_rules]]` entries.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleMode {
    /// Free-floating window.
    Floating,
    /// Maximized inside the target output's `usable_bounds`.
    Maximized,
    /// Left 65% pane of a 65/35 developer split.
    #[serde(alias = "dev-split-left")]
    DevSplitLeft,
    /// Right 35% pane of a 65/35 developer split.
    #[serde(alias = "dev-split-right")]
    DevSplitRight,
    /// Left 50% pane of a 50/50 split.
    #[serde(alias = "half-left")]
    HalfLeft,
    /// Right 50% pane of a 50/50 split.
    #[serde(alias = "half-right")]
    HalfRight,
}

impl RuleMode {
    /// Converts this rule mode into a [`PersistedMode`].
    #[must_use]
    pub const fn to_persisted_mode(self) -> PersistedMode {
        match self {
            Self::Floating => PersistedMode::Floating,
            Self::Maximized => PersistedMode::Maximized,
            Self::DevSplitLeft => PersistedMode::Snapped(SnapPreset::DevSplitLeft),
            Self::DevSplitRight => PersistedMode::Snapped(SnapPreset::DevSplitRight),
            Self::HalfLeft => PersistedMode::Snapped(SnapPreset::HalfLeft),
            Self::HalfRight => PersistedMode::Snapped(SnapPreset::HalfRight),
        }
    }
}

/// Static per-application placement rule configured under `[[window_rules]]` in `config.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowRule {
    /// Exact (ASCII case-insensitive) Wayland `app_id` to match.
    pub app_id: String,
    /// Optional case-insensitive substring that must appear in the window title.
    #[serde(default)]
    pub title_contains: Option<String>,
    /// Optional target output selector (`"primary"`, `"secondary"`, connector name, or `EDID`).
    #[serde(default)]
    pub output: Option<String>,
    /// Optional presentation mode (defaults to floating if omitted).
    #[serde(default)]
    pub mode: Option<RuleMode>,
    /// Optional normalized floating rectangle (`x_pct`, `y_pct`, `w_pct`, `h_pct`).
    #[serde(default)]
    pub rect: Option<NormalizedRect>,
    /// When `false` (default), this rule always overrides `window_memory.json`.
    /// When `true`, this rule acts only as an initial seed until a memory entry exists.
    #[serde(default)]
    pub remember: bool,
}

impl WindowRule {
    /// Returns `true` if this rule matches the given window `app_id` and `title`.
    #[must_use]
    pub fn matches(&self, app_id: Option<&str>, title: Option<&str>) -> bool {
        let Some(candidate_app_id) = app_id else {
            return false;
        };
        if !self.app_id.eq_ignore_ascii_case(candidate_app_id) {
            return false;
        }
        if let Some(needle) = &self.title_contains {
            let Some(candidate_title) = title else {
                return false;
            };
            if !candidate_title
                .to_lowercase()
                .contains(&needle.to_lowercase())
            {
                return false;
            }
        }
        true
    }
}

/// Top-level `gwm` configuration parsed from `config.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GwmConfig {
    /// Named commands invoked by launcher/palette/terminal keybindings.
    pub commands: CommandConfig,
    /// Pointer and keyboard input settings (`libinput` + XKB).
    #[serde(default)]
    pub input: InputConfig,
    /// Idle power-management settings (built-in DPMS timeout).
    #[serde(default)]
    pub idle: IdleConfig,
    /// Ordered list of active keybindings.
    #[serde(default = "default_keybindings")]
    pub keybindings: Vec<KeybindingSpec>,
    /// Shell commands launched on compositor startup (disabled by default in `--winit`).
    pub autostart: Vec<String>,
    /// Static per-app placement rules evaluated before `window_memory.json`.
    pub window_rules: Vec<WindowRule>,
}

impl Default for GwmConfig {
    fn default() -> Self {
        Self {
            commands: CommandConfig::default(),
            input: InputConfig::default(),
            idle: IdleConfig::default(),
            keybindings: default_keybindings(),
            autostart: Vec::new(),
            window_rules: Vec::new(),
        }
    }
}

impl GwmConfig {
    /// Parses a [`GwmConfig`] from a TOML string, filling omitted fields from [`Self::default`].
    pub fn from_toml_str(input: &str) -> Result<Self, CoreError> {
        toml::from_str(input).map_err(|err| CoreError::ConfigParse(err.to_string()))
    }

    /// Serializes this [`GwmConfig`] to a pretty TOML string.
    pub fn to_toml_string(&self) -> Result<String, CoreError> {
        toml::to_string_pretty(self).map_err(|err| CoreError::ConfigSerialize(err.to_string()))
    }

    /// Returns the first [`WindowRule`] matching `(app_id, title)`, if any.
    #[must_use]
    pub fn matching_rule(&self, app_id: Option<&str>, title: Option<&str>) -> Option<&WindowRule> {
        self.window_rules
            .iter()
            .find(|rule| rule.matches(app_id, title))
    }

    /// Returns the first [`KeyAction`] whose [`KeybindingSpec`] matches `(mods, key_name)`.
    #[must_use]
    pub fn match_keybinding(&self, mods: ModifierFlags, key_name: &str) -> Option<&KeyAction> {
        self.keybindings
            .iter()
            .find(|spec| spec.matches(mods, key_name))
            .map(|spec| &spec.action)
    }

    /// Resolves a spawn-oriented [`KeyAction`] into its concrete command string.
    #[must_use]
    pub fn resolve_spawn_command<'a>(&'a self, action: &'a KeyAction) -> Option<&'a str> {
        match action {
            KeyAction::SpawnLauncher => Some(self.commands.launcher.as_str()),
            KeyAction::SpawnPalette => Some(self.commands.palette.as_str()),
            KeyAction::SpawnTerminal => Some(self.commands.terminal.as_str()),
            KeyAction::Spawn(cmd) => Some(cmd.as_str()),
            KeyAction::FocusNext
            | KeyAction::FocusPrev
            | KeyAction::SwapOutputs
            | KeyAction::MoveToOtherOutput
            | KeyAction::ToggleMaximize
            | KeyAction::ToggleFullscreen
            | KeyAction::Snap(_)
            | KeyAction::CloseFocused
            | KeyAction::Quit
            | KeyAction::ReloadConfig
            | KeyAction::DpmsToggle => None,
        }
    }
}

/// Built-in default keybindings shipped with [`GwmConfig::default`].
#[must_use]
pub fn default_keybindings() -> Vec<KeybindingSpec> {
    vec![
        KeybindingSpec::new([Modifier::Super], "Space", KeyAction::SpawnLauncher),
        KeybindingSpec::new(
            [Modifier::Super, Modifier::Shift],
            "Space",
            KeyAction::SpawnPalette,
        ),
        KeybindingSpec::new([Modifier::Super], "Return", KeyAction::SpawnTerminal),
        KeybindingSpec::new([Modifier::Alt], "Tab", KeyAction::FocusNext),
        KeybindingSpec::new(
            [Modifier::Alt, Modifier::Shift],
            "Tab",
            KeyAction::FocusPrev,
        ),
        KeybindingSpec::new([Modifier::Super], "s", KeyAction::SwapOutputs),
        KeybindingSpec::new([Modifier::Super], "Tab", KeyAction::SwapOutputs),
        KeybindingSpec::new([Modifier::Super], "o", KeyAction::MoveToOtherOutput),
        KeybindingSpec::new([Modifier::Super], "m", KeyAction::ToggleMaximize),
        KeybindingSpec::new([Modifier::Super], "f", KeyAction::ToggleFullscreen),
        KeybindingSpec::new(
            [Modifier::Super],
            "1",
            KeyAction::Snap(SnapPreset::DevSplitLeft),
        ),
        KeybindingSpec::new(
            [Modifier::Super],
            "2",
            KeyAction::Snap(SnapPreset::DevSplitRight),
        ),
        KeybindingSpec::new(
            [Modifier::Super],
            "3",
            KeyAction::Snap(SnapPreset::HalfLeft),
        ),
        KeybindingSpec::new(
            [Modifier::Super],
            "4",
            KeyAction::Snap(SnapPreset::HalfRight),
        ),
        KeybindingSpec::new([Modifier::Super], "q", KeyAction::CloseFocused),
        KeybindingSpec::new([Modifier::Super, Modifier::Shift], "q", KeyAction::Quit),
        KeybindingSpec::new(
            [Modifier::Super, Modifier::Shift],
            "r",
            KeyAction::ReloadConfig,
        ),
    ]
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use super::*;

    #[test]
    fn default_config_contains_all_required_keybindings() {
        let cfg = GwmConfig::default();

        let sup = ModifierFlags::SUPER;
        let sup_shift = ModifierFlags::SUPER.union(ModifierFlags::SHIFT);
        let alt = ModifierFlags::ALT;
        let alt_shift = ModifierFlags::ALT.union(ModifierFlags::SHIFT);

        assert_eq!(
            cfg.match_keybinding(sup, "space"),
            Some(&KeyAction::SpawnLauncher)
        );
        assert_eq!(
            cfg.match_keybinding(sup_shift, "Space"),
            Some(&KeyAction::SpawnPalette)
        );
        assert_eq!(
            cfg.match_keybinding(sup, "Return"),
            Some(&KeyAction::SpawnTerminal)
        );
        assert_eq!(
            cfg.match_keybinding(alt, "Tab"),
            Some(&KeyAction::FocusNext)
        );
        // XKB reports Shift+Tab as ISO_Left_Tab.
        assert_eq!(
            cfg.match_keybinding(alt_shift, "ISO_Left_Tab"),
            Some(&KeyAction::FocusPrev)
        );
        assert_eq!(
            cfg.match_keybinding(sup, "s"),
            Some(&KeyAction::SwapOutputs)
        );
        assert_eq!(
            cfg.match_keybinding(sup, "Tab"),
            Some(&KeyAction::SwapOutputs)
        );
        assert_eq!(
            cfg.match_keybinding(sup, "o"),
            Some(&KeyAction::MoveToOtherOutput)
        );
        assert_eq!(
            cfg.match_keybinding(sup, "m"),
            Some(&KeyAction::ToggleMaximize)
        );
        assert_eq!(
            cfg.match_keybinding(sup, "f"),
            Some(&KeyAction::ToggleFullscreen)
        );
        assert_eq!(
            cfg.match_keybinding(sup, "1"),
            Some(&KeyAction::Snap(SnapPreset::DevSplitLeft))
        );
        assert_eq!(
            cfg.match_keybinding(sup, "2"),
            Some(&KeyAction::Snap(SnapPreset::DevSplitRight))
        );
        assert_eq!(
            cfg.match_keybinding(sup, "3"),
            Some(&KeyAction::Snap(SnapPreset::HalfLeft))
        );
        assert_eq!(
            cfg.match_keybinding(sup, "4"),
            Some(&KeyAction::Snap(SnapPreset::HalfRight))
        );
        assert_eq!(
            cfg.match_keybinding(sup, "q"),
            Some(&KeyAction::CloseFocused)
        );
        assert_eq!(cfg.match_keybinding(sup_shift, "Q"), Some(&KeyAction::Quit));
        assert_eq!(
            cfg.match_keybinding(sup_shift, "r"),
            Some(&KeyAction::ReloadConfig)
        );

        assert_eq!(
            cfg.resolve_spawn_command(&KeyAction::SpawnLauncher),
            Some("fuzzel")
        );
        assert_eq!(
            cfg.resolve_spawn_command(&KeyAction::SpawnTerminal),
            Some("foot")
        );
    }

    #[test]
    fn toml_parsing_and_roundtrip_preserve_full_schema() {
        let toml_src = r#"
autostart = [
    "waybar -c configs/waybar/config.jsonc -s configs/waybar/style.css",
    "mako -c configs/mako/config",
]

[commands]
launcher = "fuzzel --config configs/fuzzel/fuzzel.ini"
palette = "configs/scripts/gwm-palette.sh"
terminal = "foot"

[[keybindings]]
modifiers = ["super"]
key = "Space"
action = "spawn_launcher"

[[keybindings]]
modifiers = ["super"]
key = "1"
action = { snap = "dev_split_left" }

[[keybindings]]
modifiers = ["super", "shift"]
key = "p"
action = { spawn = "wl-copy hello" }

[[window_rules]]
app_id = "discord"
output = "HDMI-A-1"
mode = "maximized"
remember = false

[[window_rules]]
app_id = "code"
title_contains = "gwm"
output = "DP-1"
mode = "dev_split_left"
remember = true
rect = { x_pct = 0.05, y_pct = 0.05, w_pct = 0.65, h_pct = 0.90 }
"#;

        let parsed = GwmConfig::from_toml_str(toml_src).unwrap();
        assert_eq!(parsed.autostart.len(), 2);
        assert_eq!(
            parsed.commands.launcher,
            "fuzzel --config configs/fuzzel/fuzzel.ini"
        );
        assert_eq!(parsed.keybindings.len(), 3);
        assert_eq!(
            parsed.keybindings[1].action,
            KeyAction::Snap(SnapPreset::DevSplitLeft)
        );
        assert_eq!(
            parsed.keybindings[2].action,
            KeyAction::Spawn(String::from("wl-copy hello"))
        );
        assert_eq!(parsed.window_rules.len(), 2);
        assert_eq!(
            parsed.window_rules[1].rect,
            Some(NormalizedRect::new(0.05, 0.05, 0.65, 0.90))
        );

        let serialized = parsed.to_toml_string().unwrap();
        let reparsed = GwmConfig::from_toml_str(&serialized).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn partial_toml_inherits_default_commands_and_keybindings() {
        let partial = r#"
[commands]
terminal = "ghostty"

[[window_rules]]
app_id = "spotify"
output = "secondary"
mode = "maximized"
"#;
        let parsed = GwmConfig::from_toml_str(partial).unwrap();
        assert_eq!(parsed.commands.terminal, "ghostty");
        assert_eq!(parsed.commands.launcher, "fuzzel");
        assert_eq!(parsed.keybindings, default_keybindings());
        assert_eq!(parsed.window_rules.len(), 1);
    }

    #[test]
    fn invalid_toml_returns_typed_config_parse_error() {
        let err = GwmConfig::from_toml_str("keybindings = [not valid").unwrap_err();
        assert!(matches!(err, CoreError::ConfigParse(_)));
    }

    #[test]
    fn window_rule_matching_respects_app_id_and_title_contains() {
        let cfg = GwmConfig {
            window_rules: vec![
                WindowRule {
                    app_id: String::from("firefox"),
                    title_contains: Some(String::from("Picture-in-Picture")),
                    output: Some(String::from("HDMI-A-1")),
                    mode: Some(RuleMode::Floating),
                    rect: None,
                    remember: false,
                },
                WindowRule {
                    app_id: String::from("firefox"),
                    title_contains: None,
                    output: Some(String::from("DP-1")),
                    mode: Some(RuleMode::Maximized),
                    rect: None,
                    remember: true,
                },
            ],
            ..GwmConfig::default()
        };

        let pip = cfg
            .matching_rule(Some("Firefox"), Some("My Video - picture-in-picture"))
            .unwrap();
        assert_eq!(pip.output.as_deref(), Some("HDMI-A-1"));
        assert_eq!(pip.mode, Some(RuleMode::Floating));

        let regular = cfg
            .matching_rule(Some("firefox"), Some("Rust Docs"))
            .unwrap();
        assert_eq!(regular.output.as_deref(), Some("DP-1"));
        assert_eq!(regular.mode, Some(RuleMode::Maximized));

        assert!(cfg.matching_rule(None, Some("Rust Docs")).is_none());
        assert!(cfg.matching_rule(Some("foot"), None).is_none());
    }

    #[test]
    fn input_and_idle_defaults_are_safe_and_backward_compatible() {
        let cfg = GwmConfig::default();
        assert_eq!(cfg.input.accel_profile, AccelProfile::Flat);
        assert_eq!(cfg.input.pointer_speed.to_bits(), 0.0_f64.to_bits());
        assert!(!cfg.input.natural_scroll);
        assert_eq!(cfg.input.xkb_layout, "");
        assert_eq!(cfg.input.xkb_variant, "");
        assert!(cfg.input.xkb_options.is_none());
        assert_eq!(cfg.input.repeat_delay, 200);
        assert_eq!(cfg.input.repeat_rate, 25);
        assert_eq!(cfg.idle.dpms_timeout_secs, None);
        assert_eq!(cfg.idle.effective_dpms_timeout_secs(), None);

        // Legacy TOML files without [input] or [idle] deserialize cleanly with defaults.
        let legacy_toml = r#"
[commands]
terminal = "foot"
"#;
        let parsed = GwmConfig::from_toml_str(legacy_toml).unwrap();
        assert_eq!(parsed.input, InputConfig::default());
        assert_eq!(parsed.idle, IdleConfig::default());
    }

    #[test]
    fn input_idle_and_dpms_toggle_toml_roundtrip() {
        let toml_src = r#"
[input]
accel_profile = "adaptive"
pointer_speed = -0.35
natural_scroll = true
xkb_layout = "us,il"
xkb_variant = "intl"
xkb_options = "grp:alt_shift_toggle,caps:escape"
repeat_delay = 180
repeat_rate = 35

[idle]
dpms_timeout_secs = 600

[[keybindings]]
modifiers = ["super", "shift"]
key = "p"
action = "dpms_toggle"
"#;

        let parsed = GwmConfig::from_toml_str(toml_src).unwrap();
        assert_eq!(parsed.input.accel_profile, AccelProfile::Adaptive);
        assert!((parsed.input.pointer_speed - (-0.35)).abs() < f64::EPSILON);
        assert!(parsed.input.natural_scroll);
        assert_eq!(parsed.input.xkb_layout, "us,il");
        assert_eq!(parsed.input.xkb_variant, "intl");
        assert_eq!(
            parsed.input.xkb_options.as_deref(),
            Some("grp:alt_shift_toggle,caps:escape")
        );
        assert_eq!(parsed.input.repeat_delay, 180);
        assert_eq!(parsed.input.repeat_rate, 35);
        assert_eq!(parsed.idle.dpms_timeout_secs, Some(600));
        assert_eq!(parsed.idle.effective_dpms_timeout_secs(), Some(600));

        let sup_shift = ModifierFlags::SUPER.union(ModifierFlags::SHIFT);
        assert_eq!(
            parsed.match_keybinding(sup_shift, "p"),
            Some(&KeyAction::DpmsToggle)
        );
        assert_eq!(parsed.resolve_spawn_command(&KeyAction::DpmsToggle), None);

        let serialized = parsed.to_toml_string().unwrap();
        let reparsed = GwmConfig::from_toml_str(&serialized).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn partial_input_and_idle_sections_fill_missing_fields_from_defaults() {
        let partial = r#"
[input]
pointer_speed = 0.25
xkb_layout = "us"

[idle]
dpms_timeout_secs = 0
"#;
        let parsed = GwmConfig::from_toml_str(partial).unwrap();
        assert_eq!(parsed.input.accel_profile, AccelProfile::Flat);
        assert!((parsed.input.pointer_speed - 0.25).abs() < f64::EPSILON);
        assert!(!parsed.input.natural_scroll);
        assert_eq!(parsed.input.xkb_layout, "us");
        assert_eq!(parsed.input.xkb_variant, "");
        assert!(parsed.input.xkb_options.is_none());
        assert_eq!(parsed.input.repeat_delay, 200);
        assert_eq!(parsed.input.repeat_rate, 25);
        assert_eq!(parsed.idle.dpms_timeout_secs, Some(0));
        assert_eq!(parsed.idle.effective_dpms_timeout_secs(), None);
    }

    #[test]
    fn pointer_speed_clamping_handles_bounds_and_non_finite() {
        let high = InputConfig {
            pointer_speed: 2.5,
            ..InputConfig::default()
        };
        assert!((high.clamped_pointer_speed() - 1.0).abs() < f64::EPSILON);

        let low = InputConfig {
            pointer_speed: -3.0,
            ..InputConfig::default()
        };
        assert!((low.clamped_pointer_speed() - (-1.0)).abs() < f64::EPSILON);

        let nan = InputConfig {
            pointer_speed: f64::NAN,
            ..InputConfig::default()
        };
        assert_eq!(nan.clamped_pointer_speed().to_bits(), 0.0_f64.to_bits());

        let inf = InputConfig {
            pointer_speed: f64::INFINITY,
            ..InputConfig::default()
        };
        assert_eq!(inf.clamped_pointer_speed().to_bits(), 0.0_f64.to_bits());
    }
}

//! Pure configuration schema (`config.toml`), keybinding matching, and static window rules.

use serde::{Deserialize, Serialize};

use crate::color::HdrConfig;
use crate::error::CoreError;
use crate::geometry::{NormalizedRect, SnapPreset};
use crate::ids::MonitorRole;
use crate::ipc::OverlayKind;
use crate::memory::PersistedMode;

/// Default manual screen-lock command preferring `hyprlock` with `swaylock` fallback.
///
/// Strictly manual-only: `gwm` NEVER invokes this command automatically from idle or suspend.
pub const DEFAULT_LOCK_COMMAND: &str =
    "command -v hyprlock >/dev/null 2>&1 && exec hyprlock || exec swaylock";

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
    /// Manual screen-lock command (`ext-session-lock-v1` client such as `hyprlock` or `swaylock`).
    ///
    /// Strictly manual-only: never triggered automatically by any idle timer or suspend hook.
    pub lock: String,
}

impl Default for CommandConfig {
    fn default() -> Self {
        Self {
            launcher: String::from("fuzzel"),
            palette: String::from("gwm-palette.sh"),
            terminal: String::from("foot"),
            lock: String::from(DEFAULT_LOCK_COMMAND),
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

/// Pointer/touchpad scroll method passed to `libinput`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollMethod {
    /// Disable scrolling on the device.
    #[serde(alias = "no-scroll")]
    NoScroll,
    /// Two-finger touchpad scrolling.
    #[serde(alias = "two-finger")]
    TwoFinger,
    /// Touchpad edge scrolling.
    Edge,
    /// Scroll while holding a configured mouse/trackpoint button.
    #[serde(alias = "on-button-down")]
    OnButtonDown,
}

/// Live-reloadable `libinput` pointer and XKB keyboard settings under `[input]`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    /// Pointer acceleration profile (`"flat"` default, or `"adaptive"`).
    pub accel_profile: AccelProfile,
    /// Pointer speed in `libinput`'s `[-1.0, 1.0]` range (`0.0` default).
    pub pointer_speed: f64,
    /// Invert scroll axis direction when `true` (`false` default).
    pub natural_scroll: bool,
    /// Enable tap-to-click on touchpads (`true` default).
    pub tap_to_click: bool,
    /// Disable touchpad while typing (`true` default on supported touchpads).
    pub disable_while_typing: bool,
    /// Emulate middle mouse click on simultaneous left+right press (`None` preserves device default).
    pub middle_emulation: Option<bool>,
    /// Preferred `libinput` scroll method (`None` preserves device default).
    pub scroll_method: Option<ScrollMethod>,
    /// Swap primary and secondary pointer buttons for left-handed use (`false` default).
    pub left_handed: bool,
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
            tap_to_click: true,
            disable_while_typing: true,
            middle_emulation: None,
            scroll_method: None,
            left_handed: false,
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

/// Per-output GLES post-processing shader and OLED protection settings under `[shaders]`.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShaderConfig {
    /// Clamp SDR surfaces on wide-gamut `DP-1` WOLED to sRGB (`true` default; bypassed on direct scanout).
    pub srgb_clamp: bool,
    /// Enable gradual OLED idle dimming on `DP-1` after inactivity (`false` default).
    pub oled_idle_dim: bool,
    /// Inactivity timeout in seconds before OLED idle dimming activates (`120` default).
    pub oled_idle_timeout_secs: u32,
    /// Target brightness multiplier when OLED idle dimming is active (`0.70` default, clamped `0.2..=1.0`).
    pub oled_dim_factor: f32,
    /// Enable subtle CAS sharpening pass exclusively on `HDMI-A-1` IPS (`false` default).
    pub ips_sharpen: bool,
    /// Sharpening strength for `HDMI-A-1` CAS filter (`0.35` default, clamped `0.0..=1.0`).
    pub ips_sharpen_strength: f32,
}

impl Default for ShaderConfig {
    fn default() -> Self {
        Self {
            srgb_clamp: true,
            oled_idle_dim: false,
            oled_idle_timeout_secs: 120,
            oled_dim_factor: 0.70,
            ips_sharpen: false,
            ips_sharpen_strength: 0.35,
        }
    }
}

impl ShaderConfig {
    /// Returns [`Self::oled_dim_factor`] clamped to `[0.2, 1.0]` (falling back to `0.70` if non-finite).
    #[must_use]
    pub fn clamped_oled_dim_factor(&self) -> f32 {
        if self.oled_dim_factor.is_finite() {
            self.oled_dim_factor.clamp(0.2, 1.0)
        } else {
            0.70
        }
    }

    /// Returns [`Self::ips_sharpen_strength`] clamped to `[0.0, 1.0]` (falling back to `0.35` if non-finite).
    #[must_use]
    pub fn clamped_ips_sharpen_strength(&self) -> f32 {
        if self.ips_sharpen_strength.is_finite() {
            self.ips_sharpen_strength.clamp(0.0, 1.0)
        } else {
            0.35
        }
    }
}

/// Real-time scheduling, dual-CCD pinning, and memory-locking settings under `[runtime]`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeConfig {
    /// Target L3-cache CCD index to pin the compositor onto (`Some(1)` default for Ryzen 9 7900X CCD 1).
    pub pin_ccd: Option<u8>,
    /// Optional `SCHED_RR` real-time priority (`Some(10)` default when `CAP_SYS_NICE` is granted).
    pub rt_priority: Option<i32>,
    /// Lock compositor RSS into DDR5 RAM via `mlockall` with non-fatal fallback (`true` default).
    pub mlock: bool,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            pin_ccd: Some(1),
            rt_priority: Some(10),
            mlock: true,
        }
    }
}

/// Policy controlling when `DP-1` Variable Refresh Rate (`VRR_ENABLED`) may activate
/// for fullscreen windows.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VrrMode {
    /// Activate VRR only for fullscreen games and explicitly allowlisted applications
    /// (default: prevents LG WOLED VRR gamma flicker on browsers, `YouTube`, IDEs, and chat apps).
    #[default]
    Games,
    /// Activate VRR for every fullscreen window on `DP-1`.
    Fullscreen,
    /// Never activate DRM VRR (`VRR_ENABLED` stays locked at `0` / static 240 Hz).
    Off,
}

/// Default `app_id` allowlist entries enabled under [`VrrMode::Games`].
#[must_use]
pub fn default_vrr_allow_app_ids() -> Vec<String> {
    vec![
        String::from("ferrite"),
        String::from("gamescope"),
        String::from("mpv"),
    ]
}

/// Built-in non-game desktop application prefixes excluded from automatic `.exe` / heuristic VRR
/// activation under [`VrrMode::Games`] to prevent WOLED VRR flicker in fullscreen browsers,
/// editors, terminals, chat clients, and launcher overlays.
const VRR_GAMES_EXCLUDED_APP_IDS: &[&str] = &[
    // Browsers (fullscreen YouTube / Twitch / video playback)
    "firefox",
    "org.mozilla.firefox",
    "chromium",
    "google-chrome",
    "chrome",
    "brave",
    "brave-browser",
    "vivaldi",
    "opera",
    "zen",
    "librewolf",
    "microsoft-edge",
    "msedge",
    "epiphany",
    "qutebrowser",
    // Editors / IDEs / Terminals
    "code",
    "codium",
    "cursor",
    "zed",
    "jetbrains-",
    "neovide",
    "ghostty",
    "alacritty",
    "kitty",
    "foot",
    "wezterm",
    "ptyxis",
    // Chat / Comms / Media / Productivity / Launchers
    "discord",
    "vesktop",
    "webcord",
    "slack",
    "telegram",
    "org.telegram.desktop",
    "signal",
    "element",
    "zoom",
    "teams",
    "spotify",
    "obsidian",
    "1password",
    "steamwebhelper",
    "explorer",
    "battle.net",
    "epicgameslauncher",
    "upc",
    "eadesktop",
];

/// Smart Variable Refresh Rate policy under `[vrr]` in `config.toml`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VrrConfig {
    /// VRR activation policy (`"games"` default, `"fullscreen"`, or `"off"`).
    pub mode: VrrMode,
    /// Case-insensitive exact/prefix `app_id` allowlist entries matched under [`VrrMode::Games`]
    /// alongside automatic `steam_app_*`, `lutris-*`/`lutris_*`, and non-excluded `.exe` games.
    #[serde(default = "default_vrr_allow_app_ids")]
    pub allow_app_ids: Vec<String>,
    /// Optional case-insensitive exact/prefix `app_id` denylist overriding all matches under
    /// [`VrrMode::Games`].
    #[serde(default)]
    pub deny_app_ids: Vec<String>,
}

impl Default for VrrConfig {
    fn default() -> Self {
        Self {
            mode: VrrMode::Games,
            allow_app_ids: default_vrr_allow_app_ids(),
            deny_app_ids: Vec::new(),
        }
    }
}

impl VrrConfig {
    /// Returns `true` when a fullscreen window with `app_id` on an output with `role` should
    /// engage `DP-1` Variable Refresh Rate (`VRR_ENABLED = 1`).
    ///
    /// Strictly returns `false` on non-primary outputs (`HDMI-A-1`), in [`VrrMode::Off`], and for
    /// non-allowlisted desktop/browser/IDE/chat apps in [`VrrMode::Games`].
    #[must_use]
    pub fn is_fullscreen_vrr_eligible(&self, role: MonitorRole, app_id: Option<&str>) -> bool {
        if role != MonitorRole::Primary {
            return false;
        }
        match self.mode {
            VrrMode::Off => false,
            VrrMode::Fullscreen => true,
            VrrMode::Games => self.matches_games_allowlist(app_id),
        }
    }

    fn matches_games_allowlist(&self, app_id: Option<&str>) -> bool {
        let Some(raw) = app_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };

        // Explicit user denylist always wins in `games` mode.
        if self
            .deny_app_ids
            .iter()
            .any(|pattern| matches_vrr_app_pattern(raw, pattern))
        {
            return false;
        }

        // Explicit user allowlist (e.g. `ferrite`, `gamescope`, `mpv`) wins over built-in
        // exclusions so users can opt any specific app in explicitly.
        if self
            .allow_app_ids
            .iter()
            .any(|pattern| matches_vrr_app_pattern(raw, pattern))
        {
            return true;
        }

        // Reject built-in browsers, editors, terminals, chat clients, and desktop launchers
        // (including `.exe` variants such as `chrome.exe` or `battle.net.exe`).
        if is_vrr_games_excluded(raw) {
            return false;
        }

        // Automatic game-runtime patterns: Steam (`steam_app_*`), Lutris (`lutris-*` / `lutris_*`),
        // and non-excluded Wine/Proton `.exe` game windows.
        starts_with_ignore_ascii_case(raw, "steam_app_")
            || starts_with_ignore_ascii_case(raw, "lutris-")
            || starts_with_ignore_ascii_case(raw, "lutris_")
            || ends_with_ignore_ascii_case(raw, ".exe")
    }
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn ends_with_ignore_ascii_case(haystack: &str, suffix: &str) -> bool {
    haystack
        .len()
        .checked_sub(suffix.len())
        .and_then(|start| haystack.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

/// Case-insensitive exact/prefix matcher (plus reverse-DNS desktop ID tail match, e.g. `io.mpv.Mpv`
/// for `mpv`, while excluding `.exe` tails so `foo.exe` never matches `exe`).
fn matches_vrr_app_pattern(app_id: &str, pattern: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    if starts_with_ignore_ascii_case(app_id, pattern) {
        return true;
    }
    if !ends_with_ignore_ascii_case(app_id, ".exe")
        && let Some((_, tail)) = app_id.rsplit_once('.')
        && tail.eq_ignore_ascii_case(pattern)
    {
        return true;
    }
    false
}

fn is_vrr_games_excluded(app_id: &str) -> bool {
    let base = if ends_with_ignore_ascii_case(app_id, ".exe") {
        app_id
            .get(..app_id.len().saturating_sub(4))
            .unwrap_or(app_id)
    } else {
        app_id
    };
    VRR_GAMES_EXCLUDED_APP_IDS
        .iter()
        .any(|excluded| matches_vrr_app_pattern(base, excluded))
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
    /// Launch `commands.launcher` (legacy bring-up binding; preserved for backward compatibility).
    SpawnLauncher,
    /// Launch `commands.palette` (legacy bring-up binding; preserved for backward compatibility).
    SpawnPalette,
    /// Launch `commands.terminal` (`Super+Return`).
    SpawnTerminal,
    /// Spawn an arbitrary shell command string.
    Spawn(String),
    /// Cycle keyboard focus forward immediately in MRU order (legacy binding).
    FocusNext,
    /// Cycle keyboard focus backward immediately in MRU order (legacy binding).
    FocusPrev,
    /// Open or step forward in the hold-`Alt` window switcher (`Alt+Tab`).
    SwitcherNext,
    /// Open or step backward in the hold-`Alt` window switcher (`Alt+Shift+Tab`).
    SwitcherPrev,
    /// Request the desktop shell to toggle an interactive overlay (`Super+Space`, `Super+V`, etc.).
    ToggleOverlay {
        /// Target overlay surface.
        overlay: OverlayKind,
        /// Optional initial mode/tab (e.g. `"actions"`, `"clipboard"`).
        #[serde(default)]
        mode: Option<String>,
    },
    /// Raise audio output volume (`XF86AudioRaiseVolume`).
    AudioRaise,
    /// Lower audio output volume (`XF86AudioLowerVolume`).
    AudioLower,
    /// Toggle audio output mute (`XF86AudioMute`).
    AudioMute,
    /// Toggle media playback (`XF86AudioPlay`).
    MediaPlayPause,
    /// Skip to next media track (`XF86AudioNext`).
    MediaNext,
    /// Return to previous media track (`XF86AudioPrev`).
    MediaPrev,
    /// Capture an interactive screen region screenshot (`Super+Shift+S`).
    ScreenshotRegion,
    /// Capture the active output screenshot (`Print`).
    ScreenshotOutput,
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
    /// Manually lock the session by spawning `commands.lock` (`Super+L` by default).
    ///
    /// Strictly manual-only: never triggered automatically after any idle timeout or suspend.
    LockScreen,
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
    #[serde(alias = "dev-split-left", alias = "left_65", alias = "left-65")]
    DevSplitLeft,
    /// Right 35% pane of a 65/35 developer split.
    #[serde(alias = "dev-split-right", alias = "right_35", alias = "right-35")]
    DevSplitRight,
    /// Left 50% pane of a 50/50 split.
    #[serde(alias = "half-left", alias = "left_half", alias = "left-half")]
    HalfLeft,
    /// Right 50% pane of a 50/50 split.
    #[serde(alias = "half-right", alias = "right_half", alias = "right-half")]
    HalfRight,
    /// Top 50% pane of a 50/50 horizontal split.
    #[serde(alias = "top-half", alias = "half_top", alias = "half-top")]
    TopHalf,
    /// Bottom 50% pane of a 50/50 horizontal split.
    #[serde(alias = "bottom-half", alias = "half_bottom", alias = "half-bottom")]
    BottomHalf,
    /// Top-left 2×2 quarter pane.
    #[serde(alias = "top-left")]
    TopLeft,
    /// Top-right 2×2 quarter pane.
    #[serde(alias = "top-right")]
    TopRight,
    /// Bottom-left 2×2 quarter pane.
    #[serde(alias = "bottom-left")]
    BottomLeft,
    /// Bottom-right 2×2 quarter pane.
    #[serde(alias = "bottom-right")]
    BottomRight,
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
            Self::TopHalf => PersistedMode::Snapped(SnapPreset::TopHalf),
            Self::BottomHalf => PersistedMode::Snapped(SnapPreset::BottomHalf),
            Self::TopLeft => PersistedMode::Snapped(SnapPreset::TopLeft),
            Self::TopRight => PersistedMode::Snapped(SnapPreset::TopRight),
            Self::BottomLeft => PersistedMode::Snapped(SnapPreset::BottomLeft),
            Self::BottomRight => PersistedMode::Snapped(SnapPreset::BottomRight),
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

/// Default startup delay in milliseconds before launching a `[[startup_apps]]` entry,
/// giving Quickshell time to register `org.kde.StatusNotifierWatcher` on D-Bus first.
pub const DEFAULT_STARTUP_DELAY_MS: u64 = 1200;

const fn default_startup_delay_ms() -> u64 {
    DEFAULT_STARTUP_DELAY_MS
}

/// Launch mode for a user application configured under `[[startup_apps]]`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupAppMode {
    /// Launch normally as a visible window.
    #[default]
    Open,
    /// Launch into the system tray (delayed so `StatusNotifierWatcher` is ready; app uses its
    /// native silent/tray flag such as `1password --silent`).
    Tray,
    /// Launch and automatically minimize its first mapped toplevel window (for apps without a
    /// native silent tray flag).
    Minimized,
}

/// Delayed user application entry configured under `[[startup_apps]]` in `config.toml`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StartupAppConfig {
    /// Human-readable application label (used for logging and diagnostics).
    pub name: String,
    /// Shell command to execute when launching this application.
    pub command: String,
    /// Desired launch visibility mode (`open`, `tray`, or `minimized`).
    #[serde(default)]
    pub mode: StartupAppMode,
    /// Delay in milliseconds after compositor startup before spawning (`1200` ms default).
    #[serde(default = "default_startup_delay_ms")]
    pub delay_ms: u64,
    /// Optional Wayland `app_id` / X11 `WM_CLASS` matcher used by [`StartupAppMode::Minimized`].
    #[serde(default)]
    pub app_id: Option<String>,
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
    /// Per-output GLES post-processing shader and OLED protection settings (`[shaders]`).
    #[serde(default)]
    pub shaders: ShaderConfig,
    /// Smart Variable Refresh Rate policy for `DP-1` WOLED (`[vrr]`).
    #[serde(default)]
    pub vrr: VrrConfig,
    /// Fullscreen Auto-HDR10 policy and luminance settings for `DP-1` WOLED (`[hdr]`).
    #[serde(default)]
    pub hdr: HdrConfig,
    /// Dual-CCD CPU pinning, real-time priority, and memory-locking settings (`[runtime]`).
    #[serde(default)]
    pub runtime: RuntimeConfig,
    /// Ordered list of active keybindings.
    #[serde(default = "default_keybindings")]
    pub keybindings: Vec<KeybindingSpec>,
    /// Shell commands launched on compositor startup (disabled by default in `--winit`).
    pub autostart: Vec<String>,
    /// Delayed user applications launched after session/tray services settle (`[[startup_apps]]`).
    #[serde(default)]
    pub startup_apps: Vec<StartupAppConfig>,
    /// Static per-app placement rules evaluated before `window_memory.json`.
    pub window_rules: Vec<WindowRule>,
}

impl Default for GwmConfig {
    fn default() -> Self {
        Self {
            commands: CommandConfig::default(),
            input: InputConfig::default(),
            idle: IdleConfig::default(),
            shaders: ShaderConfig::default(),
            vrr: VrrConfig::default(),
            hdr: HdrConfig::default(),
            runtime: RuntimeConfig::default(),
            keybindings: default_keybindings(),
            autostart: Vec::new(),
            startup_apps: Vec::new(),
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
            | KeyAction::SwitcherNext
            | KeyAction::SwitcherPrev
            | KeyAction::ToggleOverlay { .. }
            | KeyAction::AudioRaise
            | KeyAction::AudioLower
            | KeyAction::AudioMute
            | KeyAction::MediaPlayPause
            | KeyAction::MediaNext
            | KeyAction::MediaPrev
            | KeyAction::ScreenshotRegion
            | KeyAction::ScreenshotOutput
            | KeyAction::SwapOutputs
            | KeyAction::MoveToOtherOutput
            | KeyAction::ToggleMaximize
            | KeyAction::ToggleFullscreen
            | KeyAction::Snap(_)
            | KeyAction::CloseFocused
            | KeyAction::Quit
            | KeyAction::ReloadConfig
            | KeyAction::DpmsToggle
            | KeyAction::LockScreen => None,
        }
    }
}

/// Built-in default keybindings shipped with [`GwmConfig::default`].
#[must_use]
pub fn default_keybindings() -> Vec<KeybindingSpec> {
    vec![
        KeybindingSpec::new(
            [Modifier::Super],
            "Space",
            KeyAction::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: None,
            },
        ),
        KeybindingSpec::new(
            [Modifier::Super, Modifier::Shift],
            "Space",
            KeyAction::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: Some(String::from("actions")),
            },
        ),
        KeybindingSpec::new(
            [Modifier::Super],
            "v",
            KeyAction::ToggleOverlay {
                overlay: OverlayKind::Clipboard,
                mode: None,
            },
        ),
        KeybindingSpec::new(
            [Modifier::Super, Modifier::Shift],
            "e",
            KeyAction::ToggleOverlay {
                overlay: OverlayKind::PowerMenu,
                mode: None,
            },
        ),
        KeybindingSpec::new([Modifier::Super], "Return", KeyAction::SpawnTerminal),
        KeybindingSpec::new([Modifier::Alt], "Tab", KeyAction::SwitcherNext),
        KeybindingSpec::new(
            [Modifier::Alt, Modifier::Shift],
            "Tab",
            KeyAction::SwitcherPrev,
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
        KeybindingSpec::new([Modifier::Super], "l", KeyAction::LockScreen),
        KeybindingSpec::new([Modifier::Super, Modifier::Shift], "q", KeyAction::Quit),
        KeybindingSpec::new(
            [Modifier::Super, Modifier::Shift],
            "r",
            KeyAction::ReloadConfig,
        ),
        KeybindingSpec::new([], "XF86AudioRaiseVolume", KeyAction::AudioRaise),
        KeybindingSpec::new([], "XF86AudioLowerVolume", KeyAction::AudioLower),
        KeybindingSpec::new([], "XF86AudioMute", KeyAction::AudioMute),
        KeybindingSpec::new([], "XF86AudioPlay", KeyAction::MediaPlayPause),
        KeybindingSpec::new([], "XF86AudioNext", KeyAction::MediaNext),
        KeybindingSpec::new([], "XF86AudioPrev", KeyAction::MediaPrev),
        KeybindingSpec::new(
            [Modifier::Super, Modifier::Shift],
            "s",
            KeyAction::ScreenshotRegion,
        ),
        KeybindingSpec::new([], "Print", KeyAction::ScreenshotOutput),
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
            Some(&KeyAction::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: None,
            })
        );
        assert_eq!(
            cfg.match_keybinding(sup_shift, "Space"),
            Some(&KeyAction::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: Some(String::from("actions")),
            })
        );
        assert_eq!(
            cfg.match_keybinding(sup, "v"),
            Some(&KeyAction::ToggleOverlay {
                overlay: OverlayKind::Clipboard,
                mode: None,
            })
        );
        assert_eq!(
            cfg.match_keybinding(sup_shift, "e"),
            Some(&KeyAction::ToggleOverlay {
                overlay: OverlayKind::PowerMenu,
                mode: None,
            })
        );
        assert_eq!(
            cfg.match_keybinding(sup, "Return"),
            Some(&KeyAction::SpawnTerminal)
        );
        assert_eq!(
            cfg.match_keybinding(alt, "Tab"),
            Some(&KeyAction::SwitcherNext)
        );
        // XKB reports Shift+Tab as ISO_Left_Tab.
        assert_eq!(
            cfg.match_keybinding(alt_shift, "ISO_Left_Tab"),
            Some(&KeyAction::SwitcherPrev)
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
        assert_eq!(cfg.resolve_spawn_command(&KeyAction::SwitcherNext), None);
    }

    #[test]
    fn default_config_contains_media_audio_and_screenshot_bindings() {
        let cfg = GwmConfig::default();
        let none = ModifierFlags::NONE;
        let sup_shift = ModifierFlags::SUPER.union(ModifierFlags::SHIFT);

        assert_eq!(
            cfg.match_keybinding(none, "XF86AudioRaiseVolume"),
            Some(&KeyAction::AudioRaise)
        );
        assert_eq!(
            cfg.match_keybinding(none, "XF86AudioLowerVolume"),
            Some(&KeyAction::AudioLower)
        );
        assert_eq!(
            cfg.match_keybinding(none, "XF86AudioMute"),
            Some(&KeyAction::AudioMute)
        );
        assert_eq!(
            cfg.match_keybinding(none, "XF86AudioPlay"),
            Some(&KeyAction::MediaPlayPause)
        );
        assert_eq!(
            cfg.match_keybinding(none, "XF86AudioNext"),
            Some(&KeyAction::MediaNext)
        );
        assert_eq!(
            cfg.match_keybinding(none, "XF86AudioPrev"),
            Some(&KeyAction::MediaPrev)
        );
        assert_eq!(
            cfg.match_keybinding(sup_shift, "s"),
            Some(&KeyAction::ScreenshotRegion)
        );
        assert_eq!(
            cfg.match_keybinding(none, "Print"),
            Some(&KeyAction::ScreenshotOutput)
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

    #[test]
    fn phase_4a_key_actions_and_legacy_actions_parse_and_roundtrip_toml() {
        let toml_src = concat!(
            "[[keybindings]]\nmodifiers = [\"alt\"]\nkey = \"Tab\"\naction = \"switcher_next\"\n",
            "[[keybindings]]\nmodifiers = [\"alt\", \"shift\"]\nkey = \"Tab\"\naction = \"switcher_prev\"\n",
            "[[keybindings]]\nmodifiers = [\"super\"]\nkey = \"Space\"\naction = { toggle_overlay = { overlay = \"command_palette\" } }\n",
            "[[keybindings]]\nmodifiers = [\"super\", \"shift\"]\nkey = \"Space\"\naction = { toggle_overlay = { overlay = \"command_palette\", mode = \"actions\" } }\n",
            "[[keybindings]]\nmodifiers = [\"super\"]\nkey = \"v\"\naction = { toggle_overlay = { overlay = \"clipboard\" } }\n",
            "[[keybindings]]\nmodifiers = [\"super\", \"shift\"]\nkey = \"e\"\naction = { toggle_overlay = { overlay = \"power_menu\" } }\n",
            "[[keybindings]]\nmodifiers = []\nkey = \"XF86AudioRaiseVolume\"\naction = \"audio_raise\"\n",
            "[[keybindings]]\nmodifiers = []\nkey = \"XF86AudioLowerVolume\"\naction = \"audio_lower\"\n",
            "[[keybindings]]\nmodifiers = []\nkey = \"XF86AudioMute\"\naction = \"audio_mute\"\n",
            "[[keybindings]]\nmodifiers = []\nkey = \"XF86AudioPlay\"\naction = \"media_play_pause\"\n",
            "[[keybindings]]\nmodifiers = []\nkey = \"XF86AudioNext\"\naction = \"media_next\"\n",
            "[[keybindings]]\nmodifiers = []\nkey = \"XF86AudioPrev\"\naction = \"media_prev\"\n",
            "[[keybindings]]\nmodifiers = [\"super\", \"shift\"]\nkey = \"s\"\naction = \"screenshot_region\"\n",
            "[[keybindings]]\nmodifiers = []\nkey = \"Print\"\naction = \"screenshot_output\"\n",
            "[[keybindings]]\nmodifiers = [\"super\", \"alt\"]\nkey = \"1\"\naction = \"spawn_launcher\"\n",
            "[[keybindings]]\nmodifiers = [\"super\", \"alt\"]\nkey = \"2\"\naction = \"spawn_palette\"\n",
            "[[keybindings]]\nmodifiers = [\"super\", \"alt\"]\nkey = \"3\"\naction = \"focus_next\"\n",
            "[[keybindings]]\nmodifiers = [\"super\", \"alt\"]\nkey = \"4\"\naction = \"focus_prev\"\n",
        );

        let parsed = GwmConfig::from_toml_str(toml_src).unwrap();
        let expected = [
            KeyAction::SwitcherNext,
            KeyAction::SwitcherPrev,
            KeyAction::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: None,
            },
            KeyAction::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: Some(String::from("actions")),
            },
            KeyAction::ToggleOverlay {
                overlay: OverlayKind::Clipboard,
                mode: None,
            },
            KeyAction::ToggleOverlay {
                overlay: OverlayKind::PowerMenu,
                mode: None,
            },
            KeyAction::AudioRaise,
            KeyAction::AudioLower,
            KeyAction::AudioMute,
            KeyAction::MediaPlayPause,
            KeyAction::MediaNext,
            KeyAction::MediaPrev,
            KeyAction::ScreenshotRegion,
            KeyAction::ScreenshotOutput,
            KeyAction::SpawnLauncher,
            KeyAction::SpawnPalette,
            KeyAction::FocusNext,
            KeyAction::FocusPrev,
        ];
        assert_eq!(parsed.keybindings.len(), expected.len());
        for (spec, exp) in parsed.keybindings.iter().zip(&expected) {
            assert_eq!(&spec.action, exp);
        }

        let serialized = parsed.to_toml_string().unwrap();
        let reparsed = GwmConfig::from_toml_str(&serialized).unwrap();
        assert_eq!(reparsed, parsed);

        let default_cfg = GwmConfig::default();
        let default_toml = default_cfg.to_toml_string().unwrap();
        let reparsed_default = GwmConfig::from_toml_str(&default_toml).unwrap();
        assert_eq!(reparsed_default, default_cfg);
    }

    #[test]
    fn phase_4b_shaders_and_runtime_config_defaults_clamping_and_toml_roundtrip() {
        let cfg = GwmConfig::default();
        assert!(cfg.shaders.srgb_clamp);
        assert!(!cfg.shaders.oled_idle_dim);
        assert_eq!(cfg.shaders.oled_idle_timeout_secs, 120);
        assert!((cfg.shaders.oled_dim_factor - 0.70).abs() < f32::EPSILON);
        assert!(!cfg.shaders.ips_sharpen);
        assert!((cfg.shaders.ips_sharpen_strength - 0.35).abs() < f32::EPSILON);
        assert_eq!(cfg.runtime.pin_ccd, Some(1));
        assert_eq!(cfg.runtime.rt_priority, Some(10));
        assert!(cfg.runtime.mlock);

        // Legacy TOML omitting [shaders] and [runtime] inherits defaults cleanly.
        let legacy = GwmConfig::from_toml_str("[commands]\nterminal = \"foot\"\n").unwrap();
        assert_eq!(legacy.shaders, ShaderConfig::default());
        assert_eq!(legacy.runtime, RuntimeConfig::default());

        // Custom [shaders] and [runtime] parse and roundtrip cleanly.
        let custom_toml = r"
[shaders]
srgb_clamp = false
oled_idle_dim = true
oled_idle_timeout_secs = 90
oled_dim_factor = 0.55
ips_sharpen = true
ips_sharpen_strength = 0.45

[runtime]
pin_ccd = 0
rt_priority = 15
mlock = false
";
        let parsed = GwmConfig::from_toml_str(custom_toml).unwrap();
        assert!(!parsed.shaders.srgb_clamp);
        assert!(parsed.shaders.oled_idle_dim);
        assert_eq!(parsed.shaders.oled_idle_timeout_secs, 90);
        assert!((parsed.shaders.oled_dim_factor - 0.55).abs() < 1e-6);
        assert!(parsed.shaders.ips_sharpen);
        assert!((parsed.shaders.ips_sharpen_strength - 0.45).abs() < 1e-6);
        assert_eq!(parsed.runtime.pin_ccd, Some(0));
        assert_eq!(parsed.runtime.rt_priority, Some(15));
        assert!(!parsed.runtime.mlock);

        let serialized = parsed.to_toml_string().unwrap();
        let reparsed = GwmConfig::from_toml_str(&serialized).unwrap();
        assert_eq!(reparsed, parsed);

        // Clamping handles out-of-range and non-finite floats.
        let extreme = ShaderConfig {
            oled_dim_factor: 0.05,
            ips_sharpen_strength: 2.5,
            ..ShaderConfig::default()
        };
        assert!((extreme.clamped_oled_dim_factor() - 0.2).abs() < f32::EPSILON);
        assert!((extreme.clamped_ips_sharpen_strength() - 1.0).abs() < f32::EPSILON);

        let nan_cfg = ShaderConfig {
            oled_dim_factor: f32::NAN,
            ips_sharpen_strength: f32::INFINITY,
            ..ShaderConfig::default()
        };
        assert!((nan_cfg.clamped_oled_dim_factor() - 0.70).abs() < f32::EPSILON);
        assert!((nan_cfg.clamped_ips_sharpen_strength() - 0.35).abs() < f32::EPSILON);
    }

    #[test]
    fn startup_apps_schema_defaults_and_toml_roundtrip() {
        let default_cfg = GwmConfig::default();
        assert_eq!(default_cfg.startup_apps, Vec::new());

        // Legacy configs omitting [[startup_apps]] parse cleanly with an empty list.
        let legacy = GwmConfig::from_toml_str("[commands]\nterminal = \"foot\"\n").unwrap();
        assert_eq!(legacy.startup_apps, Vec::new());

        let toml_src = r#"
[[startup_apps]]
name = "1password"
command = "1password --silent"
mode = "tray"

[[startup_apps]]
name = "discord"
command = "discord"
mode = "minimized"
delay_ms = 2500
app_id = "discord"

[[startup_apps]]
name = "spotify"
command = "spotify"
"#;
        let parsed = GwmConfig::from_toml_str(toml_src).unwrap();
        assert_eq!(parsed.startup_apps.len(), 3);

        assert_eq!(parsed.startup_apps[0].name, "1password");
        assert_eq!(parsed.startup_apps[0].command, "1password --silent");
        assert_eq!(parsed.startup_apps[0].mode, StartupAppMode::Tray);
        assert_eq!(parsed.startup_apps[0].delay_ms, DEFAULT_STARTUP_DELAY_MS);
        assert_eq!(parsed.startup_apps[0].app_id, None);

        assert_eq!(parsed.startup_apps[1].name, "discord");
        assert_eq!(parsed.startup_apps[1].command, "discord");
        assert_eq!(parsed.startup_apps[1].mode, StartupAppMode::Minimized);
        assert_eq!(parsed.startup_apps[1].delay_ms, 2500);
        assert_eq!(parsed.startup_apps[1].app_id.as_deref(), Some("discord"));

        assert_eq!(parsed.startup_apps[2].name, "spotify");
        assert_eq!(parsed.startup_apps[2].mode, StartupAppMode::Open);
        assert_eq!(parsed.startup_apps[2].delay_ms, DEFAULT_STARTUP_DELAY_MS);
        assert_eq!(parsed.startup_apps[2].app_id, None);

        let serialized = parsed.to_toml_string().unwrap();
        let reparsed = GwmConfig::from_toml_str(&serialized).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn vrr_config_defaults_and_toml_roundtrip() {
        let cfg = GwmConfig::default();
        assert_eq!(cfg.vrr.mode, VrrMode::Games);
        assert_eq!(
            cfg.vrr.allow_app_ids,
            vec![
                String::from("ferrite"),
                String::from("gamescope"),
                String::from("mpv"),
            ]
        );
        assert_eq!(cfg.vrr.deny_app_ids, Vec::<String>::new());

        // Legacy TOML omitting [vrr] inherits safe `mode = "games"` defaults.
        let legacy = GwmConfig::from_toml_str("[commands]\nterminal = \"foot\"\n").unwrap();
        assert_eq!(legacy.vrr, VrrConfig::default());

        // Custom TOML roundtrip.
        let toml_src = r#"
[vrr]
mode = "games"
allow_app_ids = ["ferrite", "gamescope", "mpv", "retroarch"]
deny_app_ids = ["steam_app_1234"]
"#;
        let parsed = GwmConfig::from_toml_str(toml_src).unwrap();
        assert_eq!(parsed.vrr.mode, VrrMode::Games);
        assert!(
            parsed
                .vrr
                .is_fullscreen_vrr_eligible(MonitorRole::Primary, Some("retroarch"))
        );
        assert!(
            !parsed
                .vrr
                .is_fullscreen_vrr_eligible(MonitorRole::Primary, Some("steam_app_1234"))
        );

        let serialized = parsed.to_toml_string().unwrap();
        let reparsed = GwmConfig::from_toml_str(&serialized).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn vrr_config_smart_allowlist_and_mode_matching() {
        let cfg = GwmConfig::default();

        // Secondary output (HDMI-A-1) is NEVER VRR-eligible regardless of app or mode.
        assert!(
            !cfg.vrr
                .is_fullscreen_vrr_eligible(MonitorRole::Secondary, Some("steam_app_730"))
        );
        assert!(
            !cfg.vrr
                .is_fullscreen_vrr_eligible(MonitorRole::Secondary, Some("ferrite"))
        );

        // Default `games` mode allows Ferrite, Gamescope, mpv (case-insensitive exact/prefix/RDNS),
        // Steam (`steam_app_*`), Lutris (`lutris-*` / `lutris_*`), and game `.exe` windows.
        for allowed in [
            "ferrite",
            "Ferrite",
            "ferrite-client",
            "gamescope",
            "mpv",
            "io.mpv.Mpv",
            "steam_app_730",
            "STEAM_APP_1245620",
            "lutris-cyberpunk",
            "lutris_overwatch",
            "Cyberpunk2077.exe",
            "eldenring.EXE",
        ] {
            assert!(
                cfg.vrr
                    .is_fullscreen_vrr_eligible(MonitorRole::Primary, Some(allowed)),
                "expected '{allowed}' to be VRR-eligible in games mode"
            );
        }

        // Browsers, YouTube/Chrome, editors/IDEs, terminals, chat, launchers, and unnamed apps
        // are strictly excluded in `games` mode to prevent WOLED VRR gamma flicker.
        for blocked in [
            None,
            Some(""),
            Some("firefox"),
            Some("org.mozilla.firefox"),
            Some("google-chrome"),
            Some("chromium"),
            Some("brave-browser"),
            Some("chrome.exe"),
            Some("code"),
            Some("code-oss"),
            Some("cursor"),
            Some("jetbrains-idea"),
            Some("ghostty"),
            Some("alacritty"),
            Some("discord"),
            Some("vesktop"),
            Some("slack"),
            Some("spotify"),
            Some("steam"),
            Some("steamwebhelper"),
            Some("battle.net.exe"),
            Some("explorer.exe"),
        ] {
            assert!(
                !cfg.vrr
                    .is_fullscreen_vrr_eligible(MonitorRole::Primary, blocked),
                "expected '{blocked:?}' to be blocked from VRR in games mode"
            );
        }

        // Explicit denylist overrides automatic/allowlist matches.
        let mut custom = VrrConfig::default();
        custom.deny_app_ids.push(String::from("steam_app_730"));
        custom.deny_app_ids.push(String::from("mpv"));
        assert!(!custom.is_fullscreen_vrr_eligible(MonitorRole::Primary, Some("steam_app_730")));
        assert!(!custom.is_fullscreen_vrr_eligible(MonitorRole::Primary, Some("mpv")));
        assert!(custom.is_fullscreen_vrr_eligible(MonitorRole::Primary, Some("steam_app_570")));

        // `fullscreen` mode enables VRR for every primary fullscreen window, never secondary.
        let fs_cfg = VrrConfig {
            mode: VrrMode::Fullscreen,
            ..VrrConfig::default()
        };
        assert!(fs_cfg.is_fullscreen_vrr_eligible(MonitorRole::Primary, Some("firefox")));
        assert!(fs_cfg.is_fullscreen_vrr_eligible(MonitorRole::Primary, None));
        assert!(!fs_cfg.is_fullscreen_vrr_eligible(MonitorRole::Secondary, Some("firefox")));

        // `off` mode disables VRR everywhere.
        let off_cfg = VrrConfig {
            mode: VrrMode::Off,
            ..VrrConfig::default()
        };
        assert!(!off_cfg.is_fullscreen_vrr_eligible(MonitorRole::Primary, Some("steam_app_730")));
        assert!(!off_cfg.is_fullscreen_vrr_eligible(MonitorRole::Primary, Some("ferrite")));
    }

    #[test]
    fn extended_input_config_defaults_and_toml_roundtrip() {
        let default_cfg = InputConfig::default();
        assert!(default_cfg.tap_to_click);
        assert!(default_cfg.disable_while_typing);
        assert_eq!(default_cfg.middle_emulation, None);
        assert_eq!(default_cfg.scroll_method, None);
        assert!(!default_cfg.left_handed);

        // Legacy `[input]` table missing new fields remains 100% backwards-compatible.
        let legacy = GwmConfig::from_toml_str(
            r#"
[input]
accel_profile = "adaptive"
pointer_speed = 0.2
natural_scroll = true
"#,
        )
        .unwrap();
        assert!(legacy.input.tap_to_click);
        assert!(legacy.input.disable_while_typing);
        assert_eq!(legacy.input.middle_emulation, None);
        assert_eq!(legacy.input.scroll_method, None);
        assert!(!legacy.input.left_handed);

        // Full custom config roundtrips every extended field cleanly.
        let custom = GwmConfig::from_toml_str(
            r#"
[input]
tap_to_click = false
disable_while_typing = false
middle_emulation = true
scroll_method = "two-finger"
left_handed = true
"#,
        )
        .unwrap();
        assert!(!custom.input.tap_to_click);
        assert!(!custom.input.disable_while_typing);
        assert_eq!(custom.input.middle_emulation, Some(true));
        assert_eq!(custom.input.scroll_method, Some(ScrollMethod::TwoFinger));
        assert!(custom.input.left_handed);

        let serialized = toml::to_string(&custom).unwrap();
        let reparsed = GwmConfig::from_toml_str(&serialized).unwrap();
        assert_eq!(reparsed.input, custom.input);

        // All ScrollMethod variants parse cleanly.
        for (raw, expected) in [
            ("no_scroll", ScrollMethod::NoScroll),
            ("no-scroll", ScrollMethod::NoScroll),
            ("two_finger", ScrollMethod::TwoFinger),
            ("edge", ScrollMethod::Edge),
            ("on_button_down", ScrollMethod::OnButtonDown),
            ("on-button-down", ScrollMethod::OnButtonDown),
        ] {
            let parsed =
                GwmConfig::from_toml_str(&format!("[input]\nscroll_method = \"{raw}\"\n")).unwrap();
            assert_eq!(parsed.input.scroll_method, Some(expected));
        }
    }

    #[test]
    fn manual_lock_screen_config_and_keybinding_roundtrip_with_zero_auto_lock() {
        let cfg = GwmConfig::default();
        assert_eq!(cfg.commands.lock, DEFAULT_LOCK_COMMAND);
        assert_eq!(
            cfg.match_keybinding(ModifierFlags::SUPER, "l"),
            Some(&KeyAction::LockScreen)
        );
        assert_eq!(cfg.resolve_spawn_command(&KeyAction::LockScreen), None);

        let toml = r#"
[commands]
lock = "swaylock -f"

[[keybindings]]
modifiers = ["super", "shift"]
key = "l"
action = "lock_screen"
"#;
        let parsed = GwmConfig::from_toml_str(toml).unwrap();
        assert_eq!(parsed.commands.lock, "swaylock -f");
        assert_eq!(
            parsed.match_keybinding(ModifierFlags::SUPER.union(ModifierFlags::SHIFT), "l"),
            Some(&KeyAction::LockScreen)
        );

        let serialized = parsed.to_toml_string().unwrap();
        let reparsed = GwmConfig::from_toml_str(&serialized).unwrap();
        assert_eq!(reparsed, parsed);
    }
}

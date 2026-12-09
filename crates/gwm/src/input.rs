//! Input event processing: config-driven keybindings, layer keyboard/pointer routing,
//! popup grab dismissal, and proportional seam edge-mapping.

use gwm_core::{
    CoalescedAbsoluteMotion, CoalescedRelativeMotion, KeyAction, LogicalPoint, ModifierFlags,
    OutputId, OutputPresence, SsdButton, SsdHit, Topology, WindowId,
};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, GestureBeginEvent,
    GestureEndEvent, GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputBackend, InputEvent,
    KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    ProximityState, TabletToolButtonEvent, TabletToolEvent, TabletToolProximityEvent,
    TabletToolTipEvent, TabletToolTipState, TouchEvent,
};
use smithay::desktop::{PopupUngrabStrategy, find_popup_root_surface};
use smithay::input::keyboard::{FilterResult, Keysym, KeysymHandle, keysyms, xkb};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, GestureHoldBeginEvent,
    GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
    GesturePinchUpdateEvent as PointerGesturePinchUpdateEvent, GestureSwipeBeginEvent,
    GestureSwipeEndEvent, GestureSwipeUpdateEvent as PointerGestureSwipeUpdateEvent, MotionEvent,
    RelativeMotionEvent,
};
use smithay::input::touch::{
    DownEvent as TouchDownEvent, MotionEvent as TouchMotionEvent, UpEvent as TouchUpEvent,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::get_parent;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer};
use smithay::wayland::tablet_manager::{TabletDescriptor, TabletSeatTrait, TabletToolHandle};
use tracing::debug;

use crate::protocols::layer_shell;
use crate::protocols::pointer_constraints::{self, ConstrainedMotion};
use crate::protocols::{KeyboardFocusTarget, security, session_lock, xwayland_grab};
use crate::state::{
    CompositorState, from_smithay_point, round_to_i32, to_smithay_point, to_smithay_size,
};
use crate::window_ops;

/// Linux input event code for the primary (left) mouse button (`BTN_LEFT`).
const BTN_LEFT: u32 = 0x110;
/// Linux input event code for the secondary (right) mouse button (`BTN_RIGHT`).
const BTN_RIGHT: u32 = 0x111;
/// Maximum interval between two SSD titlebar left-clicks to trigger double-click maximize (ms).
const TITLEBAR_DOUBLE_CLICK_MS: u32 = 350;

/// Classification of a pointer click relative to an open `xdg_popup` tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PopupClickTarget {
    /// Click landed on the popup itself (or one of its subsurfaces / nested child popups).
    InsidePopup,
    /// Click landed outside the popup (empty desktop, another window, or the parent bar itself).
    OutsidePopup,
}

/// Returns `true` when a pointer button event should dismiss an open popup or popup grab.
#[must_use]
const fn should_dismiss_popup_on_click(
    button_state: ButtonState,
    target: PopupClickTarget,
) -> bool {
    matches!(
        (button_state, target),
        (ButtonState::Pressed, PopupClickTarget::OutsidePopup)
    )
}

/// Resolves the popup tree's root surface (`xdg_toplevel` or `zwlr_layer_surface_v1`) when
/// `surface` belongs to a tracked `xdg_popup` (including subsurfaces of that popup).
///
/// Returns `None` when `surface` is a parent bar/toplevel surface rather than a popup itself,
/// so clicks on the parent bar outside an open context menu are classified as outside clicks.
fn popup_root_for_clicked_surface(
    state: &CompositorState,
    surface: &WlSurface,
) -> Option<WlSurface> {
    let mut role_surface = surface.clone();
    while let Some(parent) = get_parent(&role_surface) {
        role_surface = parent;
    }
    let popup = state.protocols.popups.find_popup(&role_surface)?;
    find_popup_root_surface(&popup).ok()
}

/// Returns `true` when clicking the same SSD titlebar within [`TITLEBAR_DOUBLE_CLICK_MS`].
#[must_use]
fn is_titlebar_double_click(
    last_click: Option<(WindowId, u32)>,
    window_id: WindowId,
    time_msec: u32,
) -> bool {
    match last_click {
        Some((prev_id, prev_time)) => {
            prev_id == window_id && time_msec.wrapping_sub(prev_time) <= TITLEBAR_DOUBLE_CLICK_MS
        }
        None => false,
    }
}

/// Layer-shell planes rendered above managed windows (checked first for pointer hit-testing).
const FOREGROUND_LAYERS: [Layer; 2] = [Layer::Overlay, Layer::Top];
/// Layer-shell planes rendered behind managed windows (checked last for pointer hit-testing).
const BACKGROUND_LAYERS: [Layer; 2] = [Layer::Bottom, Layer::Background];

/// Intercepted keyboard actions handled directly by the compositor.
enum KeyboardAction {
    /// Highest-priority virtual terminal switch (`Ctrl+Alt+F1..F12` / `XF86Switch_VT_1..12`).
    SwitchVt(i32),
    DismissPopupGrab,
    SwitcherStepForward,
    SwitcherStepBackward,
    SwitcherCommit,
    SwitcherCancel,
    SwitcherCloseSelected,
    /// Consumes stray non-modifier keystrokes while the hold-`Alt` switcher is active.
    Swallow,
    Compositor(KeyAction),
}

/// Pure navigation/lifecycle action for a pressed key while the hold-`Alt` switcher is active.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum SwitcherKeyAction {
    StepForward,
    StepBackward,
    Cancel,
    CloseSelected,
    Commit,
}

/// Returns `true` when releasing a key while the hold-`Alt` switcher is active drops `Alt`
/// and must commit the highlighted selection.
#[must_use]
const fn should_commit_switcher_on_key_event(
    switcher_active: bool,
    key_state: KeyState,
    alt_held: bool,
) -> bool {
    switcher_active && matches!(key_state, KeyState::Released) && !alt_held
}

/// Resolves a switcher control action for a pressed key (checking modified then base raw keysyms).
#[must_use]
fn switcher_key_action(
    modified: Keysym,
    raw_syms: &[Keysym],
    shift_held: bool,
) -> Option<SwitcherKeyAction> {
    if let Some(action) = switcher_keysym_action(modified, shift_held) {
        return Some(action);
    }
    for &raw in raw_syms {
        if raw != modified
            && let Some(action) = switcher_keysym_action(raw, shift_held)
        {
            return Some(action);
        }
    }
    None
}

#[must_use]
const fn switcher_keysym_action(keysym: Keysym, shift_held: bool) -> Option<SwitcherKeyAction> {
    match keysym.raw() {
        keysyms::KEY_Tab => Some(if shift_held {
            SwitcherKeyAction::StepBackward
        } else {
            SwitcherKeyAction::StepForward
        }),
        keysyms::KEY_ISO_Left_Tab | keysyms::KEY_Left | keysyms::KEY_Up => {
            Some(SwitcherKeyAction::StepBackward)
        }
        keysyms::KEY_Right | keysyms::KEY_Down => Some(SwitcherKeyAction::StepForward),
        keysyms::KEY_Escape => Some(SwitcherKeyAction::Cancel),
        keysyms::KEY_q | keysyms::KEY_Q | keysyms::KEY_Delete => {
            Some(SwitcherKeyAction::CloseSelected)
        }
        keysyms::KEY_Return | keysyms::KEY_KP_Enter => Some(SwitcherKeyAction::Commit),
        _ => None,
    }
}

#[must_use]
const fn is_modifier_keysym(keysym: Keysym) -> bool {
    matches!(
        keysym.raw(),
        keysyms::KEY_Shift_L
            | keysyms::KEY_Shift_R
            | keysyms::KEY_Control_L
            | keysyms::KEY_Control_R
            | keysyms::KEY_Alt_L
            | keysyms::KEY_Alt_R
            | keysyms::KEY_Meta_L
            | keysyms::KEY_Meta_R
            | keysyms::KEY_Super_L
            | keysyms::KEY_Super_R
            | keysyms::KEY_ISO_Level3_Shift
            | keysyms::KEY_Caps_Lock
            | keysyms::KEY_Num_Lock
    )
}

#[must_use]
fn resolve_vt_switch_keysym(modified: Keysym, raw_syms: &[Keysym]) -> Option<i32> {
    if let Some(vt) = crate::backend::udev::vt_number_for_keysym(modified.raw()) {
        return Some(vt);
    }
    raw_syms
        .iter()
        .find_map(|raw_sym| crate::backend::udev::vt_number_for_keysym(raw_sym.raw()))
}

#[must_use]
const fn should_forward_key_for_xwayland_grab(
    xwayland_grab_active: bool,
    vt_switch: Option<i32>,
) -> bool {
    xwayland_grab_active && vt_switch.is_none()
}

/// Dispatches any Smithay [`InputEvent`] into [`CompositorState`] with an optional
/// physical-to-logical render scale for nested backends (`winit`).
pub(crate) fn process_input_event_with_scale<B: InputBackend>(
    state: &mut CompositorState,
    event: InputEvent<B>,
    physical_to_logical_scale: Option<f64>,
) {
    match event {
        InputEvent::Keyboard { event } => {
            state.record_user_input();
            handle_keyboard::<B>(state, &event);
        }
        InputEvent::PointerMotion { event } => {
            state.record_user_input();
            handle_pointer_motion::<B>(state, &event);
        }
        InputEvent::PointerMotionAbsolute { event } => {
            state.record_user_input();
            handle_pointer_motion_absolute::<B>(state, &event, physical_to_logical_scale);
        }
        InputEvent::PointerButton { event } => {
            state.record_user_input();
            handle_pointer_button::<B>(state, &event);
        }
        InputEvent::PointerAxis { event } => {
            state.record_user_input();
            handle_pointer_axis::<B>(state, &event);
        }
        InputEvent::GestureSwipeBegin { event } => {
            state.record_user_input();
            handle_gesture_swipe_begin::<B>(state, &event);
        }
        InputEvent::GestureSwipeUpdate { event } => {
            state.record_user_input();
            handle_gesture_swipe_update::<B>(state, &event);
        }
        InputEvent::GestureSwipeEnd { event } => {
            state.record_user_input();
            handle_gesture_swipe_end::<B>(state, &event);
        }
        InputEvent::GesturePinchBegin { event } => {
            state.record_user_input();
            handle_gesture_pinch_begin::<B>(state, &event);
        }
        InputEvent::GesturePinchUpdate { event } => {
            state.record_user_input();
            handle_gesture_pinch_update::<B>(state, &event);
        }
        InputEvent::GesturePinchEnd { event } => {
            state.record_user_input();
            handle_gesture_pinch_end::<B>(state, &event);
        }
        InputEvent::GestureHoldBegin { event } => {
            state.record_user_input();
            handle_gesture_hold_begin::<B>(state, &event);
        }
        InputEvent::GestureHoldEnd { event } => {
            state.record_user_input();
            handle_gesture_hold_end::<B>(state, &event);
        }
        InputEvent::TouchDown { event } => {
            state.record_user_input();
            handle_touch_down::<B>(state, &event, physical_to_logical_scale);
        }
        InputEvent::TouchMotion { event } => {
            state.record_user_input();
            handle_touch_motion::<B>(state, &event, physical_to_logical_scale);
        }
        InputEvent::TouchUp { event } => {
            state.record_user_input();
            handle_touch_up::<B>(state, &event);
        }
        InputEvent::TouchCancel { .. } => {
            state.record_user_input();
            handle_touch_cancel(state);
        }
        InputEvent::TouchFrame { .. } => {
            handle_touch_frame(state);
        }
        InputEvent::TabletToolAxis { event } => {
            state.record_user_input();
            handle_tablet_tool_axis::<B>(state, &event, physical_to_logical_scale);
        }
        InputEvent::TabletToolProximity { event } => {
            state.record_user_input();
            handle_tablet_tool_proximity::<B>(state, &event, physical_to_logical_scale);
        }
        InputEvent::TabletToolTip { event } => {
            state.record_user_input();
            handle_tablet_tool_tip::<B>(state, &event, physical_to_logical_scale);
        }
        InputEvent::TabletToolButton { event } => {
            state.record_user_input();
            handle_tablet_tool_button::<B>(state, &event);
        }
        InputEvent::DeviceAdded { .. }
        | InputEvent::DeviceRemoved { .. }
        | InputEvent::SwitchToggle { .. }
        | InputEvent::Special(_) => {}
    }
}

fn filter_pressed_key(
    comp_state: &CompositorState,
    modifiers: &smithay::input::keyboard::ModifiersState,
    handle: &KeysymHandle<'_>,
    xwayland_keyboard_grab_active: bool,
    shortcuts_inhibited: bool,
) -> FilterResult<KeyboardAction> {
    let modified = handle.modified_sym();
    // Highest priority: hardcoded VT switching ahead of session lock, XWayland keyboard grabs,
    // shortcut inhibitors, exclusive layers, switcher, popup grabs, and user config bindings so
    // a broken config, locker, or grab can never trap the user on TTY3.
    let vt_switch = resolve_vt_switch_keysym(modified, &handle.raw_syms());
    if let Some(vt) = vt_switch {
        return FilterResult::Intercept(KeyboardAction::SwitchVt(vt));
    }

    let flags = ModifierFlags::NONE
        .with_super(modifiers.logo)
        .with_shift(modifiers.shift)
        .with_alt(modifiers.alt)
        .with_ctrl(modifiers.ctrl);

    // While locked (`ext-session-lock-v1`), suppress all normal compositor keybindings
    // (allowing only explicit safe hardware controls such as DPMS toggle) and route keys
    // straight to the active lock surface.
    if comp_state.is_session_locked() {
        if let Some(action) = match_config_keybinding(comp_state, flags, handle)
            && session_lock::is_key_action_allowed_while_locked(&action)
        {
            return FilterResult::Intercept(KeyboardAction::Compositor(action));
        }
        return FilterResult::Forward;
    }

    // Active `zwp_xwayland_keyboard_grab_v1` or `zwp_keyboard_shortcuts_inhibit_v1` on the
    // focused surface forwards all non-VT keys straight to the client without intercepting
    // compositor keybindings.
    if should_forward_key_for_xwayland_grab(xwayland_keyboard_grab_active, vt_switch)
        || shortcuts_inhibited
    {
        return FilterResult::Forward;
    }

    // Hold-Alt window switcher owns navigation, close, cancel, and commit keys while open.
    if comp_state.core.switcher.is_active() {
        return intercept_active_switcher_key(comp_state, modifiers, modified, handle);
    }

    if modified.raw() == keysyms::KEY_Escape
        && (comp_state
            .active_popup_grab
            .as_ref()
            .is_some_and(|grab| !grab.has_ended())
            || (comp_state.layer_focus.is_none() && layer_shell::has_open_layer_popups(comp_state)))
    {
        return FilterResult::Intercept(KeyboardAction::DismissPopupGrab);
    }

    if let Some(action) = match_config_keybinding(comp_state, flags, handle) {
        return FilterResult::Intercept(KeyboardAction::Compositor(action));
    }

    FilterResult::Forward
}

fn handle_keyboard<B: InputBackend>(state: &mut CompositorState, event: &B::KeyboardKeyEvent) {
    let serial = SERIAL_COUNTER.next_serial();
    let time = Event::time_msec(event);
    let keycode = event.key_code();
    let key_state = event.state();

    if key_state == KeyState::Pressed {
        state.record_input_serial(serial);
    }

    if state
        .active_popup_grab
        .as_ref()
        .is_some_and(smithay::desktop::PopupGrab::has_ended)
    {
        state.active_popup_grab = None;
    }

    let session_locked = state.is_session_locked();
    if session_locked {
        session_lock::ensure_lock_keyboard_focus(state, serial);
    }

    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };

    // Query keyboard focus & grabs BEFORE entering `keyboard.input(...)` because Smithay holds
    // the internal keyboard mutex while running the filter closure.
    let xwayland_keyboard_grab_active =
        !session_locked && xwayland_grab::is_active_keyboard_grab(state, &keyboard);
    let shortcuts_inhibited = !session_locked
        && keyboard.current_focus().as_ref().is_some_and(|target| {
            security::is_surface_shortcuts_inhibited(&state.seat, target.wl_surface_ref())
        });

    let mut commit_switcher_on_release = false;
    let action = keyboard.input::<KeyboardAction, _>(
        state,
        keycode,
        key_state,
        serial,
        time,
        |comp_state, modifiers, handle| {
            comp_state.modifiers = *modifiers;
            if key_state != KeyState::Pressed {
                if should_commit_switcher_on_key_event(
                    comp_state.core.switcher.is_active(),
                    key_state,
                    modifiers.alt,
                ) {
                    commit_switcher_on_release = true;
                }
                return FilterResult::Forward;
            }
            filter_pressed_key(
                comp_state,
                modifiers,
                &handle,
                xwayland_keyboard_grab_active,
                shortcuts_inhibited,
            )
        },
    );

    if commit_switcher_on_release {
        state.switcher_commit(serial);
    }

    if let Some(action) = action {
        match action {
            KeyboardAction::SwitchVt(vt) => {
                state.switcher_cancel(serial);
                pointer_constraints::deactivate_active_constraint(state);
                state.pending_vt_switch = Some(vt);
            }
            KeyboardAction::DismissPopupGrab => {
                pointer_constraints::deactivate_active_constraint(state);
                dismiss_active_popup_grab(state, serial, time);
            }
            KeyboardAction::SwitcherStepForward => state.switcher_step(false),
            KeyboardAction::SwitcherStepBackward => state.switcher_step(true),
            KeyboardAction::SwitcherCommit => state.switcher_commit(serial),
            KeyboardAction::SwitcherCancel => state.switcher_cancel(serial),
            KeyboardAction::SwitcherCloseSelected => state.switcher_close_selected(),
            KeyboardAction::Swallow => {}
            KeyboardAction::Compositor(key_action) => state.execute_key_action(&key_action, serial),
        }
    }
}

fn intercept_active_switcher_key(
    comp_state: &CompositorState,
    modifiers: &smithay::input::keyboard::ModifiersState,
    modified: Keysym,
    handle: &KeysymHandle<'_>,
) -> FilterResult<KeyboardAction> {
    if let Some(sw_action) = switcher_keysym_action(modified, modifiers.shift)
        .or_else(|| switcher_key_action(modified, &handle.raw_syms(), modifiers.shift))
    {
        return FilterResult::Intercept(match sw_action {
            SwitcherKeyAction::StepForward => KeyboardAction::SwitcherStepForward,
            SwitcherKeyAction::StepBackward => KeyboardAction::SwitcherStepBackward,
            SwitcherKeyAction::Cancel => KeyboardAction::SwitcherCancel,
            SwitcherKeyAction::CloseSelected => KeyboardAction::SwitcherCloseSelected,
            SwitcherKeyAction::Commit => KeyboardAction::SwitcherCommit,
        });
    }

    let flags = ModifierFlags::NONE
        .with_super(modifiers.logo)
        .with_shift(modifiers.shift)
        .with_alt(modifiers.alt)
        .with_ctrl(modifiers.ctrl);
    if let Some(action) = match_config_keybinding(comp_state, flags, handle) {
        match action {
            KeyAction::SwitcherNext => {
                return FilterResult::Intercept(KeyboardAction::SwitcherStepForward);
            }
            KeyAction::SwitcherPrev => {
                return FilterResult::Intercept(KeyboardAction::SwitcherStepBackward);
            }
            _ => {}
        }
    }

    if is_modifier_keysym(modified) || handle.raw_syms().iter().copied().any(is_modifier_keysym) {
        return FilterResult::Forward;
    }
    FilterResult::Intercept(KeyboardAction::Swallow)
}

fn dismiss_active_popup_grab(state: &mut CompositorState, serial: Serial, time: u32) {
    if let Some(mut grab) = state.active_popup_grab.take() {
        let root_surface = grab.ungrab(PopupUngrabStrategy::All);
        if let Some(pointer) = state.seat.get_pointer()
            && pointer.is_grabbed()
        {
            pointer.unset_grab(state, serial, time);
        }
        if let Some(keyboard) = state.seat.get_keyboard() {
            if keyboard.is_grabbed() {
                keyboard.unset_grab(state);
            }
            let restore_window = root_surface
                .as_ref()
                .is_some_and(|root| layer_shell::is_non_focusable_layer_surface(state, root));
            if restore_window {
                if let Some(window_id) = state.core.windows.focused() {
                    state.apply_focus_to_window(window_id, serial);
                } else {
                    keyboard.set_focus(state, None, serial);
                }
            } else {
                keyboard.set_focus(state, root_surface.map(KeyboardFocusTarget::Wayland), serial);
            }
        }
        state.mark_all_outputs_dirty();
        debug!("dismissed active xdg popup grab");
    }
    let _ = layer_shell::dismiss_layer_popups_outside(state, None);
}

/// Matches a pressed key against `state.config.keybindings`, preferring zero-allocation static
/// keysym lookups on the hot path and checking both modified and base raw keysyms.
fn match_config_keybinding(
    state: &CompositorState,
    flags: ModifierFlags,
    handle: &KeysymHandle<'_>,
) -> Option<KeyAction> {
    let modified = handle.modified_sym();
    if let Some(action) = match_keysym(&state.config, flags, modified) {
        return Some(action);
    }

    for raw_sym in handle.raw_syms() {
        if raw_sym != modified
            && let Some(action) = match_keysym(&state.config, flags, raw_sym)
        {
            return Some(action);
        }
    }

    None
}

fn match_keysym(
    config: &gwm_core::GwmConfig,
    flags: ModifierFlags,
    keysym: Keysym,
) -> Option<KeyAction> {
    if let Some(static_name) = keysym_static_name(keysym) {
        return config.match_keybinding(flags, static_name).cloned();
    }
    let dynamic_name = xkb::keysym_get_name(keysym);
    if dynamic_name.is_empty() {
        return None;
    }
    config.match_keybinding(flags, &dynamic_name).cloned()
}

/// Zero-allocation static name table for common XKB keysyms on the keyboard hot path.
const fn keysym_static_name(keysym: Keysym) -> Option<&'static str> {
    match keysym.raw() {
        keysyms::KEY_space => Some("space"),
        keysyms::KEY_Return | keysyms::KEY_KP_Enter => Some("return"),
        keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab => Some("tab"),
        keysyms::KEY_Escape => Some("escape"),
        keysyms::KEY_BackSpace => Some("backspace"),
        keysyms::KEY_Delete => Some("delete"),
        keysyms::KEY_Left => Some("left"),
        keysyms::KEY_Right => Some("right"),
        keysyms::KEY_Up => Some("up"),
        keysyms::KEY_Down => Some("down"),
        keysyms::KEY_bracketleft => Some("bracketleft"),
        keysyms::KEY_bracketright => Some("bracketright"),
        keysyms::KEY_0 => Some("0"),
        keysyms::KEY_1 => Some("1"),
        keysyms::KEY_2 => Some("2"),
        keysyms::KEY_3 => Some("3"),
        keysyms::KEY_4 => Some("4"),
        keysyms::KEY_5 => Some("5"),
        keysyms::KEY_6 => Some("6"),
        keysyms::KEY_7 => Some("7"),
        keysyms::KEY_8 => Some("8"),
        keysyms::KEY_9 => Some("9"),
        keysyms::KEY_a | keysyms::KEY_A => Some("a"),
        keysyms::KEY_b | keysyms::KEY_B => Some("b"),
        keysyms::KEY_c | keysyms::KEY_C => Some("c"),
        keysyms::KEY_d | keysyms::KEY_D => Some("d"),
        keysyms::KEY_e | keysyms::KEY_E => Some("e"),
        keysyms::KEY_f | keysyms::KEY_F => Some("f"),
        keysyms::KEY_g | keysyms::KEY_G => Some("g"),
        keysyms::KEY_h | keysyms::KEY_H => Some("h"),
        keysyms::KEY_i | keysyms::KEY_I => Some("i"),
        keysyms::KEY_j | keysyms::KEY_J => Some("j"),
        keysyms::KEY_k | keysyms::KEY_K => Some("k"),
        keysyms::KEY_l | keysyms::KEY_L => Some("l"),
        keysyms::KEY_m | keysyms::KEY_M => Some("m"),
        keysyms::KEY_n | keysyms::KEY_N => Some("n"),
        keysyms::KEY_o | keysyms::KEY_O => Some("o"),
        keysyms::KEY_p | keysyms::KEY_P => Some("p"),
        keysyms::KEY_q | keysyms::KEY_Q => Some("q"),
        keysyms::KEY_r | keysyms::KEY_R => Some("r"),
        keysyms::KEY_s | keysyms::KEY_S => Some("s"),
        keysyms::KEY_t | keysyms::KEY_T => Some("t"),
        keysyms::KEY_u | keysyms::KEY_U => Some("u"),
        keysyms::KEY_v | keysyms::KEY_V => Some("v"),
        keysyms::KEY_w | keysyms::KEY_W => Some("w"),
        keysyms::KEY_x | keysyms::KEY_X => Some("x"),
        keysyms::KEY_y | keysyms::KEY_Y => Some("y"),
        keysyms::KEY_z | keysyms::KEY_Z => Some("z"),
        keysyms::KEY_F1 => Some("f1"),
        keysyms::KEY_F2 => Some("f2"),
        keysyms::KEY_F3 => Some("f3"),
        keysyms::KEY_F4 => Some("f4"),
        keysyms::KEY_F5 => Some("f5"),
        keysyms::KEY_F6 => Some("f6"),
        keysyms::KEY_F7 => Some("f7"),
        keysyms::KEY_F8 => Some("f8"),
        keysyms::KEY_F9 => Some("f9"),
        keysyms::KEY_F10 => Some("f10"),
        keysyms::KEY_F11 => Some("f11"),
        keysyms::KEY_F12 => Some("f12"),
        keysyms::KEY_XF86AudioRaiseVolume => Some("xf86audioraisevolume"),
        keysyms::KEY_XF86AudioLowerVolume => Some("xf86audiolowervolume"),
        keysyms::KEY_XF86AudioMute => Some("xf86audiomute"),
        keysyms::KEY_XF86AudioPlay | keysyms::KEY_XF86AudioPause => Some("xf86audioplay"),
        keysyms::KEY_XF86AudioNext => Some("xf86audionext"),
        keysyms::KEY_XF86AudioPrev => Some("xf86audioprev"),
        keysyms::KEY_Print | keysyms::KEY_Sys_Req => Some("print"),
        _ => None,
    }
}

/// Raw and accelerated relative pointer motion payload for `zwp_relative_pointer_v1`.
#[derive(Copy, Clone, Debug)]
struct RelativeMotionPayload {
    delta: Point<f64, Logical>,
    delta_unaccel: Point<f64, Logical>,
    utime: u64,
}

/// Dispatches a coalesced unconstrained desktop relative pointer motion accumulated by
/// [`gwm_core::DesktopPointerCoalescer`].
pub(crate) fn process_coalesced_relative_motion(
    state: &mut CompositorState,
    motion: CoalescedRelativeMotion,
) {
    if motion.is_zero() {
        return;
    }
    state.record_user_input();
    process_relative_motion_values(
        state,
        Point::<f64, Logical>::new(motion.dx, motion.dy),
        Point::<f64, Logical>::new(motion.dx_unaccel, motion.dy_unaccel),
        motion.utime_us,
        motion.time_msec,
    );
}

/// Dispatches a coalesced unconstrained desktop absolute pointer motion accumulated by
/// [`gwm_core::DesktopPointerCoalescer`].
pub(crate) fn process_coalesced_absolute_motion(
    state: &mut CompositorState,
    motion: CoalescedAbsoluteMotion,
) {
    state.record_user_input();
    process_absolute_motion_values(
        state,
        LogicalPoint::new(motion.x, motion.y),
        motion.utime_us,
        motion.time_msec,
    );
}

fn handle_pointer_motion<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::PointerMotionEvent,
) {
    process_relative_motion_values(
        state,
        event.delta(),
        event.delta_unaccel(),
        Event::time(event),
        Event::time_msec(event),
    );
}

fn process_relative_motion_values(
    state: &mut CompositorState,
    delta: Point<f64, Logical>,
    delta_unaccel: Point<f64, Logical>,
    utime: u64,
    time: u32,
) {
    let relative = RelativeMotionPayload {
        delta,
        delta_unaccel,
        utime,
    };

    match pointer_constraints::evaluate_pointer_motion(state, delta) {
        ConstrainedMotion::Locked { surface, origin } => {
            dispatch_locked_relative_motion(state, (surface, origin), relative);
        }
        ConstrainedMotion::Confined(confined_pos) => {
            dispatch_mapped_pointer_motion(state, confined_pos, None, Some(relative), time);
        }
        ConstrainedMotion::Unconstrained => {
            let proposed = LogicalPoint::new(
                state.pointer_location.x + delta.x,
                state.pointer_location.y + delta.y,
            );
            let move_result = state
                .core
                .topology
                .map_cursor_move(state.pointer_location, proposed);
            dispatch_mapped_pointer_motion(
                state,
                move_result.position,
                move_result.crossed_seam,
                Some(relative),
                time,
            );
        }
    }
}

fn handle_pointer_motion_absolute<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::PointerMotionAbsoluteEvent,
    physical_to_logical_scale: Option<f64>,
) {
    let raw = match physical_to_logical_scale {
        Some(scale) if scale.is_finite() && scale > 0.0 => {
            LogicalPoint::new(event.x() / scale, event.y() / scale)
        }
        _ => {
            let total_size = to_smithay_size(state.core.topology.total_bounding_size());
            from_smithay_point(event.position_transformed(total_size))
        }
    };
    process_absolute_motion_values(state, raw, Event::time(event), Event::time_msec(event));
}

fn process_absolute_motion_values(
    state: &mut CompositorState,
    raw: LogicalPoint,
    utime: u64,
    time: u32,
) {
    let synthetic_delta = state
        .last_raw_pointer
        .map(|prev| Point::<f64, Logical>::new(raw.x - prev.x, raw.y - prev.y));
    state.last_raw_pointer = Some(raw);

    let relative = synthetic_delta.map(|delta| RelativeMotionPayload {
        delta,
        delta_unaccel: delta,
        utime,
    });

    if let Some(delta) = synthetic_delta {
        match pointer_constraints::evaluate_pointer_motion(state, delta) {
            ConstrainedMotion::Locked { surface, origin } => {
                if let Some(payload) = relative {
                    dispatch_locked_relative_motion(state, (surface, origin), payload);
                }
                return;
            }
            ConstrainedMotion::Confined(confined_pos) => {
                dispatch_mapped_pointer_motion(state, confined_pos, None, relative, time);
                return;
            }
            ConstrainedMotion::Unconstrained => {}
        }
    } else if pointer_constraints::is_pointer_locked(state) {
        return;
    }

    let prev_output = state
        .core
        .topology
        .output_at(state.pointer_location)
        .map(|(id, _)| id);
    let mapped = map_absolute_pointer(&state.core.topology, state.pointer_location, raw);
    let next_output = state.core.topology.output_at(mapped).map(|(id, _)| id);
    let crossed_seam = match (prev_output, next_output) {
        (Some(from), Some(to)) if from != to => Some((from, to)),
        _ => None,
    };

    dispatch_mapped_pointer_motion(state, mapped, crossed_seam, relative, time);
}

/// Maps an absolute host pointer coordinate (nested `--winit`) into active topology bounds
/// without delta accumulation or Y-warping, keeping the compositor cursor pixel-locked onto
/// the visible host OS cursor inside every active output while clamping smoothly in dead space.
fn map_absolute_pointer(
    topology: &Topology,
    fallback: LogicalPoint,
    raw: LogicalPoint,
) -> LogicalPoint {
    if let Some((_, record)) = topology.output_at(raw) {
        return clamp_point_inside_output(raw, record.spec.logical_bounds);
    }

    // Prefer an active output whose horizontal span contains `raw.x` (e.g. dead space directly
    // above or below `HDMI-A-1`) so crossing the vertical seam at any height never stalls.
    if let Some((_, record)) = topology.iter().find(|(_, record)| {
        record.presence == OutputPresence::Active
            && raw.x >= f64::from(record.spec.logical_bounds.x)
            && raw.x < f64::from(record.spec.logical_bounds.right())
    }) {
        return clamp_point_inside_output(raw, record.spec.logical_bounds);
    }

    let mut best: Option<(f64, LogicalPoint)> = None;
    for (_, record) in topology.iter() {
        if record.presence != OutputPresence::Active {
            continue;
        }
        let clamped = clamp_point_inside_output(raw, record.spec.logical_bounds);
        let dx = raw.x - clamped.x;
        let dy = raw.y - clamped.y;
        let dist_sq = dx * dx + dy * dy;
        if best.is_none_or(|(best_dist, _)| dist_sq < best_dist) {
            best = Some((dist_sq, clamped));
        }
    }

    best.map_or(fallback, |(_, point)| point)
}

fn clamp_point_inside_output(point: LogicalPoint, bounds: gwm_core::LogicalRect) -> LogicalPoint {
    let min_x = f64::from(bounds.x);
    let min_y = f64::from(bounds.y);
    let max_x = f64::from(bounds.right().saturating_sub(1)).max(min_x);
    let max_y = f64::from(bounds.bottom().saturating_sub(1)).max(min_y);
    LogicalPoint::new(point.x.clamp(min_x, max_x), point.y.clamp(min_y, max_y))
}

/// Resolves the topmost Wayland surface under `point` respecting layer-shell Z-order:
/// `Overlay`/`Top` layers -> mapped `xdg_toplevel` windows (+ popups) -> `Bottom`/`Background`.
fn surface_under_pointer_z_order(
    state: &CompositorState,
    point: LogicalPoint,
) -> Option<(WlSurface, Point<f64, Logical>)> {
    if state.is_session_locked() {
        return session_lock::lock_surface_under(state, point)
            .map(|(surface, origin, _)| (surface, origin));
    }
    if let Some((surface, origin, _)) =
        layer_shell::surface_under_layers(state, point, &FOREGROUND_LAYERS)
    {
        return Some((surface, origin));
    }
    if let Some(hit) = state.surface_under_pointer(point) {
        return Some(hit);
    }
    layer_shell::surface_under_layers(state, point, &BACKGROUND_LAYERS)
        .map(|(surface, origin, _)| (surface, origin))
}

fn dispatch_locked_relative_motion(
    state: &mut CompositorState,
    focus: (WlSurface, Point<f64, Logical>),
    relative: RelativeMotionPayload,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    pointer.relative_motion(
        state,
        Some(focus),
        &RelativeMotionEvent {
            delta: relative.delta,
            delta_unaccel: relative.delta_unaccel,
            utime: relative.utime,
        },
    );
    pointer.frame(state);
}

fn dispatch_mapped_pointer_motion(
    state: &mut CompositorState,
    position: LogicalPoint,
    crossed_seam: Option<(OutputId, OutputId)>,
    relative: Option<RelativeMotionPayload>,
    time: u32,
) {
    let serial = SERIAL_COUNTER.next_serial();
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };

    state.pointer_location = position;

    if let Some((from_id, to_id)) = crossed_seam {
        // Immediately dirty both the exited and entered outputs so the old output clears its
        // cursor and the new output draws the post-seam-warp coordinates on the very same tick.
        state.transition_dnd_icon_output(from_id, to_id);
        state.mark_output_dirty(from_id);
        state.mark_output_dirty(to_id);
        debug!(?from_id, ?to_id, pos = ?position, "cursor crossed monitor seam");
    }

    // While locked (`ext-session-lock-v1`), route pointer focus strictly to the active lock
    // surface under the cursor (never exposing desktop windows, SSD titlebars, or layers).
    let (under, compositor_cursor) = if state.is_session_locked() {
        state.set_hovered_ssd_button(None);
        if let Some((surface, origin, _)) = session_lock::lock_surface_under(state, position) {
            (Some((surface, origin)), None)
        } else {
            (None, Some(CursorIcon::Default))
        }
    } else if state.grab_owns_cursor_mapping {
        state.set_hovered_ssd_button(None);
        (None, None)
    } else if state.dnd_grab_active {
        // During a client DnD grab, keep hit-testing foreground layers and windows so Smithay's
        // `DnDGrab` delivers `wl_data_device::enter/motion/leave`, but do not highlight SSD
        // buttons or clobber the client's DnD cursor shape when crossing empty space/titlebars.
        state.set_hovered_ssd_button(None);
        let under = layer_shell::surface_under_layers(state, position, &FOREGROUND_LAYERS)
            .map(|(surface, origin, _)| (surface, origin))
            .or_else(|| surface_under_pointer_z_order(state, position));
        (under, None)
    } else if let Some((surface, origin, _)) =
        layer_shell::surface_under_layers(state, position, &FOREGROUND_LAYERS)
    {
        state.set_hovered_ssd_button(None);
        (Some((surface, origin)), None)
    } else if let Some((window_id, hit)) = state.ssd_hit_under(position) {
        match hit {
            SsdHit::Button(btn) => {
                state.set_hovered_ssd_button(Some((window_id, btn)));
                (None, Some(CursorIcon::Pointer))
            }
            SsdHit::Titlebar => {
                state.set_hovered_ssd_button(None);
                (None, Some(CursorIcon::Default))
            }
            SsdHit::Resize(edge) => {
                state.set_hovered_ssd_button(None);
                (
                    None,
                    Some(window_ops::ResizeEdges::from(edge).cursor_icon()),
                )
            }
            SsdHit::Client | SsdHit::None => {
                state.set_hovered_ssd_button(None);
                let hit = surface_under_pointer_z_order(state, position);
                let fallback = hit.is_none().then_some(CursorIcon::Default);
                (hit, fallback)
            }
        }
    } else {
        state.set_hovered_ssd_button(None);
        let hit = surface_under_pointer_z_order(state, position);
        let fallback = hit.is_none().then_some(CursorIcon::Default);
        (hit, fallback)
    };

    if let Some(icon) = compositor_cursor {
        let desired = CursorImageStatus::Named(icon);
        if *state.cursor.status() != desired {
            state.cursor.set_status(desired);
            state.mark_pointer_outputs_dirty(position);
        }
    }

    if pointer.current_focus().as_ref() != under.as_ref().map(|(s, _)| s) {
        pointer_constraints::deactivate_active_constraint(state);
    }

    pointer.motion(
        state,
        under.clone(),
        &MotionEvent {
            location: to_smithay_point(position),
            serial,
            time,
        },
    );
    if let Some(payload) = relative {
        pointer.relative_motion(
            state,
            under.clone(),
            &RelativeMotionEvent {
                delta: payload.delta,
                delta_unaccel: payload.delta_unaccel,
                utime: payload.utime,
            },
        );
    }
    pointer.frame(state);

    if let Some((ref surface, origin)) = under {
        let _ = pointer_constraints::maybe_activate_constraint(state, surface, origin);
    }
}

/// Handles popup click-outside dismissal on pointer press for both grabbed `xdg_popup`s and
/// ungrabbed layer-shell `xdg_popup`s.
///
/// Returns `true` when an active popup grab was dismissed and the dismissal press should be
/// consumed without forwarding an accidental click underneath.
fn maybe_dismiss_popup_on_press(
    state: &mut CompositorState,
    pointer: &smithay::input::pointer::PointerHandle<CompositorState>,
    was_grabbed: bool,
    serial: Serial,
    time: u32,
) -> bool {
    let pos = state.pointer_location;
    let clicked_popup_root = surface_under_pointer_z_order(state, pos)
        .and_then(|(surface, _)| popup_root_for_clicked_surface(state, &surface));

    // Dismiss an active `xdg_popup` grab whenever the click lands outside its popup tree —
    // including clicks on the parent layer-shell bar (same client) where Smithay's default
    // `PopupPointerGrab` would otherwise keep the popup open.
    if let Some(grab) = state.active_popup_grab.as_ref()
        && !grab.has_ended()
    {
        let grab_root = grab
            .keyboard_grab_start_data()
            .focus
            .as_ref()
            .map(KeyboardFocusTarget::wl_surface_ref);
        let target = if clicked_popup_root.is_some() && clicked_popup_root.as_ref() == grab_root {
            PopupClickTarget::InsidePopup
        } else {
            PopupClickTarget::OutsidePopup
        };
        if should_dismiss_popup_on_click(ButtonState::Pressed, target) {
            dismiss_active_popup_grab(state, serial, time);
            let under = surface_under_pointer_z_order(state, pos);
            let focus_serial = SERIAL_COUNTER.next_serial();
            if pointer.current_focus().as_ref() != under.as_ref().map(|(s, _)| s) {
                pointer_constraints::deactivate_active_constraint(state);
            }
            pointer.motion(
                state,
                under,
                &MotionEvent {
                    location: to_smithay_point(pos),
                    serial: focus_serial,
                    time,
                },
            );
            pointer.frame(state);
            return true;
        }
    } else if !was_grabbed {
        // Also dismiss ungrabbed layer-shell `xdg_popup`s (e.g. Quickshell `PopupWindow`s
        // opened without an explicit grab) when clicking anywhere outside them on any output.
        let _ = layer_shell::dismiss_layer_popups_outside(state, clicked_popup_root.as_ref());
    }
    false
}

/// Re-evaluates pointer focus at the current cursor location after unlocking the session so the
/// underlying desktop surface immediately receives `wl_pointer::enter`.
pub(crate) fn refresh_pointer_focus_after_unlock(state: &mut CompositorState) {
    let time = state.clock.now().as_millis();
    let pos = state.pointer_location;
    dispatch_mapped_pointer_motion(state, pos, None, None, time);
}

fn handle_pointer_button<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::PointerButtonEvent,
) {
    let serial = SERIAL_COUNTER.next_serial();
    let button = event.button_code();
    let button_state = event.state();
    let time = Event::time_msec(event);

    if button_state == ButtonState::Pressed {
        state.record_input_serial(serial);
        if !state.pressed_pointer_buttons.contains(&button) {
            state.pressed_pointer_buttons.push(button);
        }
    } else {
        state.pressed_pointer_buttons.retain(|b| *b != button);
    }

    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };

    if state.is_session_locked() {
        if button_state == ButtonState::Pressed
            && let Some((_, _, output_id)) =
                session_lock::lock_surface_under(state, state.pointer_location)
        {
            session_lock::focus_lock_surface_for_output(state, output_id, serial);
        }
        pointer.button(
            state,
            &ButtonEvent {
                button,
                state: button_state,
                serial,
                time,
            },
        );
        pointer.frame(state);
        return;
    }

    let was_grabbed = pointer.is_grabbed();

    if button_state == ButtonState::Pressed
        && maybe_dismiss_popup_on_press(state, &pointer, was_grabbed, serial, time)
    {
        return;
    }

    if button_state == ButtonState::Pressed
        && !was_grabbed
        && handle_ungrabbed_pointer_press(state, button, serial, time)
    {
        return;
    }

    pointer.button(
        state,
        &ButtonEvent {
            button,
            state: button_state,
            serial,
            time,
        },
    );
    pointer.frame(state);

    // Clear tracked popup grab once an outside click or client dismissal has ended it.
    if state
        .active_popup_grab
        .as_ref()
        .is_some_and(smithay::desktop::PopupGrab::has_ended)
    {
        state.active_popup_grab = None;
    }

    // Immediately re-evaluate pointer focus after ending any grab (e.g. MoveWindowGrab)
    // so subsequent clicks at the post-drag location never target stale pre-drag coordinates.
    if was_grabbed && !pointer.is_grabbed() {
        let pos = state.pointer_location;
        let under = surface_under_pointer_z_order(state, pos);
        let focus_serial = SERIAL_COUNTER.next_serial();
        if pointer.current_focus().as_ref() != under.as_ref().map(|(s, _)| s) {
            pointer_constraints::deactivate_active_constraint(state);
        }

        pointer.motion(
            state,
            under,
            &MotionEvent {
                location: to_smithay_point(pos),
                serial: focus_serial,
                time,
            },
        );
        pointer.frame(state);
    }
}

/// Processes an ungrabbed pointer button press against layers, compositor Super+click grabs,
/// SSD chrome (buttons, titlebar, resize edges), and managed windows.
///
/// Returns `true` when the press was consumed by the compositor (interactive move/resize grab,
/// SSD button/menu action, or modal dialog focus redirection) and must not be forwarded.
fn handle_ungrabbed_pointer_press(
    state: &mut CompositorState,
    button: u32,
    serial: Serial,
    time: u32,
) -> bool {
    let pos = state.pointer_location;

    if let Some((_, _, layer_surface)) =
        layer_shell::surface_under_layers(state, pos, &FOREGROUND_LAYERS)
    {
        state.last_titlebar_click = None;
        apply_layer_click_focus(state, &layer_surface, serial);
        return false;
    }

    if state.modifiers.logo
        && (button == BTN_LEFT || button == BTN_RIGHT)
        && let Some(window_id) = state
            .ssd_hit_under(pos)
            .map(|(id, _)| id)
            .or_else(|| state.window_under(pos).map(|(id, _)| id))
    {
        state.last_titlebar_click = None;
        state.raise_and_focus_window(window_id, serial);
        if state.active_modal_for(window_id).is_some() {
            return true;
        }
        if button == BTN_LEFT {
            window_ops::begin_compositor_move(state, window_id, button, serial);
            return true;
        }
        return window_ops::begin_compositor_quadrant_resize(state, window_id, button, serial);
    }

    if let Some((window_id, hit)) = state.ssd_hit_under(pos)
        && matches!(
            hit,
            SsdHit::Button(_) | SsdHit::Titlebar | SsdHit::Resize(_)
        )
    {
        if state.active_modal_for(window_id).is_some() {
            state.last_titlebar_click = None;
            state.raise_and_focus_window(window_id, serial);
            return true;
        }
        handle_ssd_titlebar_press(state, window_id, hit, button, serial, time);
        return true;
    }

    if let Some((window_id, _)) = state.window_under(pos) {
        state.last_titlebar_click = None;
        state.raise_and_focus_window(window_id, serial);
        return state.active_modal_for(window_id).is_some();
    }

    state.last_titlebar_click = None;
    if let Some((_, _, layer_surface)) =
        layer_shell::surface_under_layers(state, pos, &BACKGROUND_LAYERS)
    {
        apply_layer_click_focus(state, &layer_surface, serial);
    }
    false
}

fn handle_ssd_titlebar_press(
    state: &mut CompositorState,
    window_id: WindowId,
    hit: SsdHit,
    button: u32,
    serial: Serial,
    time: u32,
) {
    if button == BTN_RIGHT && matches!(hit, SsdHit::Titlebar) {
        state.last_titlebar_click = None;
        state.raise_and_focus_window(window_id, serial);
        state.request_window_menu(window_id, state.pointer_location);
        return;
    }

    if button != BTN_LEFT {
        state.last_titlebar_click = None;
        state.raise_and_focus_window(window_id, serial);
        return;
    }

    match hit {
        SsdHit::Button(SsdButton::Close) => {
            state.last_titlebar_click = None;
            let _ = state.close_window(window_id);
        }
        SsdHit::Button(SsdButton::Maximize) => {
            state.last_titlebar_click = None;
            state.raise_and_focus_window(window_id, serial);
            state.toggle_maximize(window_id);
        }
        SsdHit::Button(SsdButton::Minimize) => {
            state.last_titlebar_click = None;
            let _ = state.minimize_window(window_id, serial);
        }
        SsdHit::Titlebar => {
            state.raise_and_focus_window(window_id, serial);
            if is_titlebar_double_click(state.last_titlebar_click, window_id, time) {
                state.last_titlebar_click = None;
                state.toggle_maximize(window_id);
            } else {
                state.last_titlebar_click = Some((window_id, time));
                window_ops::begin_compositor_move(state, window_id, button, serial);
            }
        }
        SsdHit::Resize(edge) => {
            state.last_titlebar_click = None;
            state.raise_and_focus_window(window_id, serial);
            window_ops::begin_compositor_resize(
                state,
                window_id,
                button,
                serial,
                window_ops::ResizeEdges::from(edge),
            );
        }
        SsdHit::Client | SsdHit::None => {}
    }
}

fn apply_layer_click_focus(
    state: &mut CompositorState,
    layer_surface: &smithay::desktop::LayerSurface,
    serial: Serial,
) {
    match layer_surface.cached_state().keyboard_interactivity {
        KeyboardInteractivity::OnDemand => {
            if !state.has_exclusive_layer_focus() {
                state.set_layer_keyboard_focus(layer_surface.wl_surface().clone(), false, serial);
            }
        }
        KeyboardInteractivity::Exclusive => {
            state.set_layer_keyboard_focus(layer_surface.wl_surface().clone(), true, serial);
        }
        KeyboardInteractivity::None => {}
    }
}

fn handle_pointer_axis<B: InputBackend>(state: &mut CompositorState, event: &B::PointerAxisEvent) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };

    let source = event.source();
    let horizontal_amount = event
        .amount(Axis::Horizontal)
        .unwrap_or_else(|| event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.0);
    let vertical_amount = event
        .amount(Axis::Vertical)
        .unwrap_or_else(|| event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.0);

    let mut frame = AxisFrame::new(Event::time_msec(event)).source(source);
    if horizontal_amount != 0.0 {
        frame = frame.value(Axis::Horizontal, horizontal_amount);
        if let Some(discrete) = event.amount_v120(Axis::Horizontal) {
            frame = frame.v120(Axis::Horizontal, round_to_i32(discrete));
        }
    }
    if vertical_amount != 0.0 {
        frame = frame.value(Axis::Vertical, vertical_amount);
        if let Some(discrete) = event.amount_v120(Axis::Vertical) {
            frame = frame.v120(Axis::Vertical, round_to_i32(discrete));
        }
    }
    if source == AxisSource::Finger {
        if event.amount(Axis::Horizontal) == Some(0.0) {
            frame = frame.stop(Axis::Horizontal);
        }
        if event.amount(Axis::Vertical) == Some(0.0) {
            frame = frame.stop(Axis::Vertical);
        }
    }

    pointer.axis(state, frame);
    pointer.frame(state);
}

fn map_absolute_event_position<B, E>(
    state: &CompositorState,
    event: &E,
    physical_to_logical_scale: Option<f64>,
) -> LogicalPoint
where
    B: InputBackend,
    E: AbsolutePositionEvent<B>,
{
    let raw = match physical_to_logical_scale {
        Some(scale) if scale.is_finite() && scale > 0.0 => {
            LogicalPoint::new(event.x() / scale, event.y() / scale)
        }
        _ => {
            let total_size = to_smithay_size(state.core.topology.total_bounding_size());
            from_smithay_point(event.position_transformed(total_size))
        }
    };
    map_absolute_pointer(&state.core.topology, state.pointer_location, raw)
}

fn focus_target_at_point(state: &mut CompositorState, pos: LogicalPoint, serial: Serial) {
    if state.is_session_locked() {
        if let Some((_, _, output_id)) = session_lock::lock_surface_under(state, pos) {
            session_lock::focus_lock_surface_for_output(state, output_id, serial);
        }
        return;
    }
    if let Some((_, _, layer_surface)) =
        layer_shell::surface_under_layers(state, pos, &FOREGROUND_LAYERS)
    {
        apply_layer_click_focus(state, &layer_surface, serial);
    } else if let Some((window_id, _)) = state.window_under(pos) {
        state.raise_and_focus_window(window_id, serial);
    } else if let Some((_, _, layer_surface)) =
        layer_shell::surface_under_layers(state, pos, &BACKGROUND_LAYERS)
    {
        apply_layer_click_focus(state, &layer_surface, serial);
    }
}

fn handle_gesture_swipe_begin<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::GestureSwipeBeginEvent,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let serial = SERIAL_COUNTER.next_serial();
    pointer.gesture_swipe_begin(
        state,
        &GestureSwipeBeginEvent {
            serial,
            time: Event::time_msec(event),
            fingers: event.fingers(),
        },
    );
}

fn handle_gesture_swipe_update<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::GestureSwipeUpdateEvent,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    pointer.gesture_swipe_update(
        state,
        &PointerGestureSwipeUpdateEvent {
            time: Event::time_msec(event),
            delta: event.delta(),
        },
    );
}

fn handle_gesture_swipe_end<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::GestureSwipeEndEvent,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let serial = SERIAL_COUNTER.next_serial();
    pointer.gesture_swipe_end(
        state,
        &GestureSwipeEndEvent {
            serial,
            time: Event::time_msec(event),
            cancelled: event.cancelled(),
        },
    );
}

fn handle_gesture_pinch_begin<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::GesturePinchBeginEvent,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let serial = SERIAL_COUNTER.next_serial();
    pointer.gesture_pinch_begin(
        state,
        &GesturePinchBeginEvent {
            serial,
            time: Event::time_msec(event),
            fingers: event.fingers(),
        },
    );
}

fn handle_gesture_pinch_update<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::GesturePinchUpdateEvent,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    pointer.gesture_pinch_update(
        state,
        &PointerGesturePinchUpdateEvent {
            time: Event::time_msec(event),
            delta: event.delta(),
            scale: event.scale(),
            rotation: event.rotation(),
        },
    );
}

fn handle_gesture_pinch_end<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::GesturePinchEndEvent,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let serial = SERIAL_COUNTER.next_serial();
    pointer.gesture_pinch_end(
        state,
        &GesturePinchEndEvent {
            serial,
            time: Event::time_msec(event),
            cancelled: event.cancelled(),
        },
    );
}

fn handle_gesture_hold_begin<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::GestureHoldBeginEvent,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let serial = SERIAL_COUNTER.next_serial();
    pointer.gesture_hold_begin(
        state,
        &GestureHoldBeginEvent {
            serial,
            time: Event::time_msec(event),
            fingers: event.fingers(),
        },
    );
}

fn handle_gesture_hold_end<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::GestureHoldEndEvent,
) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let serial = SERIAL_COUNTER.next_serial();
    pointer.gesture_hold_end(
        state,
        &GestureHoldEndEvent {
            serial,
            time: Event::time_msec(event),
            cancelled: event.cancelled(),
        },
    );
}

fn handle_touch_down<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::TouchDownEvent,
    physical_to_logical_scale: Option<f64>,
) {
    let Some(touch) = state.seat.get_touch() else {
        return;
    };
    let serial = SERIAL_COUNTER.next_serial();
    let time = Event::time_msec(event);
    let pos = map_absolute_event_position::<B, _>(state, event, physical_to_logical_scale);
    focus_target_at_point(state, pos, serial);
    let under = surface_under_pointer_z_order(state, pos);
    touch.down(
        state,
        under,
        &TouchDownEvent {
            slot: event.slot(),
            location: to_smithay_point(pos),
            serial,
            time,
        },
    );
}

fn handle_touch_motion<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::TouchMotionEvent,
    physical_to_logical_scale: Option<f64>,
) {
    let Some(touch) = state.seat.get_touch() else {
        return;
    };
    let time = Event::time_msec(event);
    let pos = map_absolute_event_position::<B, _>(state, event, physical_to_logical_scale);
    let under = surface_under_pointer_z_order(state, pos);
    touch.motion(
        state,
        under,
        &TouchMotionEvent {
            slot: event.slot(),
            location: to_smithay_point(pos),
            time,
        },
    );
}

fn handle_touch_up<B: InputBackend>(state: &mut CompositorState, event: &B::TouchUpEvent) {
    let Some(touch) = state.seat.get_touch() else {
        return;
    };
    let serial = SERIAL_COUNTER.next_serial();
    touch.up(
        state,
        &TouchUpEvent {
            slot: event.slot(),
            serial,
            time: Event::time_msec(event),
        },
    );
}

fn handle_touch_cancel(state: &mut CompositorState) {
    let Some(touch) = state.seat.get_touch() else {
        return;
    };
    touch.cancel(state);
}

fn handle_touch_frame(state: &mut CompositorState) {
    let Some(touch) = state.seat.get_touch() else {
        return;
    };
    touch.frame(state);
}

fn apply_tablet_tool_axes<B: InputBackend, E: TabletToolEvent<B>>(
    tool: &TabletToolHandle,
    event: &E,
) {
    if event.pressure_has_changed() {
        tool.pressure(event.pressure());
    }
    if event.distance_has_changed() {
        tool.distance(event.distance());
    }
    if event.tilt_has_changed() {
        tool.tilt(event.tilt());
    }
    if event.slider_has_changed() {
        tool.slider_position(event.slider_position());
    }
    if event.rotation_has_changed() {
        tool.rotation(event.rotation());
    }
    if event.wheel_has_changed() {
        tool.wheel(event.wheel_delta(), event.wheel_delta_discrete());
    }
}

fn handle_tablet_tool_proximity<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::TabletToolProximityEvent,
    physical_to_logical_scale: Option<f64>,
) {
    let tablet_seat = state.seat.tablet_seat();
    let display_handle = state.display_handle.clone();
    let tablet_desc = TabletDescriptor::from(&event.device());
    let tablet = tablet_seat.add_tablet::<CompositorState>(&display_handle, &tablet_desc);
    let tool = tablet_seat.add_tool::<CompositorState>(state, &display_handle, &event.tool());

    let time = Event::time_msec(event);
    let pos = map_absolute_event_position::<B, _>(state, event, physical_to_logical_scale);
    state.pointer_location = pos;

    match event.state() {
        ProximityState::In => {
            apply_tablet_tool_axes::<B, _>(&tool, event);
            if let Some(under) = surface_under_pointer_z_order(state, pos) {
                let serial = SERIAL_COUNTER.next_serial();
                tool.proximity_in(to_smithay_point(pos), under, &tablet, serial, time);
            }
        }
        ProximityState::Out => {
            tool.proximity_out(time);
        }
    }
}

fn handle_tablet_tool_axis<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::TabletToolAxisEvent,
    physical_to_logical_scale: Option<f64>,
) {
    let tablet_seat = state.seat.tablet_seat();
    let display_handle = state.display_handle.clone();
    let tablet_desc = TabletDescriptor::from(&event.device());
    let tablet = tablet_seat.add_tablet::<CompositorState>(&display_handle, &tablet_desc);
    let tool = tablet_seat.add_tool::<CompositorState>(state, &display_handle, &event.tool());

    let serial = SERIAL_COUNTER.next_serial();
    let time = Event::time_msec(event);
    let pos = map_absolute_event_position::<B, _>(state, event, physical_to_logical_scale);
    state.pointer_location = pos;
    let under = surface_under_pointer_z_order(state, pos);

    apply_tablet_tool_axes::<B, _>(&tool, event);
    tool.motion(to_smithay_point(pos), under, &tablet, serial, time);
}

fn handle_tablet_tool_tip<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::TabletToolTipEvent,
    physical_to_logical_scale: Option<f64>,
) {
    let tablet_seat = state.seat.tablet_seat();
    let display_handle = state.display_handle.clone();
    let tablet_desc = TabletDescriptor::from(&event.device());
    let tablet = tablet_seat.add_tablet::<CompositorState>(&display_handle, &tablet_desc);
    let tool = tablet_seat.add_tool::<CompositorState>(state, &display_handle, &event.tool());

    let serial = SERIAL_COUNTER.next_serial();
    let time = Event::time_msec(event);
    let pos = map_absolute_event_position::<B, _>(state, event, physical_to_logical_scale);
    state.pointer_location = pos;

    apply_tablet_tool_axes::<B, _>(&tool, event);
    match event.tip_state() {
        TabletToolTipState::Down => {
            focus_target_at_point(state, pos, serial);
            let under = surface_under_pointer_z_order(state, pos);
            tool.motion(to_smithay_point(pos), under, &tablet, serial, time);
            tool.tip_down(serial, time);
        }
        TabletToolTipState::Up => {
            let under = surface_under_pointer_z_order(state, pos);
            tool.motion(to_smithay_point(pos), under, &tablet, serial, time);
            tool.tip_up(time);
        }
    }
}

fn handle_tablet_tool_button<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::TabletToolButtonEvent,
) {
    let tablet_seat = state.seat.tablet_seat();
    let display_handle = state.display_handle.clone();
    let tool = tablet_seat.add_tool::<CompositorState>(state, &display_handle, &event.tool());
    let serial = SERIAL_COUNTER.next_serial();
    tool.button(
        event.button(),
        event.button_state(),
        serial,
        Event::time_msec(event),
    );
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::float_cmp))]
mod tests {
    use gwm_core::{GwmConfig, OverlayKind, SnapPreset};

    use super::*;

    #[test]
    fn config_keybinding_matches_default_shortcuts() {
        let cfg = GwmConfig::default();

        assert_eq!(
            match_keysym(&cfg, ModifierFlags::SUPER, Keysym::new(keysyms::KEY_space)),
            Some(KeyAction::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: None,
            })
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::SUPER.union(ModifierFlags::SHIFT),
                Keysym::new(keysyms::KEY_space),
            ),
            Some(KeyAction::ToggleOverlay {
                overlay: OverlayKind::CommandPalette,
                mode: Some(String::from("actions")),
            })
        );
        assert_eq!(
            match_keysym(&cfg, ModifierFlags::SUPER, Keysym::new(keysyms::KEY_v)),
            Some(KeyAction::ToggleOverlay {
                overlay: OverlayKind::Clipboard,
                mode: None,
            })
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::SUPER.union(ModifierFlags::SHIFT),
                Keysym::new(keysyms::KEY_E),
            ),
            Some(KeyAction::ToggleOverlay {
                overlay: OverlayKind::PowerMenu,
                mode: None,
            })
        );
        assert_eq!(
            match_keysym(&cfg, ModifierFlags::ALT, Keysym::new(keysyms::KEY_Tab)),
            Some(KeyAction::SwitcherNext)
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::ALT.union(ModifierFlags::SHIFT),
                Keysym::new(keysyms::KEY_ISO_Left_Tab),
            ),
            Some(KeyAction::SwitcherPrev)
        );
        assert_eq!(
            match_keysym(&cfg, ModifierFlags::SUPER, Keysym::new(keysyms::KEY_1)),
            Some(KeyAction::Snap(SnapPreset::DevSplitLeft))
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::SUPER.union(ModifierFlags::SHIFT),
                Keysym::new(keysyms::KEY_R),
            ),
            Some(KeyAction::ReloadConfig)
        );
        // Bare Escape is NOT hijacked as Quit so exclusive overlays receive it.
        assert_eq!(
            match_keysym(&cfg, ModifierFlags::NONE, Keysym::new(keysyms::KEY_Escape)),
            None
        );
    }

    #[test]
    fn config_keybinding_matches_audio_media_and_screenshot_keys() {
        let cfg = GwmConfig::default();

        // Hardware audio/media and screenshot keys match via zero-allocation static table.
        assert_eq!(
            keysym_static_name(Keysym::new(keysyms::KEY_XF86AudioRaiseVolume)),
            Some("xf86audioraisevolume")
        );
        assert_eq!(
            keysym_static_name(Keysym::new(keysyms::KEY_Print)),
            Some("print")
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::NONE,
                Keysym::new(keysyms::KEY_XF86AudioRaiseVolume)
            ),
            Some(KeyAction::AudioRaise)
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::NONE,
                Keysym::new(keysyms::KEY_XF86AudioLowerVolume)
            ),
            Some(KeyAction::AudioLower)
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::NONE,
                Keysym::new(keysyms::KEY_XF86AudioMute)
            ),
            Some(KeyAction::AudioMute)
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::NONE,
                Keysym::new(keysyms::KEY_XF86AudioPlay)
            ),
            Some(KeyAction::MediaPlayPause)
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::NONE,
                Keysym::new(keysyms::KEY_XF86AudioNext)
            ),
            Some(KeyAction::MediaNext)
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::NONE,
                Keysym::new(keysyms::KEY_XF86AudioPrev)
            ),
            Some(KeyAction::MediaPrev)
        );
        assert_eq!(
            match_keysym(&cfg, ModifierFlags::NONE, Keysym::new(keysyms::KEY_Print)),
            Some(KeyAction::ScreenshotOutput)
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::SUPER.union(ModifierFlags::SHIFT),
                Keysym::new(keysyms::KEY_S),
            ),
            Some(KeyAction::ScreenshotRegion)
        );
    }

    #[test]
    fn hold_alt_switcher_key_routing_and_release_commit_semantics() {
        // Release commits ONLY when switcher is active, key is Released, and Alt is no longer held.
        assert!(should_commit_switcher_on_key_event(
            true,
            KeyState::Released,
            false
        ));
        assert!(!should_commit_switcher_on_key_event(
            true,
            KeyState::Released,
            true
        ));
        assert!(!should_commit_switcher_on_key_event(
            true,
            KeyState::Pressed,
            false
        ));
        assert!(!should_commit_switcher_on_key_event(
            false,
            KeyState::Released,
            false
        ));

        // Navigation, close, cancel, and commit keys while switcher is active.
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_Tab), &[], false),
            Some(SwitcherKeyAction::StepForward)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_Tab), &[], true),
            Some(SwitcherKeyAction::StepBackward)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_ISO_Left_Tab), &[], true),
            Some(SwitcherKeyAction::StepBackward)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_Right), &[], false),
            Some(SwitcherKeyAction::StepForward)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_Down), &[], false),
            Some(SwitcherKeyAction::StepForward)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_Left), &[], false),
            Some(SwitcherKeyAction::StepBackward)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_Up), &[], false),
            Some(SwitcherKeyAction::StepBackward)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_Escape), &[], false),
            Some(SwitcherKeyAction::Cancel)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_q), &[], false),
            Some(SwitcherKeyAction::CloseSelected)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_Q), &[], true),
            Some(SwitcherKeyAction::CloseSelected)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_Delete), &[], false),
            Some(SwitcherKeyAction::CloseSelected)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_Return), &[], false),
            Some(SwitcherKeyAction::Commit)
        );
        assert_eq!(
            switcher_key_action(Keysym::new(keysyms::KEY_KP_Enter), &[], false),
            Some(SwitcherKeyAction::Commit)
        );
        // Modifier keys are identified so they are forwarded instead of swallowed.
        assert!(is_modifier_keysym(Keysym::new(keysyms::KEY_Alt_L)));
        assert!(is_modifier_keysym(Keysym::new(keysyms::KEY_Shift_L)));
        assert!(!is_modifier_keysym(Keysym::new(keysyms::KEY_a)));
    }

    #[test]
    fn absolute_pointer_stays_pixel_locked_across_seam_and_clamps_dead_space() {
        let topology = Topology::nested_dev();
        let start = LogicalPoint::new(1270.0, 100.0);

        // Crossing into HDMI-A-1 inside its vertical band [90, 630) must NOT jump or drift.
        let inside_secondary = LogicalPoint::new(1310.0, 100.0);
        let mapped = map_absolute_pointer(&topology, start, inside_secondary);
        assert_eq!(mapped, inside_secondary);

        // Crossing into dead space above HDMI-A-1 (y = 30 < 90) clamps onto HDMI-A-1 top edge.
        let dead_above = LogicalPoint::new(1350.0, 30.0);
        let clamped_top = map_absolute_pointer(&topology, start, dead_above);
        assert_eq!(clamped_top.x, 1350.0);
        assert_eq!(clamped_top.y, 90.0);
        assert!(topology.output_at(clamped_top).is_some());

        // Returning into HDMI-A-1 immediately locks back 1:1 with zero accumulated offset.
        let back_inside = LogicalPoint::new(1350.0, 150.0);
        let recovered = map_absolute_pointer(&topology, clamped_top, back_inside);
        assert_eq!(recovered, back_inside);

        // Moving back onto DP-1 stays 1:1 with zero residual offset.
        let back_primary = LogicalPoint::new(640.0, 40.0);
        assert_eq!(
            map_absolute_pointer(&topology, recovered, back_primary),
            back_primary
        );

        // Bottom and right edges clamp strictly inside `[min, max - 1]` so cursor rounding
        // never lands at `y == bottom` or `x == right` (off-screen).
        let bottom_dp =
            map_absolute_pointer(&topology, back_primary, LogicalPoint::new(640.0, 720.0));
        assert!(bottom_dp.y <= 719.0);
        let bottom_hdmi =
            map_absolute_pointer(&topology, recovered, LogicalPoint::new(2240.0, 630.0));
        assert!(bottom_hdmi.x <= 2239.0);
        assert!(bottom_hdmi.y <= 629.0);
    }

    #[test]
    fn titlebar_double_click_respects_window_identity_and_threshold() {
        let w1 = WindowId::from_raw(1);
        let w2 = WindowId::from_raw(2);
        assert!(!is_titlebar_double_click(None, w1, 1000));
        assert!(is_titlebar_double_click(Some((w1, 1000)), w1, 1250));
        assert!(is_titlebar_double_click(Some((w1, 1000)), w1, 1350));
        assert!(!is_titlebar_double_click(Some((w1, 1000)), w1, 1351));
        assert!(!is_titlebar_double_click(Some((w1, 1000)), w2, 1100));
    }

    #[test]
    fn popup_click_dismissal_triggers_only_on_outside_press() {
        assert!(should_dismiss_popup_on_click(
            ButtonState::Pressed,
            PopupClickTarget::OutsidePopup
        ));
        assert!(!should_dismiss_popup_on_click(
            ButtonState::Pressed,
            PopupClickTarget::InsidePopup
        ));
        assert!(!should_dismiss_popup_on_click(
            ButtonState::Released,
            PopupClickTarget::OutsidePopup
        ));
        assert!(!should_dismiss_popup_on_click(
            ButtonState::Released,
            PopupClickTarget::InsidePopup
        ));
    }

    #[test]
    fn xwayland_keyboard_grab_bypasses_bindings_except_vt_switch() {
        let vt3 = resolve_vt_switch_keysym(Keysym::new(keysyms::KEY_XF86Switch_VT_3), &[]);
        assert_eq!(vt3, Some(3));
        // VT switch (`Ctrl+Alt+F3`) is NEVER forwarded/bypassed even with an active grab.
        assert!(!should_forward_key_for_xwayland_grab(true, vt3));

        // Raw VT switch keysym fallback also preserves VT switching during active grabs.
        let raw_vt1 = resolve_vt_switch_keysym(
            Keysym::new(keysyms::KEY_F1),
            &[Keysym::new(keysyms::KEY_XF86Switch_VT_1)],
        );
        assert_eq!(raw_vt1, Some(1));
        assert!(!should_forward_key_for_xwayland_grab(true, raw_vt1));

        // Ordinary compositor bindings (e.g. `Super+Return`, `Alt+Tab`) forward directly to X11.
        let non_vt = resolve_vt_switch_keysym(
            Keysym::new(keysyms::KEY_Return),
            &[Keysym::new(keysyms::KEY_Return)],
        );
        assert_eq!(non_vt, None);
        assert!(should_forward_key_for_xwayland_grab(true, non_vt));
        assert!(!should_forward_key_for_xwayland_grab(false, non_vt));
    }

    #[test]
    fn super_l_matches_manual_lock_screen_keybinding() {
        let cfg = GwmConfig::default();
        assert_eq!(
            match_keysym(&cfg, ModifierFlags::SUPER, Keysym::new(keysyms::KEY_l)),
            Some(KeyAction::LockScreen)
        );
    }
}

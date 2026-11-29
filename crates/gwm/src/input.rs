//! Input event processing: config-driven keybindings, layer keyboard/pointer routing,
//! popup grab dismissal, and proportional seam edge-mapping.

use gwm_core::{KeyAction, LogicalPoint, ModifierFlags, OutputId, OutputPresence, Topology};
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
    KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
};
use smithay::desktop::PopupUngrabStrategy;
use smithay::input::keyboard::{FilterResult, Keysym, KeysymHandle, keysyms, xkb};
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent, RelativeMotionEvent};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer};
use tracing::debug;

use crate::protocols::layer_shell;
use crate::protocols::pointer_constraints::{self, ConstrainedMotion};
use crate::state::{
    CompositorState, from_smithay_point, round_to_i32, to_smithay_point, to_smithay_size,
};
use crate::window_ops;

/// Linux input event code for the primary (left) mouse button (`BTN_LEFT`).
const BTN_LEFT: u32 = 0x110;

/// Layer-shell planes rendered above managed windows (checked first for pointer hit-testing).
const FOREGROUND_LAYERS: [Layer; 2] = [Layer::Overlay, Layer::Top];
/// Layer-shell planes rendered behind managed windows (checked last for pointer hit-testing).
const BACKGROUND_LAYERS: [Layer; 2] = [Layer::Bottom, Layer::Background];

/// Intercepted keyboard actions handled directly by the compositor.
enum KeyboardAction {
    /// Highest-priority virtual terminal switch (`Ctrl+Alt+F1..F12` / `XF86Switch_VT_1..12`).
    SwitchVt(i32),
    DismissPopupGrab,
    Compositor(KeyAction),
}

/// Dispatches any Smithay [`InputEvent`] into [`CompositorState`] with an optional
/// physical-to-logical render scale for nested backends (`winit`).
pub(crate) fn process_input_event_with_scale<B: InputBackend>(
    state: &mut CompositorState,
    event: InputEvent<B>,
    physical_to_logical_scale: Option<f64>,
) {
    match event {
        InputEvent::Keyboard { event } => handle_keyboard::<B>(state, &event),
        InputEvent::PointerMotion { event } => handle_pointer_motion::<B>(state, &event),
        InputEvent::PointerMotionAbsolute { event } => {
            handle_pointer_motion_absolute::<B>(state, &event, physical_to_logical_scale);
        }
        InputEvent::PointerButton { event } => handle_pointer_button::<B>(state, &event),
        InputEvent::PointerAxis { event } => handle_pointer_axis::<B>(state, &event),
        _ => {}
    }
}

fn handle_keyboard<B: InputBackend>(state: &mut CompositorState, event: &B::KeyboardKeyEvent) {
    let serial = SERIAL_COUNTER.next_serial();
    let time = Event::time_msec(event);
    let keycode = event.key_code();
    let key_state = event.state();

    if state
        .active_popup_grab
        .as_ref()
        .is_some_and(smithay::desktop::PopupGrab::has_ended)
    {
        state.active_popup_grab = None;
    }

    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };

    let action = keyboard.input::<KeyboardAction, _>(
        state,
        keycode,
        key_state,
        serial,
        time,
        |comp_state, modifiers, handle| {
            comp_state.modifiers = *modifiers;
            if key_state != KeyState::Pressed {
                return FilterResult::Forward;
            }

            let modified = handle.modified_sym();
            // Highest priority: hardcoded VT switching ahead of exclusive layers, popup grabs,
            // and user config bindings so a broken config or grab can never trap the user on TTY3.
            if let Some(vt) = crate::backend::udev::vt_number_for_keysym(modified.raw()) {
                return FilterResult::Intercept(KeyboardAction::SwitchVt(vt));
            }
            for raw_sym in handle.raw_syms() {
                if let Some(vt) = crate::backend::udev::vt_number_for_keysym(raw_sym.raw()) {
                    return FilterResult::Intercept(KeyboardAction::SwitchVt(vt));
                }
            }

            if modified.raw() == keysyms::KEY_Escape
                && comp_state
                    .active_popup_grab
                    .as_ref()
                    .is_some_and(|grab| !grab.has_ended())
            {
                return FilterResult::Intercept(KeyboardAction::DismissPopupGrab);
            }

            let flags = ModifierFlags::NONE
                .with_super(modifiers.logo)
                .with_shift(modifiers.shift)
                .with_alt(modifiers.alt)
                .with_ctrl(modifiers.ctrl);

            if let Some(action) = match_config_keybinding(comp_state, flags, &handle) {
                return FilterResult::Intercept(KeyboardAction::Compositor(action));
            }

            FilterResult::Forward
        },
    );

    if let Some(action) = action {
        match action {
            KeyboardAction::SwitchVt(vt) => {
                pointer_constraints::deactivate_active_constraint(state);
                state.pending_vt_switch = Some(vt);
            }
            KeyboardAction::DismissPopupGrab => {
                pointer_constraints::deactivate_active_constraint(state);
                dismiss_active_popup_grab(state, serial, time);
            }
            KeyboardAction::Compositor(key_action) => state.execute_key_action(&key_action, serial),
        }
    }
}

fn dismiss_active_popup_grab(state: &mut CompositorState, serial: Serial, time: u32) {
    let Some(mut grab) = state.active_popup_grab.take() else {
        return;
    };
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
        keyboard.set_focus(state, root_surface, serial);
    }
    debug!("dismissed active xdg popup grab via Escape");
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

fn handle_pointer_motion<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::PointerMotionEvent,
) {
    let delta = event.delta();
    let relative = RelativeMotionPayload {
        delta,
        delta_unaccel: event.delta_unaccel(),
        utime: Event::time(event),
    };
    let time = Event::time_msec(event);

    match pointer_constraints::evaluate_pointer_motion(state, delta) {
        ConstrainedMotion::Locked => {
            dispatch_locked_relative_motion(state, relative);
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
    let synthetic_delta = state
        .last_raw_pointer
        .map(|prev| Point::<f64, Logical>::new(raw.x - prev.x, raw.y - prev.y));
    state.last_raw_pointer = Some(raw);

    let utime = Event::time(event);
    let time = Event::time_msec(event);
    let relative = synthetic_delta.map(|delta| RelativeMotionPayload {
        delta,
        delta_unaccel: delta,
        utime,
    });

    if let Some(delta) = synthetic_delta {
        match pointer_constraints::evaluate_pointer_motion(state, delta) {
            ConstrainedMotion::Locked => {
                if let Some(payload) = relative {
                    dispatch_locked_relative_motion(state, payload);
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
    if topology.output_at(raw).is_some() {
        return raw;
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
    let max_x = f64::from(bounds.right()).next_down().max(min_x);
    let max_y = f64::from(bounds.bottom()).next_down().max(min_y);
    LogicalPoint::new(point.x.clamp(min_x, max_x), point.y.clamp(min_y, max_y))
}

/// Resolves the topmost Wayland surface under `point` respecting layer-shell Z-order:
/// `Overlay`/`Top` layers -> mapped `xdg_toplevel` windows (+ popups) -> `Bottom`/`Background`.
fn surface_under_pointer_z_order(
    state: &CompositorState,
    point: LogicalPoint,
) -> Option<(WlSurface, Point<f64, Logical>)> {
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

fn dispatch_locked_relative_motion(state: &mut CompositorState, relative: RelativeMotionPayload) {
    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };
    let focus = pointer.current_focus().map(|surface| {
        let origin = pointer_constraints::focused_surface_origin(state, &surface);
        (surface, origin)
    });
    pointer.relative_motion(
        state,
        focus,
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
        debug!(?from_id, ?to_id, pos = ?position, "cursor crossed monitor seam");
    }

    // Active window move grabs suppress surface focus while receiving the already-mapped
    // compositor pointer coordinate so nested absolute motion is never double-mapped.
    let under = if state.grab_owns_cursor_mapping {
        None
    } else {
        surface_under_pointer_z_order(state, position)
    };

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

fn handle_pointer_button<B: InputBackend>(
    state: &mut CompositorState,
    event: &B::PointerButtonEvent,
) {
    let serial = SERIAL_COUNTER.next_serial();
    let button = event.button_code();
    let button_state = event.state();
    let time = Event::time_msec(event);

    let Some(pointer) = state.seat.get_pointer() else {
        return;
    };

    let was_grabbed = pointer.is_grabbed();

    if button_state == ButtonState::Pressed && !was_grabbed {
        let pos = state.pointer_location;

        if let Some((_, _, layer_surface)) =
            layer_shell::surface_under_layers(state, pos, &FOREGROUND_LAYERS)
        {
            apply_layer_click_focus(state, &layer_surface, serial);
        } else if let Some((window_id, _)) = state.window_under(pos) {
            state.raise_and_focus_window(window_id, serial);

            if state.modifiers.logo && button == BTN_LEFT {
                window_ops::begin_compositor_move(state, window_id, button, serial);
                return;
            }
        } else if let Some((_, _, layer_surface)) =
            layer_shell::surface_under_layers(state, pos, &BACKGROUND_LAYERS)
        {
            apply_layer_click_focus(state, &layer_surface, serial);
        }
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

#[cfg(test)]
#[cfg_attr(test, allow(clippy::float_cmp))]
mod tests {
    use gwm_core::{GwmConfig, SnapPreset};

    use super::*;

    #[test]
    fn config_keybinding_matches_default_shortcuts() {
        let cfg = GwmConfig::default();

        assert_eq!(
            match_keysym(&cfg, ModifierFlags::SUPER, Keysym::new(keysyms::KEY_space)),
            Some(KeyAction::SpawnLauncher)
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::SUPER.union(ModifierFlags::SHIFT),
                Keysym::new(keysyms::KEY_space),
            ),
            Some(KeyAction::SpawnPalette)
        );
        assert_eq!(
            match_keysym(
                &cfg,
                ModifierFlags::ALT.union(ModifierFlags::SHIFT),
                Keysym::new(keysyms::KEY_ISO_Left_Tab),
            ),
            Some(KeyAction::FocusPrev)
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
        // Bare Escape is NOT hijacked as Quit so exclusive overlays (Fuzzel) receive it.
        assert_eq!(
            match_keysym(&cfg, ModifierFlags::NONE, Keysym::new(keysyms::KEY_Escape)),
            None
        );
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
    }
}

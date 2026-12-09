//! Out-of-process dialog parenting (`zxdg_exporter_v2` / `zxdg_importer_v2` via Smithay's
//! `xdg_foreign`) and modal dialog hints (`xdg_wm_dialog_v1` / `xdg_dialog_v1` +
//! `XdgShellHandler::parent_changed`).
//!
//! Tracks parent -> child dialog relationships and modal hints so modal dialogs:
//! 1. Track their parent across both in-process `xdg_toplevel::set_parent` and out-of-process
//!    `xdg-foreign-v2` (e.g. KDE / GTK portal `FileChooser` dialogs),
//! 2. Stay stacked strictly above their parent window in `Space`, and
//! 3. Redirect keyboard/pointer focus to the active modal dialog whenever its parent is clicked
//!    or focused.

use std::collections::{HashMap, HashSet, VecDeque};

use gwm_core::WindowId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, SERIAL_COUNTER};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::dialog::XdgDialogHandler;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData};
use smithay::wayland::xdg_foreign::{XdgForeignHandler, XdgForeignState};
use tracing::debug;

use crate::state::CompositorState;

/// Pure parent-child and modal relationship tracker for mapped windows.
#[derive(Debug, Default)]
pub(crate) struct DialogTracker {
    /// Child -> parent mapping (guaranteed acyclic).
    parents: HashMap<WindowId, WindowId>,
    /// Modal windows mapped to a monotonic registration sequence for deterministic stacking.
    modal_order: HashMap<WindowId, u64>,
    next_seq: u64,
}

impl DialogTracker {
    /// Registers initial parent and modal state for a newly mapped window.
    pub(crate) fn register(
        &mut self,
        window_id: WindowId,
        parent: Option<WindowId>,
        is_modal: bool,
    ) {
        self.set_parent(window_id, parent);
        self.set_modal(window_id, is_modal);
    }

    /// Updates `child`'s parent window, rejecting self-parenting and cycles.
    ///
    /// Returns `true` when the recorded parent changed.
    pub(crate) fn set_parent(&mut self, child: WindowId, parent: Option<WindowId>) -> bool {
        match parent {
            Some(parent_id) => {
                if parent_id == child || self.would_create_cycle(child, parent_id) {
                    return false;
                }
                self.parents.insert(child, parent_id) != Some(parent_id)
            }
            None => self.parents.remove(&child).is_some(),
        }
    }

    /// Updates whether `window_id` is currently marked modal via `xdg-dialog-v1`.
    ///
    /// Returns `true` when the modal state changed.
    pub(crate) fn set_modal(&mut self, window_id: WindowId, is_modal: bool) -> bool {
        if is_modal {
            if self.modal_order.contains_key(&window_id) {
                return false;
            }
            let seq = self.next_seq;
            self.next_seq = self.next_seq.saturating_add(1);
            self.modal_order.insert(window_id, seq);
            true
        } else {
            self.modal_order.remove(&window_id).is_some()
        }
    }

    /// Removes all relationships involving `window_id` when the window closes.
    pub(crate) fn remove_window(&mut self, window_id: WindowId) {
        self.parents.remove(&window_id);
        self.modal_order.remove(&window_id);
        self.parents.retain(|_, parent| *parent != window_id);
    }

    /// Returns the direct parent of `child`, if any.
    #[must_use]
    pub(crate) fn parent_of(&self, child: WindowId) -> Option<WindowId> {
        self.parents.get(&child).copied()
    }

    /// Returns `true` when `window_id` is marked modal.
    #[must_use]
    pub(crate) fn is_modal(&self, window_id: WindowId) -> bool {
        self.modal_order.contains_key(&window_id)
    }

    /// Finds the active eligible modal descendant that blocks interaction with `window_id`.
    ///
    /// Deepest nested modal dialog wins; ties at equal depth break by newest registration order.
    #[must_use]
    pub(crate) fn active_modal_for<F>(
        &self,
        window_id: WindowId,
        is_eligible: F,
    ) -> Option<WindowId>
    where
        F: Fn(WindowId) -> bool,
    {
        let mut visited = HashSet::new();
        visited.insert(window_id);
        let mut queue = VecDeque::new();
        queue.push_back((window_id, 0usize));

        let mut best: Option<(usize, u64, WindowId)> = None;
        while let Some((current, depth)) = queue.pop_front() {
            let next_depth = depth.saturating_add(1);
            for (&child, &parent) in &self.parents {
                if parent != current || !visited.insert(child) {
                    continue;
                }
                if is_eligible(child)
                    && let Some(&seq) = self.modal_order.get(&child)
                    && best.is_none_or(|(best_depth, best_seq, _)| {
                        (next_depth, seq) > (best_depth, best_seq)
                    })
                {
                    best = Some((next_depth, seq, child));
                }
                queue.push_back((child, next_depth));
            }
        }

        best.map(|(_, _, modal_id)| modal_id)
    }

    /// Resolves the effective window that should receive focus when `requested` is clicked or
    /// focused, redirecting to its deepest active modal descendant when one exists.
    #[must_use]
    pub(crate) fn resolve_focus_target<F>(&self, requested: WindowId, is_eligible: F) -> WindowId
    where
        F: Fn(WindowId) -> bool,
    {
        self.active_modal_for(requested, is_eligible)
            .unwrap_or(requested)
    }

    /// Returns visible descendants of `base` in bottom-to-top stacking order (parents before
    /// children, non-modal siblings before modal siblings, newest modal dialog topmost).
    #[must_use]
    pub(crate) fn children_stacking_order<F>(&self, base: WindowId, is_visible: F) -> Vec<WindowId>
    where
        F: Fn(WindowId) -> bool,
    {
        let mut visited = HashSet::new();
        visited.insert(base);
        let mut queue = VecDeque::new();
        queue.push_back(base);
        let mut ordered = Vec::new();

        while let Some(current) = queue.pop_front() {
            let mut direct_children: Vec<WindowId> = self
                .parents
                .iter()
                .filter_map(|(&child, &parent)| (parent == current).then_some(child))
                .filter(|&child| visited.insert(child))
                .collect();

            // Deterministic sibling order: non-modal dialogs first, then modal dialogs in
            // registration order so the newest modal dialog sits strictly on top.
            direct_children.sort_by_key(|child| {
                self.modal_order
                    .get(child)
                    .map_or((0u8, 0u64, child.to_raw()), |&seq| {
                        (1u8, seq, child.to_raw())
                    })
            });

            for child in direct_children {
                if is_visible(child) {
                    ordered.push(child);
                }
                queue.push_back(child);
            }
        }

        ordered
    }

    fn would_create_cycle(&self, child: WindowId, proposed_parent: WindowId) -> bool {
        let mut cursor = Some(proposed_parent);
        let mut steps = 0usize;
        while let Some(node) = cursor {
            if node == child {
                return true;
            }
            steps = steps.saturating_add(1);
            if steps > self.parents.len().saturating_add(1) {
                return true;
            }
            cursor = self.parents.get(&node).copied();
        }
        false
    }
}

impl XdgForeignHandler for CompositorState {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.protocols.xdg_foreign
    }
}

impl XdgDialogHandler for CompositorState {
    fn modal_changed(&mut self, toplevel: ToplevelSurface, is_modal: bool) {
        on_modal_changed(self, &toplevel, is_modal);
    }
}

/// Reads the current `xdg_toplevel` parent surface (`set_parent` or `xdg-foreign-v2`
/// `set_parent_of`) from Smithay's `XdgToplevelSurfaceData`.
fn read_toplevel_parent(surface: &WlSurface) -> Option<WlSurface> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|data| data.lock().ok())
            .and_then(|guard| guard.parent.clone())
    })
}

/// Handles `XdgShellHandler::parent_changed` (fired for both same-client `xdg_toplevel::set_parent`
/// and cross-process `zxdg_imported_v2::set_parent_of`).
pub(crate) fn on_parent_changed(state: &mut CompositorState, toplevel: &ToplevelSurface) {
    let Some(child_id) = state.window_id_for_surface(toplevel.wl_surface()) else {
        // Still pending initial commit; `finalize_pending_toplevel` will read `attrs.parent`.
        return;
    };

    let parent_surface = read_toplevel_parent(toplevel.wl_surface());
    let parent_id = parent_surface
        .as_ref()
        .and_then(|surface| state.window_id_for_surface(surface));

    let changed = state.protocols.dialogs.set_parent(child_id, parent_id);
    if !changed {
        return;
    }

    debug!(
        ?child_id,
        ?parent_id,
        is_modal = state.protocols.dialogs.is_modal(child_id),
        "updated toplevel parent relationship"
    );

    if let Some(pid) = parent_id {
        if let Some(record) = state.core.windows.get_mut(child_id) {
            record.is_dialog = true;
        }
        restack_children_above(state, pid);
        if state.protocols.dialogs.is_modal(child_id)
            && state
                .core
                .windows
                .focused()
                .is_some_and(|focused| state.active_modal_for(focused) == Some(child_id))
        {
            let serial = SERIAL_COUNTER.next_serial();
            state.raise_and_focus_window(child_id, serial);
        }
    }
}

/// Handles `XdgDialogHandler::modal_changed` (`xdg_dialog_v1::set_modal` / `unset_modal` / `destroy`).
pub(crate) fn on_modal_changed(
    state: &mut CompositorState,
    toplevel: &ToplevelSurface,
    is_modal: bool,
) {
    let Some(child_id) = state.window_id_for_surface(toplevel.wl_surface()) else {
        // Still pending initial commit; `finalize_pending_toplevel` will read `attrs.modal`.
        return;
    };

    if !state.protocols.dialogs.set_modal(child_id, is_modal) {
        return;
    }

    debug!(
        ?child_id,
        is_modal,
        parent = ?state.protocols.dialogs.parent_of(child_id),
        "updated xdg-dialog-v1 modal hint"
    );

    if is_modal {
        if let Some(record) = state.core.windows.get_mut(child_id) {
            record.is_dialog = true;
        }
        if let Some(pid) = state.protocols.dialogs.parent_of(child_id) {
            restack_children_above(state, pid);
        }
        if state
            .core
            .windows
            .focused()
            .is_some_and(|focused| state.active_modal_for(focused) == Some(child_id))
        {
            let serial = SERIAL_COUNTER.next_serial();
            state.raise_and_focus_window(child_id, serial);
        }
    }
}

/// Raises all visible child/descendant dialogs of `base` strictly above `base` in `Space`
/// (and re-raises X11 override-redirect windows above everything).
pub(crate) fn restack_children_above(state: &mut CompositorState, base: WindowId) {
    let children = state.protocols.dialogs.children_stacking_order(base, |id| {
        state.desktop.windows.contains_key(id) && !state.is_window_minimized(id)
    });
    if children.is_empty() {
        return;
    }

    for child_id in children {
        if let Some(child_window) = state.desktop.windows.get(child_id).cloned() {
            state.desktop.space.raise_element(&child_window, false);
            state.mark_window_outputs_dirty(child_id);
        }
    }

    for or_window in &state.desktop.override_redirect_windows {
        if or_window.alive() {
            state.desktop.space.raise_element(or_window, false);
        }
    }
    crate::protocols::xwayland::sync_stacking_order(state);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modal_dialog_redirects_focus_from_parent_and_nested_modals_pick_deepest() {
        let mut tracker = DialogTracker::default();
        let parent = WindowId::from_raw(1);
        let modal_1 = WindowId::from_raw(2);
        let modal_2 = WindowId::from_raw(3);
        let unrelated = WindowId::from_raw(4);

        tracker.register(modal_1, Some(parent), true);

        // Clicking parent redirects focus to modal_1; unrelated window focuses itself.
        assert_eq!(tracker.resolve_focus_target(parent, |_| true), modal_1);
        assert_eq!(tracker.resolve_focus_target(modal_1, |_| true), modal_1);
        assert_eq!(tracker.resolve_focus_target(unrelated, |_| true), unrelated);

        // Nested modal_2 parented to modal_1 takes priority for both parent and modal_1.
        tracker.register(modal_2, Some(modal_1), true);
        assert_eq!(tracker.resolve_focus_target(parent, |_| true), modal_2);
        assert_eq!(tracker.resolve_focus_target(modal_1, |_| true), modal_2);
        assert_eq!(tracker.resolve_focus_target(modal_2, |_| true), modal_2);

        // Ineligible (e.g. minimized) modal_2 falls back cleanly to modal_1.
        assert_eq!(
            tracker.resolve_focus_target(parent, |id| id != modal_2),
            modal_1
        );

        // Unsetting modal restores direct focus to parent.
        assert!(tracker.set_modal(modal_2, false));
        assert_eq!(tracker.resolve_focus_target(parent, |_| true), modal_1);
        assert!(tracker.set_modal(modal_1, false));
        assert_eq!(tracker.resolve_focus_target(parent, |_| true), parent);
    }

    #[test]
    fn stacking_order_places_children_above_parent_with_newest_modal_topmost() {
        let mut tracker = DialogTracker::default();
        let parent = WindowId::from_raw(10);
        let non_modal = WindowId::from_raw(11);
        let modal_old = WindowId::from_raw(12);
        let modal_new = WindowId::from_raw(13);
        let grandchild = WindowId::from_raw(14);

        tracker.register(modal_old, Some(parent), true);
        tracker.register(non_modal, Some(parent), false);
        tracker.register(modal_new, Some(parent), true);
        tracker.register(grandchild, Some(modal_new), true);

        let order = tracker.children_stacking_order(parent, |_| true);
        assert_eq!(order, vec![non_modal, modal_old, modal_new, grandchild]);

        // Invisible (minimized) child is omitted while preserving topological order of visible ones.
        let filtered = tracker.children_stacking_order(parent, |id| id != modal_old);
        assert_eq!(filtered, vec![non_modal, modal_new, grandchild]);
    }

    #[test]
    fn parent_updates_reject_cycles_and_cleanup_detaches_children() {
        let mut tracker = DialogTracker::default();
        let a = WindowId::from_raw(20);
        let b = WindowId::from_raw(21);
        let c = WindowId::from_raw(22);

        assert!(!tracker.set_parent(a, Some(a)));
        assert!(tracker.set_parent(b, Some(a)));
        assert!(tracker.set_parent(c, Some(b)));

        // Cycle a -> c -> b -> a must be rejected.
        assert!(!tracker.set_parent(a, Some(c)));
        assert_eq!(tracker.parent_of(a), None);

        // Re-parenting c directly to a works cleanly.
        assert!(tracker.set_parent(c, Some(a)));
        assert_eq!(tracker.parent_of(c), Some(a));

        // Removing parent a detaches both b and c.
        tracker.set_modal(b, true);
        tracker.remove_window(a);
        assert_eq!(tracker.parent_of(b), None);
        assert_eq!(tracker.parent_of(c), None);

        // Removing modal b clears its modal flag.
        tracker.remove_window(b);
        assert!(!tracker.is_modal(b));
    }
}

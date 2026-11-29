//! Pure Alt+Tab window switcher state machine (`WindowSwitcherState`).
//!
//! Snapshots the MRU window order when cycling begins so card positions stay frozen
//! while stepping forward/backward, supports closing highlighted windows mid-cycle,
//! and cleanly commits or cancels back to the origin window on release / `Esc`.

use crate::ids::{OutputId, WindowId};

/// Pure state machine driving the compositor's hold-`Alt` window switcher (`Alt+Tab`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WindowSwitcherState {
    active: bool,
    /// Frozen MRU snapshot taken when the switcher opened (`[0]` = most recent).
    entries: Vec<WindowId>,
    /// Index of the currently highlighted entry in [`Self::entries`].
    selected_index: usize,
    /// Window that held focus immediately before the switcher opened (restored on cancel).
    origin_window: Option<WindowId>,
    /// Target output on which the switcher overlay should be displayed.
    target_output: Option<OutputId>,
}

impl WindowSwitcherState {
    /// Creates an inactive [`WindowSwitcherState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` while a window-switcher session is active.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Returns the frozen MRU window entries (`[0]` = most recently focused).
    #[must_use]
    pub fn entries(&self) -> &[WindowId] {
        &self.entries
    }

    /// Returns the number of entries currently held in the switcher.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no entries are held in the switcher.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the currently highlighted index into [`Self::entries`].
    #[must_use]
    pub const fn selected_index(&self) -> usize {
        self.selected_index
    }

    /// Returns the currently highlighted [`WindowId`], or `None` when inactive/empty.
    #[must_use]
    pub fn selected_window(&self) -> Option<WindowId> {
        if !self.active {
            return None;
        }
        self.entries.get(self.selected_index).copied()
    }

    /// Returns the window that was focused before the switcher opened, if any.
    #[must_use]
    pub const fn origin_window(&self) -> Option<WindowId> {
        self.origin_window
    }

    /// Returns the output on which the switcher overlay is targeted, if active.
    #[must_use]
    pub const fn target_output(&self) -> Option<OutputId> {
        self.target_output
    }

    /// Opens the switcher with a frozen MRU window list (`mru_windows` ordered most-recent first).
    ///
    /// - If `mru_windows` is empty, the switcher remains inactive and returns `None`.
    /// - When `origin` is present in `mru_windows`, initial selection steps one position
    ///   forward (`reverse == false`) or backward (`reverse == true`) from `origin` (wrapping).
    /// - When `origin` is `None` or absent from `mru_windows`, initial selection starts at
    ///   index `0` (`reverse == false`) or the last entry (`reverse == true`).
    /// - Duplicate IDs in `mru_windows` are deduplicated preserving first occurrence.
    pub fn open(
        &mut self,
        mru_windows: impl IntoIterator<Item = WindowId>,
        origin: Option<WindowId>,
        target_output: OutputId,
        reverse: bool,
    ) -> Option<WindowId> {
        let mut entries = Vec::new();
        for id in mru_windows {
            if !entries.contains(&id) {
                entries.push(id);
            }
        }

        if entries.is_empty() {
            self.reset();
            return None;
        }

        let len = entries.len();
        let selected_index = match origin.and_then(|orig| entries.iter().position(|&w| w == orig)) {
            Some(origin_idx) => {
                if reverse {
                    if origin_idx == 0 {
                        len.saturating_sub(1)
                    } else {
                        origin_idx - 1
                    }
                } else {
                    (origin_idx + 1) % len
                }
            }
            None => {
                if reverse {
                    len.saturating_sub(1)
                } else {
                    0
                }
            }
        };

        self.active = true;
        self.entries = entries;
        self.selected_index = selected_index;
        self.origin_window = origin;
        self.target_output = Some(target_output);
        self.selected_window()
    }

    /// Convenience helper opening the switcher directly from [`crate::WindowArena::focus_order`]
    /// (which is stored oldest-first, so this reverses it into MRU-first order).
    pub fn open_from_focus_order(
        &mut self,
        focus_order: &[WindowId],
        origin: Option<WindowId>,
        target_output: OutputId,
        reverse: bool,
    ) -> Option<WindowId> {
        self.open(
            focus_order.iter().copied().rev(),
            origin,
            target_output,
            reverse,
        )
    }

    /// Advances selection forward by one entry with wrap-around.
    ///
    /// Returns the newly highlighted [`WindowId`], or `None` if inactive/empty.
    pub fn step_forward(&mut self) -> Option<WindowId> {
        if !self.active || self.entries.is_empty() {
            return None;
        }
        self.selected_index = (self.selected_index + 1) % self.entries.len();
        self.selected_window()
    }

    /// Moves selection backward by one entry with wrap-around.
    ///
    /// Returns the newly highlighted [`WindowId`], or `None` if inactive/empty.
    pub fn step_backward(&mut self) -> Option<WindowId> {
        if !self.active || self.entries.is_empty() {
            return None;
        }
        self.selected_index = if self.selected_index == 0 {
            self.entries.len().saturating_sub(1)
        } else {
            self.selected_index - 1
        };
        self.selected_window()
    }

    /// Highlights a specific window by [`WindowId`] if the switcher is active and contains it.
    ///
    /// Returns `Some(id)` when the selection was updated, or `None` if inactive or not found.
    pub fn select_window(&mut self, id: WindowId) -> Option<WindowId> {
        if !self.active {
            return None;
        }
        let pos = self.entries.iter().position(|&w| w == id)?;
        self.selected_index = pos;
        Some(id)
    }

    /// Removes a window that closed while the switcher is open (e.g. `Q`/`Delete` or client exit).
    ///
    /// - Keeps selection pointing at the same window when an earlier entry is removed.
    /// - Keeps the current index (advancing to the next entry) when the highlighted entry is
    ///   removed, clamping to the new tail if it was the last entry.
    /// - Clears `origin_window` if the origin window itself was closed.
    /// - Automatically closes the switcher if the last remaining entry is removed.
    ///
    /// Returns `true` if the switcher state changed.
    pub fn remove_window(&mut self, id: WindowId) -> bool {
        if !self.active {
            return false;
        }

        let mut changed = false;
        if self.origin_window == Some(id) {
            self.origin_window = None;
            changed = true;
        }

        let Some(pos) = self.entries.iter().position(|&w| w == id) else {
            return changed;
        };

        self.entries.remove(pos);
        if self.entries.is_empty() {
            self.reset();
            return true;
        }

        if pos < self.selected_index {
            self.selected_index = self.selected_index.saturating_sub(1);
        } else if self.selected_index >= self.entries.len() {
            self.selected_index = self.entries.len().saturating_sub(1);
        }

        true
    }

    /// Commits the current selection, resets the switcher to inactive, and returns the chosen
    /// [`WindowId`] (or `None` if the switcher was not active).
    pub fn commit(&mut self) -> Option<WindowId> {
        if !self.active {
            return None;
        }
        let chosen = self.selected_window();
        self.reset();
        chosen
    }

    /// Cancels the switcher, resets it to inactive, and returns the original focused
    /// [`WindowId`] to restore (or `None` if inactive or no origin window remains).
    pub fn cancel(&mut self) -> Option<WindowId> {
        if !self.active {
            return None;
        }
        let origin = self.origin_window;
        self.reset();
        origin
    }

    fn reset(&mut self) {
        self.active = false;
        self.entries.clear();
        self.selected_index = 0;
        self.origin_window = None;
        self.target_output = None;
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
mod tests {
    use slotmap::SlotMap;

    use super::*;

    fn make_ids(count: usize) -> (OutputId, Vec<WindowId>) {
        let mut outputs: SlotMap<OutputId, ()> = SlotMap::with_key();
        let out = outputs.insert(());
        let mut windows: SlotMap<WindowId, ()> = SlotMap::with_key();
        let ids = (0..count).map(|_| windows.insert(())).collect();
        (out, ids)
    }

    #[test]
    fn inactive_switcher_operations_are_safe_noops() {
        let (_out, ids) = make_ids(2);
        let mut switcher = WindowSwitcherState::new();

        assert!(!switcher.is_active());
        assert!(switcher.is_empty());
        assert_eq!(switcher.len(), 0);
        assert_eq!(switcher.entries(), &[]);
        assert_eq!(switcher.selected_index(), 0);
        assert_eq!(switcher.selected_window(), None);
        assert_eq!(switcher.origin_window(), None);
        assert_eq!(switcher.target_output(), None);

        assert_eq!(switcher.step_forward(), None);
        assert_eq!(switcher.step_backward(), None);
        assert_eq!(switcher.select_window(ids[0]), None);
        assert!(!switcher.remove_window(ids[0]));
        assert_eq!(switcher.commit(), None);
        assert_eq!(switcher.cancel(), None);
    }

    #[test]
    fn open_empty_stays_inactive() {
        let (out, _ids) = make_ids(0);
        let mut switcher = WindowSwitcherState::new();

        assert_eq!(switcher.open(Vec::new(), None, out, false), None);
        assert!(!switcher.is_active());
        assert_eq!(switcher.target_output(), None);
    }

    #[test]
    fn open_single_window_selects_index_zero_in_both_directions() {
        let (out, ids) = make_ids(1);
        let w0 = ids[0];
        let mut switcher = WindowSwitcherState::new();

        assert_eq!(switcher.open([w0], Some(w0), out, false), Some(w0));
        assert!(switcher.is_active());
        assert_eq!(switcher.selected_index(), 0);
        assert_eq!(switcher.step_forward(), Some(w0));
        assert_eq!(switcher.step_backward(), Some(w0));
        assert_eq!(switcher.commit(), Some(w0));
        assert!(!switcher.is_active());

        assert_eq!(switcher.open([w0], Some(w0), out, true), Some(w0));
        assert_eq!(switcher.selected_index(), 0);
        assert_eq!(switcher.cancel(), Some(w0));
        assert!(!switcher.is_active());
    }

    #[test]
    fn open_forward_and_reverse_freeze_mru_order_and_wrap() {
        let (out, ids) = make_ids(4);
        let [w0, w1, w2, w3] = [ids[0], ids[1], ids[2], ids[3]];
        let mut switcher = WindowSwitcherState::new();

        // Forward Alt+Tab from w0 highlights w1 (index 1) while freezing [w0, w1, w2, w3].
        assert_eq!(
            switcher.open([w0, w1, w2, w3], Some(w0), out, false),
            Some(w1)
        );
        assert!(switcher.is_active());
        assert_eq!(switcher.entries(), &[w0, w1, w2, w3]);
        assert_eq!(switcher.selected_index(), 1);
        assert_eq!(switcher.origin_window(), Some(w0));
        assert_eq!(switcher.target_output(), Some(out));

        // Step forward through wrap-around.
        assert_eq!(switcher.step_forward(), Some(w2));
        assert_eq!(switcher.selected_index(), 2);
        assert_eq!(switcher.step_forward(), Some(w3));
        assert_eq!(switcher.selected_index(), 3);
        assert_eq!(switcher.step_forward(), Some(w0));
        assert_eq!(switcher.selected_index(), 0);
        assert_eq!(switcher.step_forward(), Some(w1));
        assert_eq!(switcher.selected_index(), 1);

        // Step backward wraps cleanly from 0 -> 3.
        assert_eq!(switcher.step_backward(), Some(w0));
        assert_eq!(switcher.step_backward(), Some(w3));
        assert_eq!(switcher.selected_index(), 3);
        // Frozen MRU order never mutated while stepping.
        assert_eq!(switcher.entries(), &[w0, w1, w2, w3]);

        // Commit returns w3 and resets state.
        assert_eq!(switcher.commit(), Some(w3));
        assert!(!switcher.is_active());
        assert_eq!(switcher.entries(), &[]);
        assert_eq!(switcher.origin_window(), None);
        assert_eq!(switcher.target_output(), None);

        // Reverse Alt+Shift+Tab from w0 wraps immediately to w3 (last entry).
        assert_eq!(
            switcher.open([w0, w1, w2, w3], Some(w0), out, true),
            Some(w3)
        );
        assert_eq!(switcher.selected_index(), 3);
        // Cancel restores origin w0.
        assert_eq!(switcher.cancel(), Some(w0));
        assert!(!switcher.is_active());
    }

    #[test]
    fn open_without_origin_and_from_focus_order_behave_deterministically() {
        let (out, ids) = make_ids(3);
        let [oldest, middle, newest] = [ids[0], ids[1], ids[2]];
        let mut switcher = WindowSwitcherState::new();

        // No origin: forward starts at index 0, reverse starts at last.
        assert_eq!(
            switcher.open([newest, middle, oldest], None, out, false),
            Some(newest)
        );
        assert_eq!(switcher.selected_index(), 0);
        assert_eq!(switcher.cancel(), None);

        assert_eq!(
            switcher.open([newest, middle, oldest], None, out, true),
            Some(oldest)
        );
        assert_eq!(switcher.selected_index(), 2);
        assert_eq!(switcher.commit(), Some(oldest));

        // open_from_focus_order reverses oldest-first focus_order into MRU-first entries.
        let focus_order = [oldest, middle, newest];
        assert_eq!(
            switcher.open_from_focus_order(&focus_order, Some(newest), out, false),
            Some(middle)
        );
        assert_eq!(switcher.entries(), &[newest, middle, oldest]);
        assert_eq!(switcher.selected_index(), 1);
    }

    #[test]
    fn open_deduplicates_window_ids() {
        let (out, ids) = make_ids(3);
        let [w0, w1, w2] = [ids[0], ids[1], ids[2]];
        let mut switcher = WindowSwitcherState::new();

        assert_eq!(
            switcher.open([w0, w1, w0, w2, w1], Some(w0), out, false),
            Some(w1)
        );
        assert_eq!(switcher.entries(), &[w0, w1, w2]);
    }

    #[test]
    fn select_window_updates_index_or_returns_none_when_absent() {
        let (out, ids) = make_ids(4);
        let [w0, w1, w2, absent] = [ids[0], ids[1], ids[2], ids[3]];
        let mut switcher = WindowSwitcherState::new();

        switcher.open([w0, w1, w2], Some(w0), out, false);
        assert_eq!(switcher.select_window(w2), Some(w2));
        assert_eq!(switcher.selected_index(), 2);
        assert_eq!(switcher.selected_window(), Some(w2));

        assert_eq!(switcher.select_window(absent), None);
        assert_eq!(switcher.selected_index(), 2);
        assert_eq!(switcher.commit(), Some(w2));
    }

    #[test]
    fn remove_window_adjusts_selection_origin_and_autoclose() {
        let (out, ids) = make_ids(4);
        let [w0, w1, w2, w3] = [ids[0], ids[1], ids[2], ids[3]];
        let mut switcher = WindowSwitcherState::new();

        switcher.open([w0, w1, w2, w3], Some(w0), out, false);
        // Select w2 (index 2).
        switcher.select_window(w2);
        assert_eq!(switcher.selected_index(), 2);

        // Removing an entry before selected_index (w0, which is also origin) keeps w2 selected
        // and clears origin_window.
        assert!(switcher.remove_window(w0));
        assert_eq!(switcher.entries(), &[w1, w2, w3]);
        assert_eq!(switcher.selected_index(), 1);
        assert_eq!(switcher.selected_window(), Some(w2));
        assert_eq!(switcher.origin_window(), None);

        // Removing the currently selected middle entry (w2) advances selection to w3 at index 1.
        assert!(switcher.remove_window(w2));
        assert_eq!(switcher.entries(), &[w1, w3]);
        assert_eq!(switcher.selected_index(), 1);
        assert_eq!(switcher.selected_window(), Some(w3));

        // Removing the last entry while selected clamps selection to new tail (w1 at index 0).
        assert!(switcher.remove_window(w3));
        assert_eq!(switcher.entries(), &[w1]);
        assert_eq!(switcher.selected_index(), 0);
        assert_eq!(switcher.selected_window(), Some(w1));
        assert!(switcher.is_active());

        // Removing unknown id returns false.
        assert!(!switcher.remove_window(w3));

        // Removing the final entry automatically closes the switcher.
        assert!(switcher.remove_window(w1));
        assert!(!switcher.is_active());
        assert!(switcher.is_empty());
        assert_eq!(switcher.target_output(), None);
        assert_eq!(switcher.commit(), None);
    }

    #[test]
    fn cancel_after_origin_closed_returns_none() {
        let (out, ids) = make_ids(2);
        let [w0, w1] = [ids[0], ids[1]];
        let mut switcher = WindowSwitcherState::new();

        switcher.open([w0, w1], Some(w0), out, false);
        assert!(switcher.remove_window(w0));
        assert!(switcher.is_active());
        assert_eq!(switcher.selected_window(), Some(w1));
        assert_eq!(switcher.cancel(), None);
        assert!(!switcher.is_active());
    }
}

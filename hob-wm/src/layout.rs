//! Pure, Smithay-independent 2-panel tabbed layout engine and render ordering.

use std::collections::HashMap;
use std::hash::Hash;

use crate::config::{PlacementSlot, ZLayer};

/// Logical rectangle in compositor output coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GeomRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl GeomRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Side identifier for the 2-panel layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelSide {
    Left,
    Right,
}

impl PanelSide {
    pub fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// Active window manager layout mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode<W> {
    TwoPanel,
    Fullscreen(W),
}

/// Tabbed container for a single panel side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Panel<W> {
    pub tabs: Vec<W>,
    pub active_tab: usize,
}

impl<W> Default for Panel<W> {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active_tab: 0,
        }
    }
}

impl<W: Copy + Eq> Panel<W> {
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn active(&self) -> Option<W> {
        self.tabs.get(self.active_tab).copied()
    }

    pub fn push_focus(&mut self, win: W) {
        self.tabs.push(win);
        self.active_tab = self.tabs.len() - 1;
    }

    pub fn remove(&mut self, win: W) -> bool {
        let Some(pos) = self.tabs.iter().position(|&w| w == win) else {
            return false;
        };
        self.tabs.remove(pos);
        if self.tabs.is_empty() {
            self.active_tab = 0;
        } else if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        } else if pos < self.active_tab {
            self.active_tab -= 1;
        }
        true
    }

    /// Moves `active_tab` forward by 1, wrapping from the last tab to `0`.
    pub fn focus_next(&mut self) -> Option<W> {
        if self.tabs.is_empty() {
            return None;
        }
        self.active_tab = (self.active_tab + 1) % self.tabs.len();
        self.active()
    }

    /// Moves `active_tab` backward by 1, wrapping from `0` to the last tab.
    pub fn focus_prev(&mut self) -> Option<W> {
        if self.tabs.is_empty() {
            return None;
        }
        self.active_tab = (self.active_tab + self.tabs.len() - 1) % self.tabs.len();
        self.active()
    }

    /// Swaps the active tab with the next tab (wrapping), keeping focus on the same window.
    pub fn swap_next(&mut self) {
        if self.tabs.len() < 2 {
            return;
        }
        let next = (self.active_tab + 1) % self.tabs.len();
        self.tabs.swap(self.active_tab, next);
        self.active_tab = next;
    }

    /// Swaps the active tab with the previous tab (wrapping), keeping focus on the same window.
    pub fn swap_prev(&mut self) {
        if self.tabs.len() < 2 {
            return;
        }
        let prev = (self.active_tab + self.tabs.len() - 1) % self.tabs.len();
        self.tabs.swap(self.active_tab, prev);
        self.active_tab = prev;
    }
}

/// Pure layout state for a single monitor.
#[derive(Debug, Clone)]
pub struct LayoutState<W> {
    pub left: Panel<W>,
    pub right: Panel<W>,
    pub active_panel: PanelSide,
    pub mode: Mode<W>,
    pub split_ratio: f64,
    pub floating: Vec<W>,
    /// Parent -> ordered child windows (back-to-front; last element is on top).
    pub children: HashMap<W, Vec<W>>,
    pub child_parent: HashMap<W, W>,
    pub focused: Option<W>,
    pub new_window_order: Vec<PlacementSlot>,
}

impl<W: Copy + Eq + Hash> LayoutState<W> {
    pub fn new(split_ratio: f64, new_window_order: Vec<PlacementSlot>) -> Self {
        Self {
            left: Panel::default(),
            right: Panel::default(),
            active_panel: PanelSide::Left,
            mode: Mode::TwoPanel,
            split_ratio: split_ratio.clamp(0.1, 0.9),
            floating: Vec::new(),
            children: HashMap::new(),
            child_parent: HashMap::new(),
            focused: None,
            new_window_order,
        }
    }

    pub fn panel(&self, side: PanelSide) -> &Panel<W> {
        match side {
            PanelSide::Left => &self.left,
            PanelSide::Right => &self.right,
        }
    }

    pub fn panel_mut(&mut self, side: PanelSide) -> &mut Panel<W> {
        match side {
            PanelSide::Left => &mut self.left,
            PanelSide::Right => &mut self.right,
        }
    }

    pub fn adjust_split(&mut self, delta: f64) {
        self.split_ratio = (self.split_ratio + delta).clamp(0.1, 0.9);
    }

    /// Inserts a new top-level tiled window following `new_window_order` (`left -> right -> right_tab`).
    pub fn add_window(&mut self, win: W) {
        let mut placed = false;
        for slot in &self.new_window_order {
            match slot {
                PlacementSlot::Left if self.left.is_empty() => {
                    self.left.push_focus(win);
                    self.active_panel = PanelSide::Left;
                    placed = true;
                    break;
                }
                PlacementSlot::Right if self.right.is_empty() => {
                    self.right.push_focus(win);
                    self.active_panel = PanelSide::Right;
                    placed = true;
                    break;
                }
                PlacementSlot::RightTab => {
                    self.right.push_focus(win);
                    self.active_panel = PanelSide::Right;
                    placed = true;
                    break;
                }
                _ => {}
            }
        }
        if !placed {
            self.right.push_focus(win);
            self.active_panel = PanelSide::Right;
        }
        self.focused = Some(win);
    }

    /// Registers a floating window (ordered back-to-front; newly added is on top).
    pub fn add_floating(&mut self, win: W) {
        self.floating.push(win);
        self.focused = Some(win);
    }

    /// Registers a child window attached to `parent`.
    #[allow(dead_code)]
    pub fn add_child(&mut self, parent: W, child: W) {
        self.child_parent.insert(child, parent);
        self.children.entry(parent).or_default().push(child);
        self.focused = Some(child);
    }

    /// Focuses `win`, updating active panel/tab or raising child/floating stack order.
    pub fn focus_window(&mut self, win: W) {
        if let Some(pos) = self.left.tabs.iter().position(|&w| w == win) {
            self.left.active_tab = pos;
            self.active_panel = PanelSide::Left;
            self.focused = Some(win);
            return;
        }
        if let Some(pos) = self.right.tabs.iter().position(|&w| w == win) {
            self.right.active_tab = pos;
            self.active_panel = PanelSide::Right;
            self.focused = Some(win);
            return;
        }
        if let Some(pos) = self.floating.iter().position(|&w| w == win) {
            let w = self.floating.remove(pos);
            self.floating.push(w);
            self.focused = Some(w);
            return;
        }
        if let Some(&parent) = self.child_parent.get(&win)
            && let Some(list) = self.children.get_mut(&parent)
            && let Some(pos) = list.iter().position(|&w| w == win)
        {
            let c = list.remove(pos);
            list.push(c);
            self.focused = Some(c);
        }
    }

    /// Removes `win` and recursively collects/removes all descendant child windows.
    ///
    /// Never migrates windows between panels and never resizes the split ratio when a panel empties.
    pub fn remove_window(&mut self, win: W) -> Vec<W> {
        let mut removed = Vec::new();
        let mut stack = vec![win];
        while let Some(cur) = stack.pop() {
            if let Some(kids) = self.children.remove(&cur) {
                for k in kids {
                    self.child_parent.remove(&k);
                    stack.push(k);
                }
            }
            if let Some(parent) = self.child_parent.remove(&cur)
                && let Some(list) = self.children.get_mut(&parent)
            {
                list.retain(|&w| w != cur);
            }
            let _ = self.left.remove(cur);
            let _ = self.right.remove(cur);
            self.floating.retain(|&w| w != cur);
            if self.mode == Mode::Fullscreen(cur) {
                self.mode = Mode::TwoPanel;
            }
            removed.push(cur);
        }
        if self
            .focused
            .is_some_and(|f| removed.contains(&f))
        {
            self.focused = self
                .panel(self.active_panel)
                .active()
                .or_else(|| self.panel(self.active_panel.other()).active())
                .or_else(|| self.floating.last().copied());
        }
        removed
    }

    /// Toggles between `Mode::TwoPanel` and `Mode::Fullscreen(active_window)`.
    pub fn toggle_fullscreen(&mut self) {
        match self.mode {
            Mode::TwoPanel => {
                if let Some(w) = self
                    .focused
                    .or_else(|| self.panel(self.active_panel).active())
                {
                    self.mode = Mode::Fullscreen(w);
                    self.focused = Some(w);
                }
            }
            Mode::Fullscreen(w) => {
                self.mode = Mode::TwoPanel;
                self.focused = Some(w);
            }
        }
    }

    /// Switches keyboard focus between Left and Right panels.
    pub fn focus_toggle_lr(&mut self) {
        let next_side = self.active_panel.other();
        self.active_panel = next_side;
        if let Some(w) = self.panel(next_side).active() {
            self.focused = Some(w);
        }
    }

    /// Exits fullscreen first if active, then advances the active panel's tab (wrapping).
    pub fn focus_next_tab(&mut self) {
        if matches!(self.mode, Mode::Fullscreen(_)) {
            self.mode = Mode::TwoPanel;
        }
        if let Some(w) = self.panel_mut(self.active_panel).focus_next() {
            self.focused = Some(w);
        }
    }

    /// Exits fullscreen first if active, then moves to the previous tab (wrapping).
    pub fn focus_prev_tab(&mut self) {
        if matches!(self.mode, Mode::Fullscreen(_)) {
            self.mode = Mode::TwoPanel;
        }
        if let Some(w) = self.panel_mut(self.active_panel).focus_prev() {
            self.focused = Some(w);
        }
    }

    pub fn swap_tab_next(&mut self) {
        self.panel_mut(self.active_panel).swap_next();
        self.focused = self.panel(self.active_panel).active();
    }

    pub fn swap_tab_prev(&mut self) {
        self.panel_mut(self.active_panel).swap_prev();
        self.focused = self.panel(self.active_panel).active();
    }

    /// Moves the active window from the active panel to the opposite panel.
    pub fn move_to_other_panel(&mut self) {
        let src = self.active_panel;
        let dst = src.other();
        let Some(win) = self.panel(src).active() else {
            return;
        };
        if self.mode == Mode::Fullscreen(win) {
            self.mode = Mode::TwoPanel;
        }
        self.panel_mut(src).remove(win);
        self.panel_mut(dst).push_focus(win);
        self.active_panel = dst;
        self.focused = Some(win);
    }

    /// Computes `(window, geometry)` pairs for tiled/fullscreen windows inside `workarea`.
    ///
    /// Empty panels preserve the 2-panel split ratio without resizing the occupied panel.
    pub fn compute_geometries(&self, workarea: GeomRect) -> Vec<(W, GeomRect)> {
        match self.mode {
            Mode::Fullscreen(w) => vec![(w, workarea)],
            Mode::TwoPanel => {
                let left_w = ((workarea.width as f64) * self.split_ratio).round() as i32;
                let left_w = left_w.clamp(1.min(workarea.width), workarea.width);
                let right_w = (workarea.width - left_w).max(0);
                let mut out = Vec::with_capacity(2);
                if let Some(lw) = self.left.active() {
                    out.push((lw, GeomRect::new(workarea.x, workarea.y, left_w, workarea.height)));
                }
                if let Some(rw) = self.right.active() {
                    out.push((
                        rw,
                        GeomRect::new(workarea.x + left_w, workarea.y, right_w, workarea.height),
                    ));
                }
                out
            }
        }
    }

    fn collect_descendants(&self, parent: W, out: &mut Vec<W>) {
        if let Some(kids) = self.children.get(&parent) {
            for &k in kids {
                out.push(k);
                self.collect_descendants(k, out);
            }
        }
    }

    /// Computes visible windows in exact **back-to-front** draw order by reversing `z_order`
    /// (which is specified front-to-back in `config.toml`).
    ///
    /// - Child windows of a hidden (inactive) tab are **not** emitted.
    /// - Child windows of an inactive panel **are** emitted.
    pub fn compute_render_order(&self, z_order: &[ZLayer]) -> Vec<W> {
        let mut out = Vec::new();
        let active_win = self.panel(self.active_panel).active();
        let inactive_win = self.panel(self.active_panel.other()).active();

        for layer in z_order.iter().rev() {
            match layer {
                ZLayer::Panels => match self.mode {
                    Mode::Fullscreen(w) => out.push(w),
                    Mode::TwoPanel => {
                        if let Some(w) = inactive_win {
                            out.push(w);
                        }
                        if let Some(w) = active_win {
                            out.push(w);
                        }
                    }
                },
                ZLayer::InactivePanelChildren => {
                    if let Mode::TwoPanel = self.mode
                        && let Some(w) = inactive_win
                    {
                        self.collect_descendants(w, &mut out);
                    }
                }
                ZLayer::ActivePanelChildren => {
                    let target = match self.mode {
                        Mode::Fullscreen(w) => Some(w),
                        Mode::TwoPanel => active_win,
                    };
                    if let Some(w) = target {
                        self.collect_descendants(w, &mut out);
                    }
                }
                ZLayer::Floating => {
                    out.extend(self.floating.iter().copied());
                }
                ZLayer::FloatingChildren => {
                    for &fw in &self.floating {
                        self.collect_descendants(fw, &mut out);
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LayoutConfig;

    fn default_layout() -> LayoutState<u32> {
        let cfg = LayoutConfig::default();
        LayoutState::new(cfg.default_split_ratio, cfg.new_window_order)
    }

    #[test]
    fn placement_follows_left_right_right_tab() {
        let mut st = default_layout();
        st.add_window(1);
        st.add_window(2);
        st.add_window(3);
        assert_eq!(st.left.tabs, vec![1]);
        assert_eq!(st.right.tabs, vec![2, 3]);
        assert_eq!(st.right.active(), Some(3));
        assert_eq!(st.focused, Some(3));
    }

    #[test]
    fn empty_panel_preserves_split_without_migrating_windows() {
        let mut st = default_layout();
        st.add_window(1);
        st.add_window(2);
        st.remove_window(1);
        assert!(st.left.is_empty());
        assert_eq!(st.right.tabs, vec![2]);

        let work = GeomRect::new(0, 32, 1000, 700);
        let geoms = st.compute_geometries(work);
        assert_eq!(geoms, vec![(2, GeomRect::new(500, 32, 500, 700))]);

        // Next spawned window fills the empty left slot.
        st.add_window(3);
        assert_eq!(st.left.tabs, vec![3]);
        assert_eq!(st.right.tabs, vec![2]);
    }

    #[test]
    fn swap_tab_next_preserves_focus_on_same_window() {
        let mut st = default_layout();
        st.add_window(10);
        st.add_window(1);
        st.add_window(2);
        st.add_window(3);
        st.focus_window(2);
        assert_eq!(st.right.tabs, vec![1, 2, 3]);
        assert_eq!(st.focused, Some(2));

        st.swap_tab_next();
        assert_eq!(st.right.tabs, vec![1, 3, 2]);
        assert_eq!(st.right.active(), Some(2));
        assert_eq!(st.focused, Some(2));
    }

    #[test]
    fn toggle_fullscreen_round_trip_and_tab_switch_exits_fullscreen() {
        let mut st = default_layout();
        st.add_window(1);
        st.add_window(2);
        st.add_window(3);
        st.focus_window(2);

        st.toggle_fullscreen();
        assert_eq!(st.mode, Mode::Fullscreen(2));
        let work = GeomRect::new(0, 30, 1280, 690);
        assert_eq!(st.compute_geometries(work), vec![(2, work)]);

        st.toggle_fullscreen();
        assert_eq!(st.mode, Mode::TwoPanel);
        assert_eq!(st.focused, Some(2));
        assert_eq!(st.right.active(), Some(2));

        // Tab switch while fullscreen exits to TwoPanel first, then advances tab.
        st.toggle_fullscreen();
        assert_eq!(st.mode, Mode::Fullscreen(2));
        st.focus_next_tab();
        assert_eq!(st.mode, Mode::TwoPanel);
        assert_eq!(st.right.active(), Some(3));
        assert_eq!(st.focused, Some(3));
    }

    #[test]
    fn z_order_reverses_and_filters_hidden_tab_children_while_closing_cascades() {
        let mut st = default_layout();
        st.add_window(1); // left (inactive after adding right)
        st.add_window(2); // right hidden tab
        st.add_window(3); // right active tab
        st.add_child(1, 11);
        st.add_child(2, 22); // hidden tab child: must NOT be emitted
        st.add_child(3, 33);
        st.add_floating(4);
        st.add_child(4, 44);

        let default_z = LayoutConfig::default().z_order;
        assert_eq!(
            st.compute_render_order(&default_z),
            vec![1, 3, 11, 33, 4, 44]
        );

        let closed = st.remove_window(3);
        assert!(closed.contains(&3) && closed.contains(&33));
        assert_eq!(st.right.active(), Some(2));
        assert_eq!(
            st.compute_render_order(&default_z),
            vec![1, 2, 11, 22, 4, 44]
        );
    }
}

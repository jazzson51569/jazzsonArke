//! Split panes: splitting a tab's panes this way and that, closing one of them, the layout they
//! were split into, and drawing the area under the title row with a divider between each two.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, App, Context, MouseDownEvent, MouseMoveEvent, Pixels, Window, div, prelude::*,
    px, relative,
};
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use super::{DraggedTab, Tab, Workspace};
use crate::explorer::{PaneInfo, SharedPreview};
use crate::settings::SessionTab;
use crate::splitter::{DragEnd, Splitter};
use crate::theme;

/// Most panes one tab holds: the buttons that split a pane further go quiet past this.
pub(crate) const MAX_PANES: usize = 8;

/// Minimum width of each side a divider's drag keeps in a tab of two panes.
fn pane_min() -> Pixels {
    crate::theme::scaled_px(420.)
}

/// Minimum height of each side a divider's drag keeps when panes are stacked.
fn row_min() -> Pixels {
    crate::theme::scaled_px(240.)
}

/// What each side of a split still needs to be worth splitting: enough for the pane bar's
/// buttons and a column or two of the list. It is much less than [`pane_min`], the room a
/// divider's drag keeps: a tab can be split into its 8 panes, each of them small, and only a
/// side that would be a sliver is refused.
fn split_min() -> Pixels {
    crate::theme::scaled_px(130.)
}

/// The same, one above the other.
fn split_min_row() -> Pixels {
    crate::theme::scaled_px(84.)
}

/// Which way a pane is split in two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneDir {
    /// Left and right: the first side takes its share of the width.
    Columns,
    /// One above the other: the first side takes its share of the height.
    Rows,
}

/// How a tab's panes are laid out: the splits made from it, nested as they were made. A leaf
/// names one of the tab's panes ([`Tab`]'s `panes`); a split gives its first side `ratio` of the
/// room. Saved with the session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PaneLayout {
    /// One pane, alone.
    Pane(usize),
    /// Two sides side by side.
    Columns {
        /// Share of the width the first side takes.
        ratio: f32,
        first: Box<Self>,
        second: Box<Self>,
    },
    /// Two sides, one above the other.
    Rows {
        /// Share of the height the upper side takes.
        ratio: f32,
        first: Box<Self>,
        second: Box<Self>,
    },
}

impl PaneLayout {
    /// One pane: a tab that was never split.
    pub(crate) const fn single() -> Self {
        Self::Pane(0)
    }

    /// Panes `0..panes` laid out left to right, `ratio` between the first two: a session saved
    /// before tabs could be split more than once, or a layout this version can't read.
    pub(crate) fn chain(panes: usize, ratio: f32) -> Self {
        let mut layout = Self::Pane(0);
        for ix in 1..panes {
            layout = Self::Columns {
                ratio: if ix == 1 { ratio } else { 0.5 },
                first: Box::new(layout),
                second: Box::new(Self::Pane(ix)),
            };
        }
        layout
    }

    /// How many panes it shows.
    pub(crate) fn leaves(&self) -> usize {
        match self {
            Self::Pane(_) => 1,
            Self::Columns { first, second, .. } | Self::Rows { first, second, .. } => {
                first.leaves() + second.leaves()
            }
        }
    }

    /// The panes it shows, in the order they are drawn: left to right, top to bottom.
    pub(crate) fn order(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.leaves());
        self.walk(&mut order);
        order
    }

    fn walk(&self, order: &mut Vec<usize>) {
        match self {
            Self::Pane(ix) => order.push(*ix),
            Self::Columns { first, second, .. } | Self::Rows { first, second, .. } => {
                first.walk(order);
                second.walk(order);
            }
        }
    }

    /// The share of the width (`PaneDir::Columns`) or of the height (`PaneDir::Rows`) pane `ix`
    /// takes: the ratios of the splits that way above it, multiplied.
    pub(crate) fn share(&self, ix: usize, dir: PaneDir) -> Option<f32> {
        let (a, b, first, second) = match self {
            Self::Pane(pane) => return (*pane == ix).then_some(1.),
            Self::Columns {
                ratio,
                first,
                second,
            }
            | Self::Rows {
                ratio,
                first,
                second,
            } => (*ratio, 1. - ratio, first, second),
        };
        let (a, b) = if dir == self.direction() {
            (a, b)
        } else {
            (1., 1.)
        };
        first
            .share(ix, dir)
            .map(|share| share * a)
            .or_else(|| second.share(ix, dir).map(|share| share * b))
    }

    /// Which way this split divides (`None` for a single pane).
    const fn direction(&self) -> PaneDir {
        match self {
            Self::Pane(_) | Self::Rows { .. } => PaneDir::Rows,
            Self::Columns { .. } => PaneDir::Columns,
        }
    }

    /// Splits pane `ix` in two `dir` ways: it keeps the first side, the new pane `new` takes the
    /// second. False if `ix` isn't in the layout.
    pub(crate) fn split(&mut self, ix: usize, dir: PaneDir, new: usize) -> bool {
        match self {
            Self::Pane(pane) if *pane == ix => {
                let first = Box::new(Self::Pane(*pane));
                let second = Box::new(Self::Pane(new));
                *self = match dir {
                    PaneDir::Columns => Self::Columns {
                        ratio: 0.5,
                        first,
                        second,
                    },
                    PaneDir::Rows => Self::Rows {
                        ratio: 0.5,
                        first,
                        second,
                    },
                };
                true
            }
            Self::Pane(_) => false,
            Self::Columns { first, second, .. } | Self::Rows { first, second, .. } => {
                first.split(ix, dir, new) || second.split(ix, dir, new)
            }
        }
    }

    /// The layout without pane `ix`: its split closes up around the other side, and the panes
    /// after it take one off their number. `None` when `ix` isn't in it, or is its only pane.
    pub(crate) fn without(&self, ix: usize) -> Option<Self> {
        // Every pane after `ix` is renumbered, in both sides of every split above it: renaming
        // only the side the pane was closed in left the other side pointing at panes that were
        // gone (a blank pane, and splitting again then did nothing, #1371).
        self.removed(ix).map(|layout| layout.renumbered(ix))
    }

    /// This layout with pane `ix` taken out and each split it was in closed up around the other
    /// side, the panes keeping their numbers (`without` renumbers them).
    fn removed(&self, ix: usize) -> Option<Self> {
        let (ratio, first, second, dir) = match self {
            Self::Pane(_) => return None,
            Self::Columns {
                ratio,
                first,
                second,
            } => (*ratio, first, second, PaneDir::Columns),
            Self::Rows {
                ratio,
                first,
                second,
            } => (*ratio, first, second, PaneDir::Rows),
        };
        if matches!(**first, Self::Pane(pane) if pane == ix) {
            return Some((**second).clone());
        }
        if matches!(**second, Self::Pane(pane) if pane == ix) {
            return Some((**first).clone());
        }
        let (first, second) = if let Some(first) = first.removed(ix) {
            (Box::new(first), second.clone())
        } else {
            (first.clone(), Box::new(second.removed(ix)?))
        };
        Some(match dir {
            PaneDir::Columns => Self::Columns {
                ratio,
                first,
                second,
            },
            PaneDir::Rows => Self::Rows {
                ratio,
                first,
                second,
            },
        })
    }

    /// This subtree with pane `removed` gone: the panes after it take one off their number.
    fn renumbered(&self, removed: usize) -> Self {
        match self {
            Self::Pane(pane) => Self::Pane(if *pane > removed { *pane - 1 } else { *pane }),
            Self::Columns {
                ratio,
                first,
                second,
            } => Self::Columns {
                ratio: *ratio,
                first: Box::new(first.renumbered(removed)),
                second: Box::new(second.renumbered(removed)),
            },
            Self::Rows {
                ratio,
                first,
                second,
            } => Self::Rows {
                ratio: *ratio,
                first: Box::new(first.renumbered(removed)),
                second: Box::new(second.renumbered(removed)),
            },
        }
    }

    /// Whether the tree shows panes `0..panes`, each once.
    pub(crate) fn valid(&self, panes: usize) -> bool {
        let mut order = self.order();
        order.sort_unstable();
        order == (0..panes).collect::<Vec<_>>()
    }

    /// This tree with every ratio kept between 5% and 95%: a session's file can be edited, and a
    /// side of nothing would be no side at all.
    pub(crate) fn clamped(&self) -> Self {
        match self {
            Self::Pane(ix) => Self::Pane(*ix),
            Self::Columns {
                ratio,
                first,
                second,
            } => Self::Columns {
                ratio: ratio.clamp(0.05, 0.95),
                first: Box::new(first.clamped()),
                second: Box::new(second.clamped()),
            },
            Self::Rows {
                ratio,
                first,
                second,
            } => Self::Rows {
                ratio: ratio.clamp(0.05, 0.95),
                first: Box::new(first.clamped()),
                second: Box::new(second.clamped()),
            },
        }
    }

    /// This layout with the panes `map` leaves out gone (`None`), the others numbered again
    /// from 0 in their order: a tab saved with a pane showing Home has no folder for it, and
    /// that pane isn't in the session.
    pub(crate) fn remapped(&self, map: &[Option<usize>]) -> Option<Self> {
        match self {
            Self::Pane(ix) => Some(Self::Pane((*map.get(*ix)?)?)),
            Self::Columns {
                ratio,
                first,
                second,
            } => Self::joined(PaneDir::Columns, *ratio, first.remapped(map), second.remapped(map)),
            Self::Rows {
                ratio,
                first,
                second,
            } => Self::joined(PaneDir::Rows, *ratio, first.remapped(map), second.remapped(map)),
        }
    }

    /// A split of the two sides left, the split closing up when one of them is gone.
    fn joined(
        dir: PaneDir,
        ratio: f32,
        first: Option<Self>,
        second: Option<Self>,
    ) -> Option<Self> {
        match (first, second) {
            (Some(first), Some(second)) => Some(match dir {
                PaneDir::Columns => Self::Columns {
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                },
                PaneDir::Rows => Self::Rows {
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                },
            }),
            (Some(one), None) | (None, Some(one)) => Some(one),
            (None, None) => None,
        }
    }

    /// The share the first side of the tab's first split takes: what the session saves for
    /// versions that know only two panes.
    pub(crate) fn root_ratio(&self) -> f32 {
        match self {
            Self::Columns { ratio, .. } => *ratio,
            _ => 0.5,
        }
    }

    /// Two panes side by side, the split view as versions before free splitting had it: the one
    /// the tab's shared preview is drawn in.
    pub(crate) fn is_columns_pair(&self) -> bool {
        matches!(self, Self::Columns { first, second, .. }
            if matches!(**first, Self::Pane(0)) && matches!(**second, Self::Pane(1)))
    }

    /// Which way the split `path` (first or second at each level, from the top) divides.
    pub(crate) fn dir_at(&self, path: &[bool]) -> Option<PaneDir> {
        let (dir, first, second) = match self {
            Self::Pane(_) => return None,
            Self::Columns { first, second, .. } => (PaneDir::Columns, first, second),
            Self::Rows { first, second, .. } => (PaneDir::Rows, first, second),
        };
        match path.split_first() {
            None => Some(dir),
            Some((&right, rest)) => {
                if right {
                    second.dir_at(rest)
                } else {
                    first.dir_at(rest)
                }
            }
        }
    }

    /// Makes the split `path` gives its first side `value` of the room.
    pub(crate) fn set_ratio(&mut self, path: &[bool], value: f32) {
        let (ratio, first, second) = match self {
            Self::Pane(_) => return,
            Self::Columns {
                ratio,
                first,
                second,
            }
            | Self::Rows {
                ratio,
                first,
                second,
            } => (ratio, first, second),
        };
        match path.split_first() {
            None => *ratio = value,
            Some((&right, rest)) => {
                if right {
                    second.set_ratio(rest, value);
                } else {
                    first.set_ratio(rest, value);
                }
            }
        }
    }
}

/// A split tab put together by dragging a tab onto another (`merge_tabs`): what the dragged tab
/// had of its own, so closing the split gives both tabs back (#1300).
pub(super) struct Merged {
    /// The dragged tab's id and its side.
    id: u64,
    side: gpui::EntityId,
    pinned: bool,
    name: Option<String>,
    /// The split tab took its pin from the dragged tab.
    carried: bool,
}

impl Merged {
    /// The split tab was pinned or unpinned since: that is the choice for the tab left after
    /// closing the split, and the dragged tab comes back without a pin.
    pub(super) fn repinned(&mut self) {
        self.pinned = false;
        self.name = None;
        self.carried = false;
    }
}

impl Workspace {
    /// Splits a tab into two panes, opening `path` on the right as the active side. In a pinned
    /// tab that side isn't pinned: it opens on the tab's own folder, so kept there it could never
    /// show another one (#1366).
    pub(crate) fn split(
        &mut self,
        tab_ix: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(tab_ix).is_none_or(Tab::is_split) {
            return;
        }
        self.split_pane(tab_ix, 0, PaneDir::Columns, path, window, cx);
    }

    /// Splits pane `pane_ix` of tab `tab_ix` in two `dir` ways, the new pane taking the second
    /// side on `path` and becoming the active one. Splitting a pane of a split tab splits that
    /// pane, so a tab can be split into as many panes as [`MAX_PANES`] allows.
    pub(crate) fn split_pane(
        &mut self,
        tab_ix: usize,
        pane_ix: usize,
        dir: PaneDir,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(tab_ix) else {
            log::debug!("split: no tab {tab_ix}");
            return;
        };
        if tab.panes.len() >= MAX_PANES {
            log::debug!(
                "split: tab {tab_ix} holds {MAX_PANES} panes already, pane {pane_ix} stays whole"
            );
            return;
        }
        if tab.layout.share(pane_ix, dir).is_none() {
            // A layout that lost a pane's number draws a blank pane and offers splits that do
            // nothing (#1371): said here, the next such report names the state.
            log::warn!(
                "split: pane {pane_ix} is not in tab {tab_ix}'s layout ({} panes, order {:?})",
                tab.panes.len(),
                tab.layout.order()
            );
            return;
        }
        let new = tab.panes.len();
        if !self.tabs[tab_ix].layout.split(pane_ix, dir, new) {
            log::warn!("split: pane {pane_ix} isn't in tab {tab_ix}'s layout, nothing to split");
            return;
        }
        // The folder the pane being split shows: the new one opens it too, so it may end up
        // beside a pane showing the same.
        let folder = path.clone();
        let mut pane = self.make_pane(path, None, Instant::now(), window, cx);
        self.split_cue.0 = Some(pane.view.entity_id());
        self.split_cue.1.fire();
        let tab = &mut self.tabs[tab_ix];
        tab.hold_all();
        pane.free = tab.pinned;
        tab.panes.push(pane);
        tab.active_pane = new;
        if tab.panes.len() > 2 {
            // Synchronized browsing, folder comparison and the two tabs a split was put together
            // from are for a tab of two panes.
            tab.synced = false;
            tab.merged = None;
            if tab.compare.take().is_some() {
                for pane in &tab.panes {
                    pane.view.update(cx, |e, cx| e.set_compare(None, cx));
                }
            }
        }
        self.active = tab_ix;
        self.focus_active(window, cx);
        // Two panes on one folder look alike, and their bars differ with the selection: said once,
        // in the new pane, it saves the user wondering why one has New folder and one doesn't.
        let same = self.tabs[tab_ix].panes.iter().enumerate().any(|(i, other)| {
            i != new && other.view.read(cx).current_path() == Some(folder.as_path())
        });
        if same {
            let text = t!("ops.same_folder_hint").into_owned();
            self.tabs[tab_ix].panes[new].view.update(cx, |pane, cx| {
                pane.notice.text = Some(text);
                cx.notify();
            });
        }
        cx.notify();
    }

    /// Splits the active pane of the active tab in two `dir` ways, the new pane opening the
    /// folder that pane shows (Home when it shows Home). Nothing when the tab has all the panes
    /// it may hold or the pane has no room for two.
    pub(super) fn split_active(
        &mut self,
        dir: PaneDir,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_ix = self.active;
        let Some(tab) = self.tabs.get(tab_ix) else {
            return;
        };
        let pane_ix = tab.active_pane;
        if !self.can_split(tab_ix, pane_ix, dir, window, cx) {
            return;
        }
        let path = tab.panes[pane_ix]
            .view
            .read(cx)
            .display_path()
            .map_or_else(super::home, Path::to_path_buf);
        self.split_pane(tab_ix, pane_ix, dir, path, window, cx);
    }

    /// Whether pane `pane_ix` of tab `tab_ix` may be split `dir` ways: the tab has room for
    /// another pane, and this one is wide (or tall) enough for two.
    pub(crate) fn can_split(
        &self,
        tab_ix: usize,
        pane_ix: usize,
        dir: PaneDir,
        window: &Window,
        cx: &App,
    ) -> bool {
        let Some(tab) = self.tabs.get(tab_ix) else {
            return false;
        };
        let area = self.pane_area(window.viewport_size(), cx);
        tab.panes.len() < MAX_PANES
            && tab
                .layout
                .share(pane_ix, dir)
                .is_some_and(|share| Self::room_in(area, share, dir))
    }

    /// Adds a pane on `path` at the right end of tab `tab_ix`'s layout, so a tab's panes keep the
    /// order they were opened in (a session's, or a tab's moved here from another window).
    pub(super) fn append_pane(
        &mut self,
        tab_ix: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self
            .tabs
            .get(tab_ix)
            .and_then(|tab| tab.layout.order().last().copied())
        else {
            return;
        };
        self.split_pane(tab_ix, at, PaneDir::Columns, path, window, cx);
    }

    /// Opens the rest of a saved tab's panes on `tab_ix` (already on the first folder), then
    /// gives it the saved layout, active side and synchronized browsing.
    pub(super) fn restore_saved_panes(
        &mut self,
        tab_ix: usize,
        saved: &SessionTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for path in saved.panes.iter().skip(1) {
            self.append_pane(tab_ix, path.clone(), window, cx);
        }
        let Some(tab) = self.tabs.get_mut(tab_ix) else {
            return;
        };
        let panes = tab.panes.len();
        if panes < 2 {
            return;
        }
        tab.layout = saved
            .layout
            .clone()
            .filter(|layout| layout.valid(panes))
            .map_or_else(
                || PaneLayout::chain(panes, saved.ratio.clamp(0.2, 0.8)),
                |layout| layout.clamped(),
            );
        tab.active_pane = saved.active_pane.min(panes - 1);
        // Synchronized browsing is for the two panes of a pair.
        tab.synced = saved.synced && panes == 2;
    }

    /// Unsplits: closes the pane that asked, the others staying. Ctrl+Shift+T brings the folder
    /// it showed back as a tab of its own. Splitting and unsplitting over and over doesn't pile
    /// up tabs (#796). A split put together from two tabs comes apart into them instead (#1300).
    pub(super) fn unsplit(
        &mut self,
        tab_ix: usize,
        pane_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(tab_ix).filter(|t| t.is_split()) else {
            return;
        };
        if tab.merged.is_some() && tab.is_pair() {
            self.take_apart(tab_ix, pane_ix, window, cx);
            return;
        }
        self.close_pane(tab_ix, pane_ix, window, cx);
    }

    /// Splits tab `tab_ix`, put together from two tabs (`merge_tabs`), into them again: the side
    /// that came from the dragged tab is that tab once more, right after this one, with its id,
    /// pin and name. Side `keep` is the one shown after.
    fn take_apart(
        &mut self,
        tab_ix: usize,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = &mut self.tabs[tab_ix];
        let Some(merged) = tab.merged.take() else {
            return;
        };
        let Some(side) = tab
            .panes
            .iter()
            .position(|p| p.view.entity_id() == merged.side)
        else {
            return;
        };
        let shown = tab.panes[keep.min(1)].view.entity_id();
        let mut pane = tab.panes.remove(side);
        pane.free = false;
        // The layout it had of two panes has one left.
        tab.layout = PaneLayout::single();
        tab.active_pane = 0;
        tab.synced = false;
        if tab.compare.take().is_some() {
            for half in [&tab.panes[0], &pane] {
                half.view.update(cx, |e, cx| e.set_compare(None, cx));
            }
        }
        if merged.carried {
            tab.pinned = false;
            tab.name = None;
        }
        let mut back = Tab::new(pane);
        back.id = merged.id;
        back.pinned = merged.pinned;
        back.name = merged.name;
        // A new tab takes its share again.
        self.release_tab_widths();
        self.tabs.insert(tab_ix + 1, back);
        self.keep_pins_first();
        self.active = self
            .tabs
            .iter()
            .position(|t| t.panes.iter().any(|p| p.view.entity_id() == shown))
            .unwrap_or(0);
        self.sync_locks(cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Drops tab `from` on the right half of the content area: merges it with tab `into` as a split, `from` on the right.
    /// A pinned `from` keeps its pin: the merged tab is pinned too, in the place `from` had, so
    /// closing a side later doesn't leave the pinned folder behind as an ordinary tab (#1300).
    pub(crate) fn merge_tabs(
        &mut self,
        from: usize,
        into: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if from == into
            || from >= self.tabs.len()
            || into >= self.tabs.len()
            || self.tabs[from].is_split()
            || self.tabs[into].is_split()
        {
            return;
        }
        let moved = self.tabs.remove(from);
        let mut into = if from < into { into - 1 } else { into };
        self.tabs[into].synced = false;
        let carries_pin = moved.pinned && !self.tabs[into].pinned;
        // Closing the split gives both tabs back (#1300).
        let merged = moved.panes.first().map(|pane| Merged {
            id: moved.id,
            side: pane.view.entity_id(),
            pinned: moved.pinned,
            name: moved.name.clone(),
            carried: carries_pin,
        });
        let tab = &mut self.tabs[into];
        tab.merged = merged;
        if carries_pin {
            tab.pinned = true;
            tab.name = moved.name;
        }
        tab.panes.extend(moved.panes);
        tab.layout = PaneLayout::Columns {
            ratio: 0.5,
            first: Box::new(PaneLayout::Pane(0)),
            second: Box::new(PaneLayout::Pane(1)),
        };
        tab.hold_all();
        tab.active_pane = 1;
        if carries_pin {
            // Back among the pinned tabs, where `from` was (they are always a prefix).
            let pinned = self.tabs.iter().filter(|t| t.pinned).count();
            let to = from.min(pinned - 1);
            let merged = self.tabs.remove(into);
            self.tabs.insert(to, merged);
            into = to;
            self.sync_locks(cx);
        }
        self.active = into;
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The layout of tab `tab_ix` as a session saves it: the panes that show a folder, numbered
    /// from 0 in their order. `None` for a tab of one pane, and for the plain two panes side by
    /// side: those are saved as `panes` and `ratio`, which older versions read too.
    pub(super) fn saved_layout(&self, tab_ix: usize, cx: &App) -> Option<PaneLayout> {
        self.kept_layout(tab_ix, cx)
            .filter(|layout| !layout.is_columns_pair())
    }

    /// The layout of tab `tab_ix` over the panes that show a folder, numbered from 0 in their
    /// order: a pane showing Home has no folder to come back to. `None` for one pane.
    pub(super) fn kept_layout(&self, tab_ix: usize, cx: &App) -> Option<PaneLayout> {
        let tab = self.tabs.get(tab_ix)?;
        let mut kept = 0;
        let map: Vec<Option<usize>> = tab
            .panes
            .iter()
            .map(|pane| {
                pane.view.read(cx).display_path()?;
                kept += 1;
                Some(kept - 1)
            })
            .collect();
        if kept < 2 {
            return None;
        }
        tab.layout.remapped(&map).filter(|layout| layout.valid(kept))
    }

    /// Before paint, gives each pane its layout info (split, active, the other side's folder).
    pub(super) fn sync_panes(&mut self, cx: &mut Context<Self>) {
        let tab = &self.tabs[self.active];
        let split = tab.is_split();
        // The pair's own tools are for two panes; a third one takes them away.
        let pair = tab.is_pair();
        // A side showing Home (#1031) has no folder in sight to preview or to send items to.
        let home = |i: usize| {
            tab.panes
                .get(i)
                .is_some_and(|p| self.home_of(p.view.entity_id()).is_some())
        };
        // Split view shows one preview for the tab, at its right end, following the active side.
        // A side in the column view previews in its own last column instead, so none is drawn
        // then: it would only say so, in a panel taking room from the columns (#806).
        let active = tab.view().read(cx);
        let shared = if pair
            && tab.layout.is_columns_pair()
            && !home(tab.active_pane)
            && active.display.preview_pane
            && !active.columns_active()
        {
            let mins = [0, 1].map(|i| tab.panes[i].view.read(cx).bare_list_width());
            let wants = [0, 1].map(|i| tab.panes[i].view.read(cx).comfy_list_width());
            crate::explorer::shared_preview(
                self.last_viewport_width,
                self.panes_width_hint(),
                tab.layout.root_ratio(),
                mins,
                wants,
                crate::prefs::preview_width(),
            )
        } else {
            None
        };
        let reserve = shared.map_or(px(0.), SharedPreview::reserve);
        let area = self.pane_area(
            gpui::size(self.last_viewport_width, self.last_viewport_height),
            cx,
        );
        let paths: Vec<Option<PathBuf>> = tab
            .panes
            .iter()
            .map(|p| p.view.read(cx).current_path().map(Path::to_path_buf))
            .collect();
        for (i, pane) in tab.panes.iter().enumerate() {
            let share = tab.layout.share(i, PaneDir::Columns).unwrap_or(1.);
            // A pane stacked in a split takes part of the height, not all of it: the top/bottom
            // split beside it is judged on that share, or its button offers a split that
            // `can_split` then refuses, silently doing nothing.
            let share_rows = tab.layout.share(i, PaneDir::Rows).unwrap_or(1.);
            let info = PaneInfo {
                split,
                active: i == tab.active_pane,
                peer: if pair && !home(1 - i) {
                    paths[1 - i].clone()
                } else {
                    None
                },
                synced: pair && tab.synced && !tab.pinned,
                syncable: pair && !tab.pinned,
                comparing: pair && tab.compare.is_some(),
                pair_toggles: pair && i == 1,
                share,
                reserve,
                trailing: shared.is_some() && i == 1,
                preview_host: shared.filter(|_| i == tab.active_pane),
                can_split: [
                    tab.panes.len() < MAX_PANES
                        && Self::room_in(area, share, PaneDir::Columns),
                    tab.panes.len() < MAX_PANES
                        && Self::room_in(area, share_rows, PaneDir::Rows),
                ],
                full: tab.panes.len() >= MAX_PANES,
            };
            pane.view.update(cx, |e, cx| e.set_pane_info(info, cx));
        }
        self.shared_preview = shared;
    }

    /// The room the panes share: the window less the sidebar, less the title rows above them and
    /// what the shared preview takes.
    fn pane_area(&self, viewport: gpui::Size<Pixels>, cx: &App) -> gpui::Size<Pixels> {
        let reserve = self.shared_preview.map_or(px(0.), SharedPreview::reserve);
        gpui::size(
            viewport.width - theme::sidebar_width() - reserve,
            viewport.height - Self::top_rows_height(cx),
        )
    }

    /// Whether a pane taking `share` of the panes' room, split `dir` ways, leaves each half what
    /// a side needs to be worth it (a sliver isn't).
    fn room_in(area: gpui::Size<Pixels>, share: f32, dir: PaneDir) -> bool {
        match dir {
            PaneDir::Columns => area.width * share >= 2. * split_min(),
            PaneDir::Rows => area.height * share >= 2. * split_min_row(),
        }
    }

    /// Which way the divider being dragged divides, if one is.
    pub(super) fn drag_dir(&self) -> Option<PaneDir> {
        let path = self.dividers.pane_gutter.as_deref()?;
        self.tabs.get(self.active)?.layout.dir_at(path)
    }

    /// Where the divider at `path` was painted last frame (`None` before the first frame).
    fn pane_box(&self, path: &[bool]) -> Option<gpui::Bounds<Pixels>> {
        self.pane_boxes
            .borrow()
            .iter()
            .find(|(key, _)| key == path)
            .map(|(_, bounds)| *bounds)
    }

    /// The divider at `path` moved: its sides share the room it was drawn in at that ratio, each
    /// keeping a side's minimum.
    fn drag_pane_gutter(&mut self, path: &[bool], at: gpui::Point<Pixels>) {
        let Some(bounds) = self.pane_box(path) else {
            return;
        };
        let dir = self.tabs[self.active]
            .layout
            .dir_at(path)
            .unwrap_or(PaneDir::Columns);
        let (moved, size, min) = match dir {
            PaneDir::Columns => (at.x - bounds.origin.x, bounds.size.width, pane_min()),
            PaneDir::Rows => (at.y - bounds.origin.y, bounds.size.height, row_min()),
        };
        if size <= px(0.) {
            return;
        }
        let min = (min / size).min(0.45);
        let ratio = (moved / size).clamp(min, 1. - min);
        self.tabs[self.active].layout.set_ratio(path, ratio);
    }

    /// The title row (search box, window buttons) over the tab's panes. The active pane draws it,
    /// with its own search box; it spans all the panes of a split, so splitting doesn't move it.
    /// With the tabs in the title bar the window draws the title row (`title_bar.rs`), and the
    /// search is in each pane's path box.
    /// A side showing Home has Home's title row while it is the active one (#1031).
    pub(super) fn render_panes(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let home_row = self.home_title_row(window, cx);
        let title_row = home_row.or_else(|| {
            if Self::tabs_in_title(cx) {
                return None;
            }
            let view = self.active_view().clone();
            let title = self.title_layout.clone();
            let row = view.update(cx, |e, cx| e.render_title_row(&title, window, cx));
            // Without the sidebar's column (`theme::sidebar_gone`), the row starts with what its
            // top row had: the mark and Settings.
            if !theme::sidebar_gone() {
                return Some(row);
            }
            Some(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .child(Self::window_lead(cx))
                    .child(div().flex_1().min_w_0().child(row))
                    .into_any_element(),
            )
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(title_row)
            .children(self.tab_strip_under_bar(window, cx))
            .child(self.render_pane_area(window, cx))
            .into_any_element()
    }

    fn render_pane_area(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tab = &self.tabs[self.active];
        // While the layout editor is open a split tab shows all its panes, the others faded
        // (`edit_layout.rs`): one pane bar is arranged for them, and they all draw it.
        if !tab.is_split() {
            return div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(tab.view().clone())
                .into_any_element();
        }
        // Each divider records where it was drawn as it is painted, for its drag.
        self.pane_boxes.borrow_mut().clear();
        let gap = theme::paper_gap();
        let reserve = self.shared_preview.map_or(px(0.), SharedPreview::reserve);
        let body = self.render_layout(
            &tab.layout,
            self.panes_width_hint() - reserve,
            &[],
            window,
            cx,
        );
        // The shared preview sits at the tab's right end, over what the panes leave it.
        let shared = self.shared_preview.and_then(|shared| {
            let host = tab.view().clone();
            let preview = host.update(cx, |e, cx| e.render_shared_preview(window, cx))?;
            Some(
                div()
                    .absolute()
                    .top_0()
                    .bottom(gap)
                    .right(gap)
                    .w(shared.width)
                    .child(preview),
            )
        });
        div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(body)
            .children(shared)
            .into_any_element()
    }

    /// `node` drawn in `width` (the room of the split above it), with the divider that sizes its
    /// two sides. `path` says which side of each split above this one it is, so its divider knows
    /// the split it moves.
    #[expect(
        clippy::too_many_lines,
        reason = "one node: its two sides, the divider between them and the box it was drawn in"
    )]
    fn render_layout(
        &self,
        node: &PaneLayout,
        width: Pixels,
        path: &[bool],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (dir, ratio, first, second) = match node {
            PaneLayout::Pane(ix) => return self.render_pane(*ix, window, cx),
            PaneLayout::Columns {
                ratio,
                first,
                second,
            } => (PaneDir::Columns, *ratio, first, second),
            PaneLayout::Rows {
                ratio,
                first,
                second,
            } => (PaneDir::Rows, *ratio, first, second),
        };
        let columns = dir == PaneDir::Columns;
        let gap = theme::paper_gap();
        // Zero-width (or height) divider; the hit area reaches into the gap between the two
        // papers, centered on it.
        let hit = if columns {
            div()
                .absolute()
                .top_0()
                .bottom(gap)
                .left(-gap / 2. - theme::s_6())
                .w(theme::s_12())
                .flex()
                .items_center()
                .justify_center()
        } else {
            div()
                .absolute()
                .left_0()
                .right(gap)
                .top(-gap / 2. - theme::s_6())
                .h(theme::s_12())
                .flex()
                .items_center()
                .justify_center()
        };
        let pill = if columns {
            div()
                .w(crate::theme::scaled_px(3.))
                .h(theme::s_32() + theme::s_8())
        } else {
            div()
                .h(crate::theme::scaled_px(3.))
                .w(theme::s_32() + theme::s_8())
        }
        .rounded(theme::R_FULL)
        .bg(theme::line_strong());
        let grabbing = path.to_vec();
        let doubling = grabbing.clone();
        let moving = grabbing.clone();
        let cursor = if columns {
            gpui::CursorStyle::ResizeColumn
        } else {
            gpui::CursorStyle::ResizeRow
        };
        // The tab's first split keeps the name it had before tabs could be split again.
        let key = key_of(path);
        let id = if key.is_empty() {
            "pane-gutter".to_owned()
        } else {
            format!("pane-gutter-{key}")
        };
        let handle = Splitter::new(gpui::ElementId::Name(id.into()), cursor)
            .round(true)
            .dragging(self.dividers.pane_gutter.as_deref() == Some(path))
            .on_start(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                this.dividers.pane_gutter = Some(grabbing.clone());
                cx.notify();
            }))
            // Double click resets the split to 50/50.
            .on_double_click(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                this.tabs[this.active].layout.set_ratio(&doubling, 0.5);
                cx.notify();
            }))
            .on_drag(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                this.drag_pane_gutter(&moving, e.position);
                cx.notify();
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                if this.dividers.pane_gutter.take().is_some() {
                    cx.notify();
                }
            }))
            .render(hit, pill);
        let gutter = if columns {
            div().relative().w(px(0.)).h_full().child(handle)
        } else {
            div().relative().h(px(0.)).w_full().child(handle)
        };
        let mut first_path = path.to_vec();
        first_path.push(false);
        let mut second_path = path.to_vec();
        second_path.push(true);
        let first_width = if columns {
            width * ratio
        } else {
            width
        };
        let second_width = if columns {
            width * (1. - ratio)
        } else {
            width
        };
        let (first_box, second_box) = if columns {
            (
                div().h_full().w(first_width).flex_none(),
                div().h_full().flex_1().min_w_0(),
            )
        } else {
            (
                div().w_full().h(relative(ratio)).flex_none().min_h_0(),
                div().w_full().flex_1().min_h_0(),
            )
        };
        // The box the divider was drawn in, kept for its drag: recomputed as it is painted.
        let boxes = Rc::clone(&self.pane_boxes);
        let key = path.to_vec();
        let probe = gpui::canvas(
            move |bounds, _, _| boxes.borrow_mut().push((key.clone(), bounds)),
            |_, (), _, _| (),
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        div()
            .relative()
            .flex()
            .when(!columns, gpui::Styled::flex_col)
            .h_full()
            .w_full()
            .min_w_0()
            .min_h_0()
            .child(
                first_box.child(self.render_layout(first, first_width, &first_path, window, cx)),
            )
            .child(gutter)
            .child(
                second_box.child(self.render_layout(second, second_width, &second_path, window, cx)),
            )
            .child(probe)
            .into_any_element()
    }

    /// One pane of the active tab: Home when it shows it, otherwise its list. Just split, it
    /// slides in from the right as it fades in, already laid out (the others have their new
    /// size at once) and taking clicks.
    fn render_pane(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(pane) = self.tabs[self.active].panes.get(ix) else {
            return div().into_any_element();
        };
        let content = self
            .render_home_side(ix, window, cx)
            .unwrap_or_else(|| pane.view.clone().into_any_element());
        let element = div().h_full().w_full().min_w_0().child(content);
        if self.split_cue.0 == Some(pane.view.entity_id()) {
            let ease = crate::motion::ease_out;
            self.split_cue
                .1
                .slide(element, window, ease, crate::motion::SLIDE_LG, 0.)
                .into_any_element()
        } else {
            element.into_any_element()
        }
    }

    /// While dragging a tab over the content area, the right half is a drop zone for split view (Arc's split gesture).
    pub(super) fn render_split_drop_zone(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let from = self.tab_drag.tab?;
        let into = self.active;
        if from == into
            || self.tabs.get(from).is_none_or(Tab::is_split)
            || self.tabs[into].is_split()
        {
            return None;
        }
        let title = self.tabs[from].view().read(cx).tab_title();
        Some(
            div()
                .id("split-drop-zone")
                .absolute()
                .top(Self::top_rows_height(cx))
                .bottom(theme::paper_gap())
                .right(theme::paper_gap())
                .w((self.panes_width_hint() - theme::paper_gap()) / 2.)
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::r_paper())
                .border_2()
                .border_color(theme::signal_line())
                .bg(theme::signal_wash())
                .text_color(theme::text())
                .font_weight(theme::FW_STRONG)
                .child(t!("split.drop_here", name = title).to_string())
                .drag_over::<DraggedTab>(|s, _, _, _| s.border_color(theme::signal()))
                .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                    // The tab may already have moved during the drag; use its current index.
                    let from = this.tab_drag.tab.take().unwrap_or(dragged.ix);
                    this.merge_tabs(from, into, window, cx);
                }))
                .into_any_element(),
        )
    }

    /// Content area width (right of the sidebar), from the last painted viewport width.
    fn panes_width_hint(&self) -> Pixels {
        self.last_viewport_width - theme::sidebar_width()
    }
}

/// The divider at `path` as an element id, one letter per level.
fn key_of(path: &[bool]) -> String {
    path.iter()
        .map(|&right| if right { 'r' } else { 'l' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{PaneDir, PaneLayout};

    /// Each side's share, near enough for the ratios' own rounding.
    fn share(layout: &PaneLayout, pane: usize, dir: PaneDir) -> f32 {
        let share = layout.share(pane, dir).expect("the pane is in the layout");
        (share * 1000.).round() / 1000.
    }

    /// Splitting a pane puts the new one beside it; closing one closes its split up around the
    /// other, and the panes after it take one off their number.
    #[test]
    fn panes_are_numbered_as_they_are_opened_and_closed() {
        let mut layout = PaneLayout::single();
        assert!(layout.split(0, PaneDir::Columns, 1));
        assert!(layout.split(1, PaneDir::Rows, 2));
        assert_eq!(layout.order(), [0, 1, 2]);
        assert_eq!(layout.leaves(), 3);
        assert!(layout.valid(3));
        // Closing pane 1 leaves 0 and 2 numbered 0 and 1, each taking the whole room.
        let left = layout.without(1).expect("two panes left");
        assert_eq!(left.order(), [0, 1]);
        assert!(left.valid(2));
        assert_eq!(share(&left, 0, PaneDir::Columns), 1.);
        assert_eq!(share(&left, 1, PaneDir::Columns), 1.);
        // Its split closed up: the first one is all there is, left and right.
        assert!(matches!(left, PaneLayout::Columns { .. }));
    }

    /// Closing a pane of a nested split renumbers the panes after it on the *other* side too:
    /// renaming only the side it was closed in left a pane number no pane had, drawn as a blank
    /// pane, and the tab could no longer be split (#1371).
    #[test]
    fn closing_a_pane_renumbers_the_other_side_of_the_split() {
        // Left to right: 0 and 1 share the left half, 2 takes the right.
        let layout = PaneLayout::Columns {
            ratio: 0.5,
            first: Box::new(PaneLayout::Columns {
                ratio: 0.3,
                first: Box::new(PaneLayout::Pane(0)),
                second: Box::new(PaneLayout::Pane(1)),
            }),
            second: Box::new(PaneLayout::Pane(2)),
        };
        let left = layout.without(0).expect("two panes left");
        assert_eq!(left.order(), [0, 1]);
        assert!(left.valid(2));
        // The split the closed pane was in closes up: the pane beside it takes that whole half
        // (here the left one), and the old 2 is numbered 1 and keeps the right half.
        assert_eq!(share(&left, 0, PaneDir::Columns), 0.5);
        assert_eq!(share(&left, 1, PaneDir::Columns), 0.5);

        // The same on a grid: closing the top left leaves the three others numbered 0..3.
        let grid = PaneLayout::Columns {
            ratio: 0.5,
            first: Box::new(PaneLayout::Rows {
                ratio: 0.5,
                first: Box::new(PaneLayout::Pane(0)),
                second: Box::new(PaneLayout::Pane(1)),
            }),
            second: Box::new(PaneLayout::Rows {
                ratio: 0.5,
                first: Box::new(PaneLayout::Pane(2)),
                second: Box::new(PaneLayout::Pane(3)),
            }),
        };
        let left = grid.without(0).expect("three panes left");
        assert_eq!(left.order(), [0, 1, 2]);
        assert!(left.valid(3));
        // The pane that shared its column takes the whole column; the other two keep theirs.
        assert_eq!(share(&left, 0, PaneDir::Rows), 1.);
        assert_eq!(share(&left, 1, PaneDir::Columns), 0.5);
        assert_eq!(share(&left, 2, PaneDir::Columns), 0.5);
    }

    /// A share is the ratios of the splits that way above the pane, multiplied: a split one way
    /// leaves the size the other way whole.
    #[test]
    fn shares_come_from_the_splits_above_a_pane() {
        let layout = PaneLayout::Columns {
            ratio: 0.3,
            first: Box::new(PaneLayout::Pane(0)),
            second: Box::new(PaneLayout::Rows {
                ratio: 0.6,
                first: Box::new(PaneLayout::Pane(1)),
                second: Box::new(PaneLayout::Pane(2)),
            }),
        };
        assert_eq!(share(&layout, 0, PaneDir::Columns), 0.3);
        assert_eq!(share(&layout, 1, PaneDir::Columns), 0.7);
        assert_eq!(share(&layout, 2, PaneDir::Columns), 0.7);
        assert_eq!(share(&layout, 1, PaneDir::Rows), 0.6);
        assert_eq!(share(&layout, 2, PaneDir::Rows), 0.4);
        assert_eq!(share(&layout, 0, PaneDir::Rows), 1.);
        assert_eq!(layout.share(3, PaneDir::Columns), None);
    }

    /// The session leaves out a pane that shows Home: its split closes up, and the panes after
    /// it are numbered again.
    #[test]
    fn a_pane_without_a_folder_leaves_the_saved_layout() {
        let layout = PaneLayout::Columns {
            ratio: 0.4,
            first: Box::new(PaneLayout::Pane(0)),
            second: Box::new(PaneLayout::Columns {
                ratio: 0.5,
                first: Box::new(PaneLayout::Pane(1)),
                second: Box::new(PaneLayout::Pane(2)),
            }),
        };
        let kept = layout
            .remapped(&[Some(0), None, Some(1)])
            .expect("two panes left");
        assert_eq!(kept.order(), [0, 1]);
        assert!(kept.valid(2));
        assert!(kept.is_columns_pair(), "{kept:?}");
        assert_eq!(share(&kept, 0, PaneDir::Columns), 0.4);
        assert_eq!(layout.remapped(&[None, None, None]), None);
    }

    /// Two panes side by side are what versions before free splitting save: `panes` and `ratio`.
    #[test]
    fn two_panes_side_by_side_are_a_pair() {
        let pair = PaneLayout::chain(2, 0.4);
        assert!(pair.is_columns_pair());
        assert_eq!(share(&pair, 0, PaneDir::Columns), 0.4);
        assert_eq!(share(&pair, 1, PaneDir::Columns), 0.6);
        let stacked = PaneLayout::Rows {
            ratio: 0.5,
            first: Box::new(PaneLayout::Pane(0)),
            second: Box::new(PaneLayout::Pane(1)),
        };
        assert!(!stacked.is_columns_pair());
        let three = PaneLayout::chain(3, 0.5);
        assert_eq!(three.order(), [0, 1, 2]);
        assert!(!three.is_columns_pair());
    }
}


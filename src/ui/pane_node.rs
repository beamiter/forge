//! Typed structural view of a notebook pane tree.
//!
//! Every direct or split pane root carries a `PaneLeaf` controller. Reconstructing
//! the GTK `Paned` hierarchy into this recursive model gives navigation, focus,
//! close, move, and zoom operations one ownership-aware path without introducing
//! Relm4 or enabling Block splits.

use gtk4::prelude::*;
use gtk4::{Paned, Widget};
#[cfg(any(test, forge_legacy_renderer))]
use vte4::Terminal;

use super::{PaneLeaf, ZoomPageSwap};

#[derive(Clone)]
pub(crate) enum PaneNode {
    Leaf(PaneLeaf),
    Split {
        start: Box<PaneNode>,
        end: Box<PaneNode>,
    },
}

impl PaneNode {
    pub(crate) fn from_widget(widget: &Widget) -> Option<Self> {
        Self::from_widget_with_zoomed_leaf(widget, &mut None)
    }

    /// Read the full logical page while its zoomed leaf is detached.
    pub(crate) fn from_notebook_page(widget: &Widget, zoom: Option<&ZoomPageSwap>) -> Option<Self> {
        let Some(swap) = zoom.filter(|swap| &swap.zoomed_page == widget) else {
            return Self::from_widget(widget);
        };
        let mut zoomed_leaf = Some(&swap.zoomed_page);
        let node = Self::from_widget_with_zoomed_leaf(&swap.original_page, &mut zoomed_leaf)?;
        zoomed_leaf.is_none().then_some(node)
    }

    fn from_widget_with_zoomed_leaf(
        widget: &Widget,
        zoomed_leaf: &mut Option<&Widget>,
    ) -> Option<Self> {
        if let Ok(paned) = widget.clone().downcast::<Paned>() {
            let start = paned
                .start_child()
                .or_else(|| zoomed_leaf.take().cloned())?;
            let end = paned.end_child().or_else(|| zoomed_leaf.take().cloned())?;
            return Some(Self::Split {
                start: Box::new(Self::from_widget_with_zoomed_leaf(&start, zoomed_leaf)?),
                end: Box::new(Self::from_widget_with_zoomed_leaf(&end, zoomed_leaf)?),
            });
        }

        PaneLeaf::from_widget(widget).map(Self::Leaf)
    }

    pub(crate) fn is_split(&self) -> bool {
        matches!(self, Self::Split { .. })
    }

    pub(crate) fn leaves(&self) -> Vec<PaneLeaf> {
        let mut leaves = Vec::new();
        self.collect_leaves(&mut leaves);
        leaves
    }

    pub(crate) fn leaf_count(&self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Split { start, end } => start.leaf_count() + end.leaf_count(),
        }
    }

    pub(crate) fn focused_leaf(&self) -> Option<PaneLeaf> {
        let focus = self
            .first_leaf()?
            .root_widget()
            .root()
            .and_then(|root| root.focus());
        if let Some(focus) = focus {
            if let Some(leaf) = self.leaf_owning_widget(&focus) {
                return Some(leaf);
            }
        }

        // Retain the exact live-terminal check for unusual embedding states
        // where GTK has not exposed the root focus widget yet.
        self.focused_live_terminal_leaf()
    }

    pub(crate) fn active_leaf(&self) -> Option<PaneLeaf> {
        self.focused_leaf()
            .or_else(|| self.last_focused_leaf())
            .or_else(|| self.first_leaf())
    }

    #[cfg(any(test, forge_legacy_renderer))]
    pub(crate) fn active_terminal(&self) -> Option<Terminal> {
        self.active_leaf()
            .and_then(|controller| controller.terminal().cloned())
    }

    pub(crate) fn grab_focus(&self) {
        if let Some(controller) = self.active_leaf() {
            controller.grab_focus();
        }
    }

    fn collect_leaves(&self, leaves: &mut Vec<PaneLeaf>) {
        match self {
            Self::Leaf(controller) => leaves.push(controller.clone()),
            Self::Split { start, end } => {
                start.collect_leaves(leaves);
                end.collect_leaves(leaves);
            }
        }
    }

    fn leaf_owning_widget(&self, widget: &Widget) -> Option<PaneLeaf> {
        match self {
            Self::Leaf(controller) if controller.owns_widget(widget) => Some(controller.clone()),
            Self::Leaf(_) => None,
            Self::Split { start, end } => start
                .leaf_owning_widget(widget)
                .or_else(|| end.leaf_owning_widget(widget)),
        }
    }

    fn focused_live_terminal_leaf(&self) -> Option<PaneLeaf> {
        match self {
            Self::Leaf(controller) if controller.focus_widget().has_focus() => {
                Some(controller.clone())
            }
            Self::Leaf(_) => None,
            Self::Split { start, end } => start
                .focused_live_terminal_leaf()
                .or_else(|| end.focused_live_terminal_leaf()),
        }
    }

    fn last_focused_leaf(&self) -> Option<PaneLeaf> {
        self.leaves()
            .into_iter()
            .filter(|leaf| leaf.focus_serial() > 0)
            .max_by_key(PaneLeaf::focus_serial)
    }

    fn first_leaf(&self) -> Option<PaneLeaf> {
        match self {
            Self::Leaf(controller) => Some(controller.clone()),
            Self::Split { start, end } => start.first_leaf().or_else(|| end.first_leaf()),
        }
    }
}

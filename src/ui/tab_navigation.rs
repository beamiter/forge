//! Window-local terminal visits. The number in a `tab-N` widget name stays
//! stable across pinning, reordering and split-root replacement.
use crate::keybindings::Action;
use std::collections::HashSet;

#[derive(Default)]
pub(crate) struct TabHistory {
    visits: Vec<u32>,
}

impl TabHistory {
    pub(super) fn visit(&mut self, id: u32) {
        if self.visits.last() != Some(&id) {
            self.forget(id);
            self.visits.push(id);
        }
    }

    pub(super) fn forget(&mut self, id: u32) {
        self.visits.retain(|tab| *tab != id);
    }

    /// Resolve against the current strip. A filtered current tab still
    /// anchors directional navigation, but is never a destination.
    pub(super) fn target(&self, action: Action, current: u32, tabs: &[(u32, bool)]) -> Option<u32> {
        let index = tabs.iter().position(|&(id, _)| id == current)?;
        let visible = |&(id, shown): &(u32, bool)| shown.then_some(id);
        match action {
            Action::PrevTab => tabs[..index]
                .iter()
                .rev()
                .chain(tabs[index..].iter().rev())
                .find_map(visible),
            Action::NextTab => tabs[index + 1..]
                .iter()
                .chain(&tabs[..=index])
                .find_map(visible),
            Action::QuickSwitchTab(n) => {
                let mut shown = tabs.iter().filter_map(visible);
                let last = shown.clone().next_back();
                if n == 9 {
                    last
                } else {
                    shown.nth(n as usize).or(last)
                }
            }
            Action::SwitchToLastUsedTab => {
                let shown: HashSet<_> = tabs.iter().filter_map(visible).collect();
                self.visits
                    .iter()
                    .rev()
                    .copied()
                    .find(|id| *id != current && shown.contains(id))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Action::*, TabHistory};

    #[test]
    fn toggle_follows_visits_across_pin_reorder_and_repeated_selection() {
        let mut history = TabHistory::default();
        let tabs = [(3, true), (1, true), (2, true)];
        history.visit(1);
        assert_eq!(history.target(SwitchToLastUsedTab, 1, &tabs), None);
        for id in [2, 3, 3, 1, 1] {
            history.visit(id);
        }
        assert_eq!(history.visits, [2, 3, 1]);
        assert_eq!(history.target(SwitchToLastUsedTab, 1, &tabs), Some(3));
        history.visit(3);
        let reordered = [(2, true), (3, true), (1, true)];
        assert_eq!(history.target(SwitchToLastUsedTab, 3, &reordered), Some(1));
    }

    #[test]
    fn toggle_skips_closed_and_hidden_visits_without_forgetting_filtered_tabs() {
        let mut history = TabHistory::default();
        for id in 1..=4 {
            history.visit(id);
        }
        let mut tabs = [(1, true), (2, false), (4, true)];
        assert_eq!(history.target(SwitchToLastUsedTab, 4, &tabs), Some(1));
        history.forget(1);
        assert_eq!(history.target(SwitchToLastUsedTab, 4, &tabs), None);
        tabs[1].1 = true;
        assert_eq!(history.target(SwitchToLastUsedTab, 4, &tabs), Some(2));
    }

    #[test]
    fn keyboard_navigation_counts_only_visible_tabs_in_strip_order() {
        let history = TabHistory::default();
        let tabs = [(6, false), (2, true), (3, false), (1, true), (4, false)];
        for (action, current, target) in [
            (PrevTab, 2, 1),
            (NextTab, 1, 2),
            (NextTab, 3, 1),
            (PrevTab, 3, 2),
            (QuickSwitchTab(0), 3, 2),
            (QuickSwitchTab(1), 3, 1),
            (QuickSwitchTab(7), 2, 1),
            (QuickSwitchTab(9), 2, 1),
        ] {
            assert_eq!(history.target(action, current, &tabs), Some(target));
        }
        for action in [PrevTab, NextTab, QuickSwitchTab(0), SwitchToLastUsedTab] {
            assert_eq!(history.target(action, 3, &[(3, false)]), None);
            assert_eq!(history.target(action, 7, &tabs), None);
        }
    }
}

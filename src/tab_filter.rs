pub(crate) const FILTER_HELP: &str = "Filter visible titles or use is:pinned, is:marked, is:split, is:private, is:active and panes:2+. Prefix a condition with - to exclude it. title: searches literal title text.";

#[derive(Clone, Copy, Debug)]
pub(crate) struct TabState {
    pub pinned: bool,
    pub marked: bool,
    pub private: bool,
    pub active: bool,
    pub panes: usize,
}

pub(crate) struct TabFilter {
    scope: Option<crate::tab_scope::TabScope<'static>>,
    title: String,
    error: Option<&'static str>,
}

impl TabFilter {
    pub(crate) fn parse(query: &str) -> Self {
        match crate::tab_scope::TabScope::parse(query) {
            Ok(scope) => {
                let title = scope.title.to_lowercase();
                Self {
                    scope: Some(scope.state_only()),
                    title,
                    error: None,
                }
            }
            Err(error) => Self {
                scope: None,
                title: String::new(),
                error: Some(error),
            },
        }
    }
    pub(crate) fn error(&self) -> Option<&'static str> {
        self.error
    }
    pub(crate) fn needs_panes(&self) -> bool {
        self.scope.as_ref().is_some_and(|scope| scope.needs_panes())
    }
    pub(crate) fn needs_private(&self) -> bool {
        self.scope
            .as_ref()
            .is_some_and(|scope| scope.needs_private())
    }
    pub(crate) fn needs_active(&self) -> bool {
        self.scope
            .as_ref()
            .is_some_and(|scope| scope.needs_active())
    }
    pub(crate) fn matches(&self, title: &str, state: TabState) -> bool {
        if self.needs_panes() && state.panes == 0 {
            return false;
        }
        let title = if state.private { "Private" } else { title };
        self.scope.as_ref().is_some_and(|scope| {
            scope.matches(
                state.pinned,
                state.marked,
                state.private,
                state.active,
                state.panes,
            )
        }) && (self.title.is_empty() || title.to_lowercase().contains(&self.title))
    }
    /// Cycling is allowed to move away from an active-only result. All other
    /// metadata and title conditions still constrain ordinary navigation.
    pub(crate) fn navigation_matches(&self, title: &str, mut state: TabState) -> bool {
        if !self.needs_active() {
            return self.matches(title, state);
        }
        state.active = true;
        if self.matches(title, state) {
            return true;
        }
        state.active = false;
        self.matches(title, state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_titles_keep_privacy_and_use_current_state() {
        let base = TabState {
            pinned: true,
            marked: false,
            private: false,
            active: false,
            panes: 2,
        };
        let filter = TabFilter::parse("is:pinned -is:marked panes:2+ server");
        assert!(filter.matches("Build Server", base));
        assert!(!filter.matches(
            "Build Server",
            TabState {
                marked: true,
                ..base
            }
        ));
        assert!(!filter.matches("Build Server", TabState { panes: 1, ..base }));
        assert!(
            !TabFilter::parse("-panes:1").matches("Build Server", TabState { panes: 0, ..base })
        );
        assert!(!filter.matches(
            "Build Server",
            TabState {
                pinned: false,
                ..base
            }
        ));
        assert!(!filter.matches(
            "Build Server",
            TabState {
                private: true,
                ..base
            }
        ));
        let private = TabFilter::parse("is:private Private");
        assert!(private.matches(
            "secret project name",
            TabState {
                private: true,
                ..base
            }
        ));
        assert!(!TabFilter::parse("is:private secret").matches(
            "secret project name",
            TabState {
                private: true,
                ..base
            }
        ));
        assert!(TabFilter::parse("状态：置顶 -状态：标记 窗格数：2+ server")
            .matches("Build Server", base));
        assert!(TabFilter::parse("title:is:pinned").matches("is:pinned", base));
        for query in ["is:", "is:pinnd", "panes:two", "is:pinned -is:pinned"] {
            let bad = TabFilter::parse(query);
            assert!(bad.error().is_some(), "{query}");
            assert!(!bad.matches("Build Server", base));
        }
    }

    #[test]
    fn normal_navigation_ignores_only_the_active_dimension() {
        let query = TabFilter::parse("-is:active is:marked panes:2+");
        let active = TabState {
            pinned: false,
            marked: true,
            private: false,
            active: true,
            panes: 2,
        };
        assert!(!query.matches("editor", active));
        assert!(query.navigation_matches("editor", active));
        assert!(!query.navigation_matches(
            "editor",
            TabState {
                marked: false,
                ..active
            }
        ));
        assert!(!query.navigation_matches("editor", TabState { panes: 1, ..active }));
    }
}

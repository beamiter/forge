//! Git context for completed cards. Filesystem calls never run on GTK.

use gtk4::{glib, prelude::*};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::rc::{Rc, Weak};
use std::time::Duration;

const CARDS_PER_BATCH: usize = 32;

type ApplyBranch = Box<dyn FnOnce(&str)>;

struct Card {
    widget: glib::WeakRef<gtk4::Box>,
    pane: glib::WeakRef<gtk4::Box>,
    apply: ApplyBranch,
}

impl Card {
    fn eligible(&self) -> bool {
        let (Some(widget), Some(pane)) = (self.widget.upgrade(), self.pane.upgrade()) else {
            return false;
        };
        widget.is_ancestor(&pane) && pane_allows_branch(&pane, true)
    }
}

struct Lookup {
    cwd: Rc<str>,
    cards: Vec<Card>,
    retained: bool,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Rc<RefCell<Lookup>>>,
    retained: HashMap<Rc<str>, Weak<RefCell<Lookup>>>,
    running: bool,
    until_prune: usize,
}

thread_local! {
    static QUEUE: RefCell<Queue> = RefCell::new(Queue::default());
}

fn pane_allows_branch(pane: &gtk4::Box, require_attached: bool) -> bool {
    let ancestors = std::iter::successors(Some(pane.clone().upcast::<gtk4::Widget>()), |widget| {
        widget.parent()
    });
    let mut attached = false;
    for widget in ancestors {
        if crate::ui::PaneLeaf::widget_is_remote(&widget)
            || crate::ui::tab_private_title_cell(&widget).is_some_and(|flag| flag.get())
        {
            return false;
        }
        // A closed leaf drops its typed controller before GTK releases the
        // widgets. Reparenting and zoom keep that controller on the leaf.
        if require_attached {
            attached |= crate::ui::PaneLeaf::from_widget(&widget).is_some();
        }
    }
    !require_attached || attached
}

pub(super) fn request(
    cwd: &str,
    pane: &gtk4::Box,
    widget: &gtk4::Box,
    retained: bool,
    apply: impl FnOnce(&str) + 'static,
) {
    if !Path::new(cwd).is_absolute() || !pane_allows_branch(pane, false) {
        return;
    }
    let card = Card {
        widget: widget.downgrade(),
        pane: pane.downgrade(),
        apply: Box::new(apply),
    };
    let start = QUEUE.with(|queue| {
        let mut queue = queue.borrow_mut();
        if queue.until_prune == 0 {
            queue.prune();
        }
        queue.until_prune -= 1;
        if let Some(lookup) = retained
            .then(|| queue.retained.get(cwd).and_then(Weak::upgrade))
            .flatten()
        {
            lookup.borrow_mut().cards.push(card);
            return false;
        }
        let cwd: Rc<str> = cwd.into();
        let lookup = Rc::new(RefCell::new(Lookup {
            cwd: cwd.clone(),
            cards: vec![card],
            retained,
        }));
        if retained {
            queue.retained.insert(cwd, Rc::downgrade(&lookup));
        }
        queue.jobs.push_back(lookup);
        !std::mem::replace(&mut queue.running, true)
    });
    if start {
        glib::spawn_future_local(process());
    }
}

impl Queue {
    fn prune(&mut self) {
        let mut total_cards = 0;
        self.jobs.retain(|lookup| {
            let mut lookup = lookup.borrow_mut();
            lookup.cards.retain(Card::eligible);
            total_cards += lookup.cards.len();
            !lookup.cards.is_empty()
        });
        self.retained.retain(|_, lookup| lookup.strong_count() != 0);
        self.until_prune = total_cards.max(64);
    }
}

async fn process() {
    while let Some(lookup) = QUEUE.with(|queue| {
        let mut queue = queue.borrow_mut();
        let lookup = queue.jobs.pop_front();
        queue.running = lookup.is_some();
        lookup
    }) {
        let cwd = {
            let mut lookup = lookup.borrow_mut();
            lookup.cards.retain(Card::eligible);
            (!lookup.cards.is_empty()).then(|| (lookup.cwd.to_string(), lookup.retained))
        };
        let branch = if let Some((cwd, retained)) = cwd {
            gtk4::gio::spawn_blocking(move || {
                if retained {
                    super::css::git_branch_for(&cwd)
                } else {
                    // A repointed worktree may leave its previous HEAD in place.
                    super::css::git_branch_uncached(&cwd)
                }
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        let cards = {
            let mut lookup = lookup.borrow_mut();
            if lookup.retained {
                QUEUE.with(|queue| queue.borrow_mut().retained.remove(&lookup.cwd));
            }
            std::mem::take(&mut lookup.cards)
        };
        if let Some(branch) = branch {
            for (index, card) in cards.into_iter().enumerate() {
                if index != 0 && index % CARDS_PER_BATCH == 0 {
                    glib::timeout_future_with_priority(
                        glib::Priority::DEFAULT_IDLE,
                        Duration::ZERO,
                    )
                    .await;
                }
                if card.eligible() {
                    (card.apply)(&branch);
                }
            }
        }
    }
}

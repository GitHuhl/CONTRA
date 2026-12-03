//! [`Ui::memo`]: subtrees kept between frames.
use super::*;
use morf_scene::Id;

impl Ui {
    /// A subtree built only when `deps` changes: while `deps` equals what
    /// it was last frame, and nothing inside moved, `build` does not run
    /// and the runtime reuses the subtree it kept -- styled, laid out and
    /// painted -- without walking it again.
    ///
    /// "Moved" is the runtime's own state, tracked by the keys the subtree
    /// painted: a hover, press, capture or focus arriving or leaving (the
    /// host calls [`Ui::anticipate`] with the pointer before building; a
    /// hand-driven `Ui` must too, or a hover lands on the frame after), the
    /// canvas shape under the pointer, a spring, transition, glide, morph or
    /// scroll still in flight, a tween or play it read still running, and
    /// any button, key, text or wheel input, which every tree reads. The
    /// frame after one of those the closure runs again.
    ///
    /// `deps` is the caller's side of it and must cover everything else
    /// `build` reads: the model, sizes, the clock, the raw pointer, and the
    /// enclosing subtree's disabled state. A cheap hash of generation
    /// counters is the idea; a missed input paints last frame's subtree.
    /// What the caller declares on the returned element (a size, a cursor)
    /// is honoured every frame: a reuse hands back the root as `build` made
    /// it, and a root declared differently from last frame is laid out and
    /// painted again over the kept children, without running `build`.
    /// `id` must be unique among the frame's memos. Memos nest. A memo
    /// whose subtree floats a node (a popup) is built every frame: memoise
    /// what is under the float instead.
    ///
    /// ```
    /// # use morf::prelude::*;
    /// let mut ui = Ui::default();
    /// let mut built = 0;
    /// for _ in 0..3 {
    ///     let side = ui.memo("side", 7, |_| {
    ///         built += 1;
    ///         col([block(40., 40.).id("a"), block(40., 40.).id("b")])
    ///     });
    ///     ui.frame(row([side]), Some(Size::new(100., 100.)), PointerInput::default(), 0.016)
    ///         .unwrap();
    /// }
    /// assert_eq!(built, 1);
    /// ```
    pub fn memo(
        &mut self,
        id: impl Into<Id>,
        deps: impl std::hash::Hash,
        build: impl FnOnce(&mut Self) -> El,
    ) -> El {
        let id: Id = id.into();
        self.memo_impl(id.as_str(), deps, build, false)
    }

    /// Retain layout-positioned floating children along with this subtree.
    /// Unlike `memo`, a float alone does not force another build. Floats are
    /// still resolved and hit-tested each frame; their deferred paint is never
    /// spliced from a stale memo span. Use layout anchors/pins, or include any
    /// manually computed floating positions in `deps`.
    pub fn memo_with_layout_floats(
        &mut self,
        id: impl Into<Id>,
        deps: impl std::hash::Hash,
        build: impl FnOnce(&mut Self) -> El,
    ) -> El {
        let id: Id = id.into();
        self.memo_impl(id.as_str(), deps, build, true)
    }

    fn memo_impl(
        &mut self,
        id: &str,
        deps: impl std::hash::Hash,
        build: impl FnOnce(&mut Self) -> El,
        layout_floats: bool,
    ) -> El {
        // ponytail: `deps` compares by its SipHash, so two deps that collide
        // share a subtree; pass something `Eq` and store it if that matters.
        let deps = {
            let mut h = std::hash::DefaultHasher::new();
            deps.hash(&mut h);
            std::hash::Hasher::finish(&h)
        };
        // The scene carries a memo as a number: each id gets its own for as
        // long as its memo is kept, so two ids never share one.
        let next = &mut self.next_memo;
        let key = *(self.memo_ids)
            .entry(morf_scene::Id::runtime(id))
            .or_insert_with(|| {
                *next += 1;
                *next
            });
        self.issued += 1;
        let reads_input = self.kept.get(&key).is_none_or(|k| k.input);
        let cold = self.cold_all || (self.hot_all && reads_input) || self.hot.contains(&key);
        if let Some(k) = self.kept.get_mut(&key) {
            let me = self.me;
            let kept = TREES.with(|t| t.borrow().contains_key(&(me, key)));
            if !cold && k.deps == deps && k.still && k.layout_floats == layout_floats && kept {
                k.live = true;
                k.idle = 0;
                // Reused, it still reads what it read: an enclosing build
                // that hands it out reads input through it.
                if k.input {
                    // `saw_input`, by field: `k` holds `kept`.
                    self.input_reads.set(self.input_reads.get() + 1);
                }
                let read = std::mem::take(&mut k.read);
                // What it read is still read, as the closure would have.
                for id in &read {
                    if let Some(n) = self.nodes.get_mut(id.as_str()) {
                        n.tween.iter_mut().for_each(|t| t.0 = true);
                        n.play.iter_mut().for_each(|p| p.0 = true);
                    }
                }
                // Reads stay on the building ones around it too.
                if !self.building.is_empty() {
                    self.read.extend(read.iter().cloned());
                }
                self.kept.get_mut(&key).expect("just read").read = read;
                if let Some(el) = shells(me, key, |s| placeholder(key, &s.built)) {
                    return el;
                }
            }
        }
        self.building.push((key, self.read.len(), true));
        let reads_before = self.input_reads.get();
        let mut el = build(self);
        let input = self.input_reads.get() != reads_before;
        let (_, from, still) = self.building.pop().expect("pushed above");
        let read = self.read[from..].to_vec();
        let built = shell_of(&el);
        if self.building.is_empty() {
            self.read.clear();
        }
        debug_assert!(
            el.payload().extras().memo.is_none(),
            "a memo's root cannot be another memo's root"
        );
        el.payload_mut().extras_mut().memo = Some(morf_scene::Memo {
            id: key,
            reused: false,
        });
        let me = self.me;
        let old = TREES.with(|t| t.borrow_mut().remove(&(me, key)));
        if let Some(old) = old {
            Self::retire_tree(old);
        }
        put_shells(
            me,
            key,
            Some(Shells {
                built,
                delivered: None,
            }),
        );
        self.kept.insert(
            key,
            Kept {
                id: morf_scene::Id::runtime(id),
                deps,
                layout_floats,
                nested: Vec::new(),
                read,
                still,
                live: true,
                input,
                idle: 0,
            },
        );
        el
    }
    /// Whether placeholder `n` of memo `id` is declared as the caller last
    /// delivered that memo's root.
    pub(super) fn declared_as_delivered(&self, n: &El, id: u64) -> bool {
        let got = shell_of(n);
        let same = shells(self.me, id, |s| s.delivered.as_ref() == Some(&got)).unwrap_or(false);
        Self::retire_tree(got);
        same
    }
    /// Put every kept memo subtree back where the build left its
    /// placeholder, and return where each memo's root is, by child-index
    /// path. Walks only until it has met every root the build handed out.
    /// Check the tree as it will appear after memo expansion without moving
    /// retained trees or descending beyond the frame's depth budget.
    pub(super) fn validate_expanded_tree_budget(&mut self, root: &El) -> Result<(), SceneError> {
        if self.issued == 0 {
            return Ok(());
        }
        let limits = self.layout_limits;
        self.expanded_memos.clear();
        TREES.with(|trees| {
            let trees = trees.borrow();
            Self::validate_tree_budget_with(root, limits, |node| {
                if let Some(memo) = node.payload().extras().memo
                    && memo.reused
                    && self.expanded_memos.insert(memo.id)
                    && let Some(tree) = trees.get(&(self.me, memo.id))
                {
                    tree
                } else {
                    node
                }
            })
        })
    }

    pub(super) fn splice(&mut self, root: &mut El) -> Vec<(Vec<usize>, u64)> {
        let mut found = Vec::new();
        let mut left = std::mem::take(&mut self.issued);
        if left > 0 {
            self.seek(root, &mut Vec::new(), &mut found, &mut left);
        }
        found
    }
    /// [`Ui::splice`] below `n`. Returns whether every root has been met.
    pub(super) fn seek(
        &mut self,
        n: &mut El,
        path: &mut Vec<usize>,
        found: &mut Vec<(Vec<usize>, u64)>,
        left: &mut usize,
    ) -> bool {
        if let Some(m) = n.payload().extras().memo {
            *left -= 1;
            if m.reused {
                self.fill(n, path, m.id, found);
                return *left == 0;
            }
            found.push((path.clone(), m.id));
            // What the caller made of the root it was handed, to tell next
            // frame whether its placeholder was declared the same way.
            let delivered = shell_of(n);
            let old = shells(self.me, m.id, |s| s.delivered.replace(delivered)).flatten();
            if let Some(old) = old {
                Self::retire_tree(old);
            }
        }
        for (j, c) in n.children_mut().iter_mut().enumerate() {
            if *left == 0 {
                break;
            }
            path.push(j);
            self.seek(c, path, found, left);
            path.pop();
        }
        *left == 0
    }
    /// Swap placeholder `n` for kept memo `id`, and its nested ones into it.
    pub(super) fn fill(
        &mut self,
        n: &mut El,
        path: &[usize],
        id: u64,
        found: &mut Vec<(Vec<usize>, u64)>,
    ) {
        let Some(k) = self.kept.get_mut(&id) else {
            return;
        };
        let me = self.me;
        let Some(tree) = TREES.with(|t| t.borrow_mut().remove(&(me, id))) else {
            return;
        };
        k.live = true;
        k.idle = 0;
        let nested = std::mem::take(&mut k.nested);
        // The placeholder is the root as built, plus whatever the caller did
        // to it this frame. Declared as last frame, the kept tree stands;
        // otherwise the root takes this frame's declaration over the kept
        // children and the subtree is laid out and walked again, not
        // painted from a stale root.
        let got = shell_of(n);
        let same = shells(me, id, |s| s.delivered.as_ref() == Some(&got)).unwrap_or(false);
        let mut tree = tree;
        if same {
            Self::retire_tree(got);
            Self::retire_tree(std::mem::replace(n, tree));
        } else {
            n.swap_children(&mut tree);
            Self::retire_tree(tree);
            let old = shells(me, id, |s| s.delivered.replace(got)).flatten();
            if let Some(old) = old {
                Self::retire_tree(old);
            }
        }
        n.payload_mut().extras_mut().memo = Some(morf_scene::Memo { id, reused: same });
        found.push((path.to_vec(), id));
        for (rel, inner) in nested {
            let at: Vec<usize> = path.iter().chain(&rel).copied().collect();
            // A path the kept tree no longer has leaves that memo out; the
            // capture below finds nothing there and forgets it.
            if let Some(slot) = node_at(n, &rel) {
                self.fill(slot, &at, inner, found);
            }
        }
    }
    /// Take every memo's styled subtree back out of the resolved tree,
    /// innermost first, leaving placeholders for nested ones. What is left
    /// is the tree automatic retention judges the next frame against.
    pub(super) fn capture(&mut self, mut root: El, found: &[(Vec<usize>, u64)]) -> El {
        // Each root's nearest enclosing root.
        let parent = |p: &[usize]| {
            found
                .iter()
                .enumerate()
                .filter(|(_, (q, _))| q.len() < p.len() && p.starts_with(q))
                .max_by_key(|(_, (q, _))| q.len())
                .map(|(i, _)| i)
        };
        let parents: Vec<Option<usize>> = found.iter().map(|(p, _)| parent(p)).collect();
        let mut order: Vec<usize> = (0..found.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(found[i].0.len()));
        for i in order {
            let (path, id) = &found[i];
            // A nested memo's placeholder is declared as it was delivered:
            // an outer memo reused next frame refills it unchanged.
            let mark = shells(self.me, *id, |s| {
                placeholder(*id, s.delivered.as_ref().unwrap_or(&s.built))
            })
            .unwrap_or_else(|| placeholder(*id, &morf_scene::block(0.0, 0.0)));
            let Some(slot) = node_at(&mut root, path) else {
                // The tree moved under a recorded path: never index out of
                // bounds in a host. Forget the memo; its next call builds it.
                debug_assert!(false, "memo {id} lost its path {path:?}");
                self.forget_memo(*id);
                continue;
            };
            let tree = std::mem::replace(slot, mark);
            let nested = found
                .iter()
                .zip(&parents)
                .filter(|(_, p)| **p == Some(i))
                .map(|((q, c), _)| (q[path.len()..].to_vec(), *c))
                .collect();
            if let Some(k) = self.kept.get_mut(id) {
                k.nested = nested;
                let old = TREES.with(|t| t.borrow_mut().insert((self.me, *id), tree));
                if let Some(old) = old {
                    Self::retire_tree(old);
                }
            }
        }
        root
    }
}

/// Memos kept while no frame hands them out (a closed tab, a folded panel),
/// past which the longest idle go first.
// ponytail: a count, not bytes; a byte budget if parked trees ever hold
// large pictures of their own (pictures are shared `Arc`s today).
const PARKED: usize = 4096;

impl Ui {
    /// Notes that a build read input (a response, keys, focus, the pointer,
    /// scroll): the memos building now are rebuilt when input arrives.
    pub(super) fn saw_input(&self) {
        self.input_reads.set(self.input_reads.get() + 1);
    }

    /// After a frame: a memo it did not hand out is parked, not dropped, so
    /// showing it again (a tab switched back, a panel unfolded) reuses it
    /// when its deps still match. Past [`PARKED`] the longest idle go.
    pub(super) fn park_memos(&mut self) {
        let mut parked = Vec::new();
        for (id, k) in &mut self.kept {
            if std::mem::take(&mut k.live) {
                k.idle = 0;
            } else {
                k.idle = k.idle.saturating_add(1);
                parked.push((k.idle, *id));
            }
        }
        if parked.len() > PARKED {
            parked.sort_unstable_by_key(|&(idle, _)| std::cmp::Reverse(idle));
            for &(_, id) in &parked[..parked.len() - PARKED] {
                self.forget_memo(id);
            }
        }
    }

    /// Drop everything kept for memo `id`: its next call builds it.
    fn forget_memo(&mut self, id: u64) {
        if let Some(k) = self.kept.remove(&id) {
            self.memo_ids.remove(&k.id);
        }
        let old = TREES.with(|t| t.borrow_mut().remove(&(self.me, id)));
        if let Some(old) = old {
            Self::retire_tree(old);
        }
        put_shells(self.me, id, None);
    }
}

thread_local! {
    /// The kept [`Ui::memo`] subtrees by `(Ui::me, memo number)`. An `El`
    /// holds closures that are not `Send` and a `Ui` must be: the trees stay
    /// on the thread that built them, and a `Ui` that moves thread builds
    /// its memos over.
    ///
    /// ponytail: one table per thread, shared by every `Ui` on it and
    /// probed per memo per frame. Move it onto `Ui` if `El` ever becomes
    /// `Send`, or if a host runs many `Ui`s on one thread.
    pub(super) static TREES: std::cell::RefCell<HashMap<(u64, u64), El>> =
        std::cell::RefCell::new(HashMap::new());
    /// Each kept memo's root declarations; see [`Shells`].
    pub(super) static SHELLS: std::cell::RefCell<HashMap<(u64, u64), Shells>> =
        std::cell::RefCell::new(HashMap::new());
}
pub(super) static NEXT_UI: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Ui {
    /// Release this UI's memo trees on the calling thread.
    ///
    /// Native hosts must call this on the rendering thread before closing or
    /// moving the UI to another thread. Memo trees can hold plugin closures;
    /// leaving them in a long-lived host thread delays their destruction until
    /// thread exit. The next frame rebuilds missing memos normally.
    pub fn release_thread_memos(&self) {
        let removed = TREES.try_with(|trees| {
            let mut trees = trees.borrow_mut();
            let keys: Vec<_> = trees
                .keys()
                .filter(|(ui, _)| *ui == self.me)
                .copied()
                .collect();
            keys.into_iter()
                .filter_map(|key| trees.remove(&key))
                .collect::<Vec<_>>()
        });
        // Captured destructors can re-enter the memo table (or drop a UI).
        // Never execute them while holding its RefCell borrow.
        if let Ok(removed) = removed {
            for root in removed {
                Self::discard_tree(root);
            }
        }
        let shells = SHELLS.try_with(|shells| {
            let mut shells = shells.borrow_mut();
            let keys: Vec<_> = shells
                .keys()
                .filter(|(ui, _)| *ui == self.me)
                .copied()
                .collect();
            keys.into_iter()
                .filter_map(|key| shells.remove(&key))
                .collect::<Vec<_>>()
        });
        if let Ok(shells) = shells {
            for s in shells {
                Self::discard_tree(s.built);
                if let Some(d) = s.delivered {
                    Self::discard_tree(d);
                }
            }
        }
        let previous = super::retain::PREVIOUS.try_with(|p| p.borrow_mut().remove(&self.me));
        if let Ok(Some((_, root))) = previous {
            Self::discard_tree(root);
        }
        morf_scene::clear_declaration_storage();
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.release_thread_memos();
    }
}

/// One [`Ui::memo`] subtree between frames.
pub(super) struct Kept {
    /// The id it was built under, whose number it holds in `memo_ids`.
    pub(super) id: morf_scene::Id,
    pub(super) deps: u64,
    pub(super) layout_floats: bool,
    /// Its styled subtree, last frame's, sits in [`TREES`] while it is out
    /// of the tree. Memos nested in it are kept on their own, and it holds
    /// placeholders where they go: their paths below it, and ids.
    pub(super) nested: Vec<(Vec<usize>, u64)>,
    /// The tweens and plays its closure read, and whether every one of them
    /// was at rest when it did.
    pub(super) read: Vec<morf_scene::Id>,
    pub(super) still: bool,
    /// Handed out, or brought back inside one that was, this frame.
    pub(super) live: bool,
    /// Its build read input ([`Ui::saw_input`]): input arriving rebuilds it.
    pub(super) input: bool,
    /// Frames since one handed it out.
    pub(super) idle: u32,
}

/// A memo's root declaration, without children, kept beside its tree in
/// [`SHELLS`] (an `El` is not `Send`, so it cannot live on the `Ui`).
pub(super) struct Shells {
    /// As `build` returned it: what a reuse hands back for the caller to
    /// declare on again.
    pub(super) built: El,
    /// As the caller last delivered it to a frame.
    pub(super) delivered: Option<El>,
}

/// Run `f` on memo `key`'s shells, if it has any. `f` must not drop an `El`
/// (destructors can re-enter the table): hand anything replaced back out.
pub(super) fn shells<R>(me: u64, key: u64, f: impl FnOnce(&mut Shells) -> R) -> Option<R> {
    SHELLS.with(|t| t.borrow_mut().get_mut(&(me, key)).map(f))
}

/// Replace (or with `None` remove) memo `key`'s shells, dropping the old
/// ones outside the table borrow.
pub(super) fn put_shells(me: u64, key: u64, new: Option<Shells>) {
    let old = SHELLS.with(|t| {
        let mut t = t.borrow_mut();
        match new {
            Some(s) => t.insert((me, key), s),
            None => t.remove(&(me, key)),
        }
    });
    if let Some(old) = old {
        Ui::retire_tree(old.built);
        if let Some(d) = old.delivered {
            Ui::retire_tree(d);
        }
    }
}

/// What [`Ui::memo`] hands back for a subtree it kept: the frame puts the
/// kept one in its place.
pub(super) fn placeholder(id: u64, built: &El) -> El {
    let mut el = built.clone();
    el.payload_mut().extras_mut().memo = Some(morf_scene::Memo { id, reused: true });
    el
}

/// `n` without its children or memo mark: the declaration a caller can
/// change on a memo's root.
pub(super) fn shell_of(n: &El) -> El {
    let mut s = n.shell();
    let element = s.payload_mut();
    if let Some(extras) = element.extras.as_mut() {
        extras.memo = None;
        if **extras == morf_scene::Extras::default() {
            element.extras = None;
        }
    }
    s
}

/// The node at child-index `path` below `n`, if the tree still has one
/// there.
pub(super) fn node_at<'a>(n: &'a mut El, path: &[usize]) -> Option<&'a mut El> {
    path.iter().try_fold(n, |n, &j| n.children_mut().get_mut(j))
}

#[cfg(test)]
mod lifetime_tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn captured(dropped: Rc<Cell<usize>>) -> El {
        struct Capture(Rc<Cell<usize>>);
        impl Drop for Capture {
            fn drop(&mut self) {
                TREES.with(|trees| assert!(trees.try_borrow_mut().is_ok()));
                let mut element = Element::default();
                element.extras_mut().memo = None;
                self.0.set(self.0.get() + 1);
            }
        }
        let capture = Capture(dropped);
        morf_scene::canvas(move |_| {
            let _ = &capture;
            Vec::new()
        })
    }

    #[test]
    fn replaced_memos_release_captures_outside_the_table_borrow() {
        let mut ui = Ui::default();
        let dropped = Rc::new(Cell::new(0));
        for generation in 0..3 {
            let root = ui.memo("owner", generation, |_| captured(dropped.clone()));
            assert_eq!(dropped.get(), generation);
            ui.frame(root, Some(Size::new(30., 30.)), Input::default(), 0.016)
                .unwrap();
        }
        ui.release_thread_memos();
        assert_eq!(dropped.get(), 3);
    }

    /// An omitted memo is parked, its captures kept; past [`PARKED`] the
    /// longest idle is let go, its captures released outside the table.
    #[test]
    fn omitted_memos_release_captures_outside_the_table_borrow() {
        let mut ui = Ui::default();
        let dropped = Rc::new(Cell::new(0));
        let root = ui.memo("owner", 0, |_| captured(dropped.clone()));
        ui.frame(root, Some(Size::new(30., 30.)), Input::default(), 0.016)
            .unwrap();
        ui.frame(morf_scene::block(30., 30.), None, Input::default(), 0.016)
            .unwrap();
        assert_eq!(dropped.get(), 0, "parked, not dropped");
        let mut limits = ui.layout_limits();
        limits.nodes = 4 * PARKED;
        ui.set_layout_limits(limits).unwrap();
        let others = (0..PARKED)
            .map(|n| ui.memo(format!("other-{n}"), 0, |_| morf_scene::block(1., 1.)))
            .collect::<Vec<_>>();
        ui.frame(morf_scene::col(others), None, Input::default(), 0.016)
            .unwrap();
        ui.frame(morf_scene::block(30., 30.), None, Input::default(), 0.016)
            .unwrap();
        assert_eq!(dropped.get(), 1, "the longest idle goes first");
    }

    #[test]
    fn quiet_memo_placeholders_reuse_their_rare_field_box() {
        let mut ui = Ui::default();
        let root = ui.memo("root", 0, |_| morf_scene::block(30., 30.));
        let offered = Some(Size::new(30., 30.));
        ui.frame(root, offered, Input::default(), 0.016).unwrap();
        morf_scene::clear_declaration_storage();
        let mut address = None;
        for _ in 0..4 {
            let root = ui.memo("root", 0, |_| panic!("unchanged root rebuilt"));
            let current = &**root.payload().extras.as_ref().unwrap() as *const morf_scene::Extras;
            if let Some(previous) = address {
                assert_eq!(current, previous);
            }
            address = Some(current);
            ui.frame(root, offered, Input::default(), 0.016).unwrap();
            assert!(ui.retained_frame);
        }
    }

    #[test]
    fn releasing_memos_drops_captures_outside_the_thread_local_borrow() {
        struct Capture(Rc<Cell<bool>>);
        impl Drop for Capture {
            fn drop(&mut self) {
                TREES.with(|trees| assert!(trees.try_borrow_mut().is_ok()));
                self.0.set(true);
            }
        }
        let ui = Ui::default();
        let dropped = Rc::new(Cell::new(false));
        let capture = Capture(dropped.clone());
        let el = morf_scene::canvas(move |_| {
            let _ = &capture;
            Vec::new()
        });
        TREES.with(|trees| trees.borrow_mut().insert((ui.me, 0), el));
        ui.release_thread_memos();
        assert!(dropped.get());
        TREES.with(|trees| assert!(!trees.borrow().keys().any(|(owner, _)| *owner == ui.me)));
    }
}

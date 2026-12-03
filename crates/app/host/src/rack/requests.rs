//! What the parts' scripts ask the control side to build, off the audio
//! thread: effect units, and plans with their zone edits applied.

use std::sync::Arc;

use contra_engine::{Engine, Prepared, PreparedRacks, ZoneEdit, ir};
use contra_protocol::Ring;
use contra_stream::{Files, StreamClient};

use super::{Command, Plan, Rack};

/// A part's plan with its scripts' zone edits applied, each with whether it
/// took. It comes back from the audio side holding the plan it replaced.
pub struct ZoneSwap {
    pub plan: Arc<Plan>,
    pub edits: Box<[(ZoneEdit, bool)]>,
    /// Optional off-thread pre-built rack/chain replacements swapped in
    /// atomically alongside `plan`.
    pub racks: Option<PreparedRacks>,
}

/// One or more purged groups whose heads were read in a batch.
pub struct Woken {
    pub part: usize,
    pub generation: u64,
    pub unpurges: Vec<contra_engine::Unpurge>,
}

/// The zone-edit channels between the rack and its audio side.
pub struct ZoneRings {
    /// Zone edits the parts' scripts made: (part, its load, edit).
    pub edits: Ring<(usize, u64, ZoneEdit)>,
    /// Swaps done or refused, to free here.
    pub done: Ring<Box<ZoneSwap>>,
}

impl ZoneRings {
    pub fn new(parts: usize) -> Self {
        Self {
            // A callback's edits arrive in one block: an engine queues 1024.
            edits: Ring::new(1024 * parts),
            done: Ring::new(4 * parts),
        }
    }
}

/// Drains `(part, generation, item)` tuples from `ring`, grouped by `(part, generation)`.
fn drain_by_part<T, U>(
    ring: &Ring<(usize, u64, T)>,
    mut map: impl FnMut(T) -> U,
) -> Vec<(usize, u64, Vec<U>)> {
    let mut batches: Vec<(usize, u64, Vec<U>)> = Vec::new();
    while let Some((part, generation, item)) = ring.recv() {
        let item = map(item);
        if let Some(b) = batches
            .iter_mut()
            .find(|b| (b.0, b.1) == (part, generation))
        {
            b.2.push(item);
        } else {
            batches.push((part, generation, vec![item]));
        }
    }
    batches
}

impl Rack {
    /// Builds what scripts asked for since the last tick and sends it in.
    pub(super) fn script_requests(&mut self) {
        self.effect_requests();
        self.zone_edits();
        self.unpurges();
        self.user_zones();
    }

    pub(super) fn send_plan_swap(
        &mut self,
        part: usize,
        generation: u64,
        plan: Arc<Plan>,
        edits: Box<[(ZoneEdit, bool)]>,
        racks: Option<PreparedRacks>,
    ) {
        let swap = Box::new(ZoneSwap { plan, edits, racks });
        self.send(Command::Zones {
            part,
            generation,
            swap,
        });
    }

    fn user_zones(&mut self) {
        for part in 0..self.parts.len() {
            let Some(Some(p)) = self.parts.get_mut(part) else {
                continue;
            };
            let Some(plan) = p.plan.as_deref().filter(|p| !p.user_zones.is_empty()) else {
                continue;
            };
            let Some((grown, diagnostics)) =
                contra_prepare::user_zones(plan, &mut self.store, &|s| contra_stream::open(s))
            else {
                continue;
            };
            let name = p.name.clone();
            self.notices.extend(
                diagnostics
                    .iter()
                    .map(|d| format!("part {} ({name}): {}: {}", part + 1, d.feature, d.detail)),
            );
            p.diagnostics.extend(diagnostics);
            let (generation, plan) = (p.script.generation, Arc::new(grown));
            p.plan = Some(Arc::clone(&plan));
            self.send_plan_swap(part, generation, plan, Box::default(), None);
        }
    }

    /// Purged groups scripts asked for: pending unpurges for each part are
    /// batched into a single `Command::Zones` swap and a single background
    /// head-reading job instead of one-by-one roundtrips.
    fn unpurges(&mut self) {
        for (part, generation, requests) in drain_by_part(&self.channels.unpurges, |u| u) {
            let Some(Some(p)) = self.parts.get_mut(part) else {
                continue;
            };
            let Some(base_plan) = p
                .plan
                .as_deref()
                .filter(|_| p.script.generation == generation)
            else {
                continue;
            };
            let mut wanted_groups: Vec<u32> = requests.iter().map(|u| u.group).collect();
            wanted_groups.sort_unstable();
            wanted_groups.dedup();
            let samples: Vec<_> = base_plan
                .dormant
                .iter()
                .filter(|d| wanted_groups.binary_search(&d.group).is_ok())
                .flat_map(|d| d.samples.iter())
                .collect();
            let files = Files::new(samples.iter().map(|s| s.file.as_path()));

            let (mut grown_plan, mut woken_groups) = (None::<Plan>, Vec::new());
            let (mut pending_woken, mut ready_now) = (Vec::new(), Vec::new());
            for u in requests {
                let current = grown_plan.as_ref().unwrap_or(base_plan);
                if let Some((grown, diagnostics, _)) =
                    contra_prepare::wake(current, u.group, &mut self.store, &|s| files.open(s))
                {
                    self.notices.extend(
                        diagnostics
                            .iter()
                            .filter(|d| d.impact != ir::Impact::Latent)
                            .map(|d| {
                                format!(
                                    "part {} ({}): {}: {}",
                                    part + 1,
                                    p.name,
                                    d.feature,
                                    d.detail
                                )
                            }),
                    );
                    p.diagnostics.extend(diagnostics);
                    grown_plan = Some(grown);
                    woken_groups.push(u.group);
                    pending_woken.push(u);
                } else if woken_groups.contains(&u.group) {
                    pending_woken.push(u);
                } else {
                    ready_now.push(u);
                }
            }

            if let Some(grown) = grown_plan {
                let grown = Arc::new(grown);
                p.plan = Some(Arc::clone(&grown));
                self.send_plan_swap(part, generation, grown, Box::default(), None);
                let (done, heads) = (self.woken.0.clone(), self.store.take_heads());
                let lanes = std::thread::available_parallelism().map_or(4, |n| n.get() * 3);
                let fallback = pending_woken.clone();
                let spawn = std::thread::Builder::new()
                    .name("contra-unpurge".into())
                    .spawn(move || {
                        if let Some(heads) = heads {
                            heads.load(lanes);
                        }
                        let _ = done.send(Woken {
                            part,
                            generation,
                            unpurges: pending_woken,
                        });
                    });
                if spawn.is_err() {
                    ready_now.extend(fallback);
                }
            }
            for unpurge in ready_now {
                self.send(Command::Unpurged {
                    part,
                    generation,
                    unpurge,
                    took: true,
                });
            }
        }
        while let Ok(w) = self.woken.1.try_recv() {
            for unpurge in w.unpurges {
                self.send(Command::Unpurged {
                    part: w.part,
                    generation: w.generation,
                    unpurge,
                    took: true,
                });
            }
        }
    }

    /// Effect types scripts loaded.
    fn effect_requests(&mut self) {
        while let Some((part, generation, request)) = self.channels.requests.recv() {
            let Some(Some(p)) = self.parts.get_mut(part) else {
                continue;
            };
            if p.script.generation != generation {
                continue;
            }
            let here = (request.at, request.slot);
            let (asked, ty) = (request.response.is_some(), request.ty);
            let unit = Prepared::new(request, p.plan.as_deref(), self.rate);
            if let Some(name) = unit.response_name() {
                p.slot_responses.retain(|&(at, slot, _)| (at, slot) != here);
                p.slot_responses.push((here.0, here.1, name.to_owned()));
            } else if let Some(ty) = ty.filter(|_| !asked) {
                p.slot_types.retain(|&(at, slot, _)| (at, slot) != here);
                p.slot_types.push((here.0, here.1, ty));
                p.slot_responses.retain(|&(at, slot, _)| (at, slot) != here);
            }
            self.send(Command::Effect {
                part,
                generation,
                unit: Box::new(Some(unit)),
            });
        }
    }

    /// Each part's zone edits since the last tick, applied together to a
    /// copy of its plan (KSP manual: a callback's `set_zone_par` calls run
    /// together after it), which becomes the part's plan.
    fn zone_edits(&mut self) {
        while self.channels.zones.done.recv().is_some() {}
        for (part, generation, mut edits) in
            drain_by_part(&self.channels.zones.edits, |e| (e, false))
        {
            let Some(Some(p)) = self.parts.get_mut(part) else {
                continue;
            };
            let Some(mut plan) = p
                .plan
                .as_deref()
                .filter(|_| p.script.generation == generation)
                .cloned()
            else {
                continue;
            };
            for (e, took) in &mut edits {
                *took = e.apply(&mut plan);
            }
            if let Some((grown, diagnostics)) =
                contra_prepare::user_zones(&plan, &mut self.store, &|s| contra_stream::open(s))
            {
                plan = grown;
                p.diagnostics.extend(diagnostics);
            }
            let plan =
                Arc::new(contra_prepare::tables(&plan, &self.store.client()).unwrap_or(plan));
            p.plan = Some(Arc::clone(&plan));
            self.send_plan_swap(part, generation, plan, edits.into(), None);
        }
    }
}

/// Gives the zones `on init` moved into a wavetable group their tables,
/// before the engine plays.
pub(super) fn init_tables(engine: &mut Engine, client: &StreamClient) {
    if let Some(plan) = contra_prepare::tables(engine.plan(), client) {
        engine.swap_plan(&mut Arc::new(plan), &[]);
    }
}


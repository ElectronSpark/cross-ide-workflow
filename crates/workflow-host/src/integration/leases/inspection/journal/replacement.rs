//! One-time replacement for a stopped lease in the private fixture.
use super::super::super::{Claim, Holder, Instant, Part};
use super::super::{Allocation, Check, allocation, freeze};
use super::*;

mod site;
#[cfg(test)]
mod tests;
pub(in crate::integration::leases) use site::ReplacementSite;

const REPLACEMENTS: &str = "lease-replacements";

/// Consumed by the fixture checkout after the original reservation is launched.
pub(in crate::integration) struct ResumedCheckout {
    number: usize,
    first: usize,
}

impl ResumedCheckout {
    pub(in crate::integration) fn into_slot(self) -> (usize, usize) {
        (self.number, self.first)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::integration::leases) enum ReplacementStatus {
    Unclaimed,
    Pending,
    Recorded(Ticket),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Replacement {
    ticket: Ticket,
    review_request: u64,
    job: u64,
    owner: u64,
    generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) planned_tree: Option<usize>,
    completed: Option<Ticket>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    prepared: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resumed_from: Option<u64>,
}

fn original<'a>(rows: &'a [Entry], ticket: &Ticket, request: u64) -> Result<&'a Entry, Error> {
    rows.iter()
        .find(|row| row.ticket == *ticket && row.intent.is_some_and(|i| i.request == request))
        .ok_or(Error::InvalidData)
}

fn same_scope(left: &Allocation, right: &Allocation) -> bool {
    left.job == right.job
        && left.branch == right.branch
        && left.base == right.base
        && left.parts == right.parts
}

impl Replacement {
    pub(super) fn resumable(&self) -> bool {
        self.prepared
            && self.pending()
            && self.planned_tree.is_some()
            && self.resumed_from.is_none()
    }

    pub(super) fn pending(&self) -> bool {
        self.completed.is_none()
    }

    pub(super) fn has_unknown_pending_slot(&self) -> bool {
        self.planned_tree.is_none() && self.completed.is_none()
    }

    pub(super) fn load(
        tx: &dyn Tx,
        rows: &[Entry],
        highest: &mut u64,
    ) -> Result<BTreeMap<usize, Self>, Error> {
        let stored = tx.scan(REPLACEMENTS, None, MAX_TREES + 1)?;
        if stored.len() > MAX_TREES {
            return Err(Error::InvalidData);
        }
        let mut replacements = BTreeMap::new();
        let mut assigned = BTreeSet::new();
        let mut planned = BTreeSet::new();
        for (key, bytes) in stored {
            let intent: Self = decode(&bytes)?;
            let row = original(rows, &intent.ticket, intent.review_request)?;
            let old = &row.snapshot.allocation;
            let review_generation = row.intent.ok_or(Error::InvalidData)?.generation;
            if key != intent.ticket.tree.to_string()
                || row.finding != Some(Finding::CleanStopped)
                || intent.job != old.job
                || intent.owner == 0
                || (intent.prepared && (intent.planned_tree.is_none() || !intent.pending()))
                || intent.generation <= review_generation
                || intent.resumed_from.is_some_and(|prior| {
                    intent.prepared
                        || intent.planned_tree.is_none()
                        || prior <= review_generation
                        || prior >= intent.generation
                })
                || rows.iter().any(|entry| {
                    entry.intent.is_some_and(|i| {
                        i.generation == intent.generation
                            || intent.resumed_from == Some(i.generation)
                    })
                })
            {
                return Err(Error::InvalidData);
            }
            if let Some(tree) = intent.planned_tree
                && (tree <= old.tree
                    || !planned.insert(tree)
                    || match &intent.completed {
                        Some(ticket) => ticket.tree != tree,
                        None => rows.iter().any(|r| r.ticket.tree == tree),
                    })
            {
                return Err(Error::InvalidData);
            }
            if let Some(ticket) = &intent.completed {
                let new = rows
                    .iter()
                    .find(|r| r.ticket == *ticket)
                    .ok_or(Error::InvalidData)?;
                let new = &new.snapshot.allocation;
                if !assigned.insert(ticket.tree)
                    || ticket.tree == intent.ticket.tree
                    || new.owner != intent.owner
                    || new.generation != intent.generation
                    || !same_scope(old, new)
                {
                    return Err(Error::InvalidData);
                }
            }
            *highest = (*highest).max(intent.generation);
            if replacements.insert(intent.ticket.tree, intent).is_some() {
                return Err(Error::InvalidData);
            }
        }
        Ok(replacements)
    }

    fn save(&self, tx: &mut dyn Tx) -> Result<(), Error> {
        tx.put(REPLACEMENTS, &self.ticket.tree.to_string(), encode(self)?)
    }
}

fn no_registered_overlap(state: &State, ticket: &Ticket, old: &Allocation) -> bool {
    state
        .meta
        .pending
        .iter()
        .all(|intent| !intent.overlaps(old.job, &old.branch, old.parts))
        && state.rows.iter().all(|row| {
            let allocation = &row.snapshot.allocation;
            row.ticket == *ticket
                || (row.finding == Some(Finding::CleanStopped)
                    && state
                        .replacements
                        .get(&row.ticket.tree)
                        .is_none_or(|r| r.completed.is_some()))
                || (allocation.job != old.job
                    && allocation.branch != old.branch
                    && allocation.parts & old.parts == 0)
        })
}

impl Journal {
    pub(in crate::integration::leases) fn replacement_status(
        &self,
        ticket: &Ticket,
        review_request: u64,
    ) -> Check<ReplacementStatus> {
        self.transact(|_, state| {
            original(&state.rows, ticket, review_request)?;
            Ok(match state.replacements.get(&ticket.tree) {
                None => ReplacementStatus::Unclaimed,
                Some(intent) => match &intent.completed {
                    None => ReplacementStatus::Pending,
                    Some(ticket) => ReplacementStatus::Recorded(ticket.clone()),
                },
            })
        })
    }

    /// Read the launch phase of a pending replacement without issuing authority.
    pub(in crate::integration::leases) fn replacement_prepared(
        &self,
        ticket: &Ticket,
        review_request: u64,
    ) -> Check<Option<bool>> {
        self.transact(|_, state| {
            original(&state.rows, ticket, review_request)?;
            Ok(state
                .replacements
                .get(&ticket.tree)
                .filter(|intent| intent.pending())
                .map(|intent| intent.prepared))
        })
    }

    pub(in crate::integration::leases) fn replacement_site(
        &self,
        repo: &Repository,
        ticket: &Ticket,
        review_request: u64,
    ) -> Check<ReplacementSite> {
        let read = || {
            require(
                root_id(repo.fixture_root())? == self.anchor.root,
                "lease journal fixture changed",
            )?;
            self.transact(|_, state| {
                let original = original(&state.rows, ticket, review_request)?;
                let intent = state
                    .replacements
                    .get(&ticket.tree)
                    .ok_or(Error::InvalidData)?;
                Ok((original.snapshot.clone(), intent.clone()))
            })
        };
        let (original, intent) = read()?;
        let site = intent
            .planned_tree
            .map_or(ReplacementSite::Unknown, |tree| {
                site::observe(repo, tree, &original.allocation.base)
            });
        require(
            read()? == (original, intent),
            "replacement record changed during observation",
        )?;
        Ok(site)
    }

    /// Observe the original checkout site without returning write authority.
    pub(in crate::integration::leases) fn claim_site(
        &self,
        repo: &Repository,
        generation: u64,
        claim: &Claim<'_>,
    ) -> Check<Option<ReplacementSite>> {
        let read = || {
            require(
                root_id(repo.fixture_root())? == self.anchor.root,
                "lease journal fixture changed",
            )?;
            self.lookup_claim(generation, claim)
        };
        let original = read()?;
        let result = original.as_ref().and_then(|record| match record {
            ClaimRecord::Pending {
                intent,
                allow_missing_admin: true,
            } => Some(site::observe_without_admin(repo, intent.tree, &intent.base)),
            ClaimRecord::Pending {
                intent,
                allow_missing_admin: false,
            } => Some(site::observe(repo, intent.tree, &intent.base)),
            ClaimRecord::Registered(row) => {
                let a = &row.snapshot.allocation;
                Some(site::observe(repo, a.tree, &a.base))
            }
            ClaimRecord::Settled(_) => None,
        });
        require(
            read()? == original,
            "claim record changed during observation",
        )?;
        Ok(result)
    }

    pub(in crate::integration::leases) fn replace_once(
        &self,
        lab: &mut Lab<'_>,
        ticket: &Ticket,
        review_request: u64,
        stopped: &StopProof,
        claim: Claim<'_>,
    ) -> Check<Holder> {
        self.replace(lab, ticket, review_request, stopped, claim, false)
    }

    pub(in crate::integration::leases) fn resume_prepared_replacement(
        &self,
        lab: &mut Lab<'_>,
        ticket: &Ticket,
        review_request: u64,
        stopped: &StopProof,
        claim: Claim<'_>,
    ) -> Check<Holder> {
        self.replace(lab, ticket, review_request, stopped, claim, true)
    }

    fn replace(
        &self,
        lab: &mut Lab<'_>,
        ticket: &Ticket,
        review_request: u64,
        stopped: &StopProof,
        claim: Claim<'_>,
        resume: bool,
    ) -> Check<Holder> {
        require(
            root_id(lab.repo.fixture_root())? == self.anchor.root,
            "lease journal fixture changed",
        )?;
        let generation = lab.leases.generation;
        let until = claim.until;
        let cold = if resume {
            Some(
                self.cold_replacements
                    .get(&ticket.tree)
                    .ok_or("no cold-open prepared replacement for the original ticket")?,
            )
        } else {
            None
        };
        let snapshot = self.transact(|_, state| {
            let row = original(&state.rows, ticket, review_request)?;
            if row.finding != Some(Finding::CleanStopped)
                || state.replacements.get(&ticket.tree) != cold
            {
                return Err(Error::InvalidData);
            }
            Ok(row.snapshot.clone())
        })?;
        let old = &snapshot.allocation;
        let parts = u8::from(claim.parts.contains(&Part::Left))
            | (u8::from(claim.parts.contains(&Part::Right)) << 1);
        require(
            claim.job == old.job
                && claim.branch == old.branch
                && claim.base == old.base
                && parts == old.parts
                && claim.owner != 0
                && !lab.leases.stopped
                && Instant::now() < until,
            "replacement claim differs from the stopped lease",
        )?;
        require(
            lab.leases
                .rows
                .values()
                .filter(|lease| !lease.released)
                .all(|lease| {
                    lease.job != claim.job
                        && lease.branch != claim.branch
                        && lease.parts.is_disjoint(&claim.parts)
                }),
            "replacement overlaps an active lease",
        )?;
        require(
            inspect(lab, &snapshot, stopped) == Finding::CleanStopped,
            "original worktree no longer qualifies for replacement",
        )?;
        let current_allocations = lab
            .leases
            .rows
            .iter()
            .map(|(&fence, lease)| {
                allocation(
                    lab,
                    Holder {
                        owner: lease.owner,
                        generation,
                        fence,
                    },
                )
                .map(|(row, _)| row)
            })
            .collect::<Check<Vec<_>>>()?;
        let first = lab.repo.next_checkout_number()?;
        let (mut intent, planned_tree) = if let Some(prior) = cold {
            let tree = prior
                .planned_tree
                .ok_or("prepared replacement has no reserved tree")?;
            require(
                prior.resumable()
                    && prior.ticket == *ticket
                    && prior.review_request == review_request
                    && prior.job == claim.job
                    && prior.owner == claim.owner
                    && lab.leases.rows.is_empty()
                    && lab.leases.next_fence == 0,
                "cold replacement intent or checkout site does not match",
            )?;
            (prior.clone(), tree)
        } else {
            let pending = self.transact(|tx, mut state| {
                let planned_tree = state.next_available(first)?;
                let intent = Replacement {
                    ticket: ticket.clone(),
                    review_request,
                    job: claim.job,
                    owner: claim.owner,
                    generation,
                    planned_tree: Some(planned_tree),
                    completed: None,
                    prepared: true,
                    resumed_from: None,
                };
                let row = original(&state.rows, ticket, review_request)?;
                if row.snapshot != snapshot
                    || row.finding != Some(Finding::CleanStopped)
                    || state.replacements.contains_key(&ticket.tree)
                    || state.tree_count() >= MAX_TREES
                    || planned_tree <= old.tree
                    || generation < state.meta.generation
                    || state.has_settled_generation(generation)
                    || state.meta.pending.iter().any(|intent| {
                        intent.generation == generation && intent.fence > lab.leases.next_fence
                    })
                    || state.rows.iter().any(|entry| {
                        let allocation = &entry.snapshot.allocation;
                        allocation.generation == generation
                            && allocation.fence > lab.leases.next_fence
                    })
                    || (generation == state.meta.generation
                        && !state
                            .replacements
                            .values()
                            .any(|r| r.generation == generation)
                        && !state
                            .rows
                            .iter()
                            .any(|r| current_allocations.contains(&r.snapshot.allocation)))
                    || !no_registered_overlap(&state, ticket, old)
                    || lab.leases.stopped
                    || Instant::now() >= until
                {
                    return Err(Error::InvalidData);
                }
                intent.save(tx)?;
                state.meta.generation = generation;
                save_meta(tx, &state.meta)?;
                Ok((intent, planned_tree))
            })?;

            #[cfg(all(test, any(unix, windows)))]
            super::process::replacement_checkpoint("intent");
            pending
        };
        if resume {
            require(
                inspect(lab, &snapshot, stopped) == Finding::CleanStopped
                    && site::observe(lab.repo, planned_tree, &old.base) == ReplacementSite::Absent,
                "cold replacement original or reserved site changed",
            )?;
        }
        require(
            lab.repo.next_checkout_number()? == first,
            "replacement checkout number changed",
        )?;
        intent = self.transact(|tx, mut state| {
            let row = original(&state.rows, ticket, review_request)?;
            if row.snapshot != snapshot
                || row.finding != Some(Finding::CleanStopped)
                || state.replacements.get(&ticket.tree) != Some(&intent)
                || (if resume {
                    generation <= state.meta.generation
                        || state
                            .replacements
                            .values()
                            .any(Replacement::has_unknown_pending_slot)
                } else {
                    state.meta.generation != generation
                })
                || state.tree_count() > MAX_TREES
                || lab.leases.generation != generation
                || lab
                    .leases
                    .next_fence
                    .checked_add(1)
                    .is_some_and(|fence| state.fence_taken(generation, fence))
                || !no_registered_overlap(&state, ticket, old)
                || lab.leases.stopped
                || Instant::now() >= until
            {
                return Err(Error::InvalidData);
            }
            let mut launched = intent.clone();
            launched.prepared = false;
            if resume {
                launched.resumed_from = Some(intent.generation);
                launched.generation = generation;
                state.meta.generation = generation;
                save_meta(tx, &state.meta)?;
            }
            launched.save(tx)?;
            Ok(launched)
        })?;
        #[cfg(all(test, any(unix, windows)))]
        super::process::replacement_checkpoint("launch");
        let holder = if resume {
            lab.claim_resumed(
                claim,
                ResumedCheckout {
                    number: planned_tree,
                    first,
                },
            )?
        } else {
            lab.claim_checked(claim, Some(planned_tree))?
        };
        #[cfg(all(test, any(unix, windows)))]
        super::process::replacement_checkpoint("tree");
        let handed_back = (|| {
            require(
                inspect(lab, &snapshot, stopped) == Finding::CleanStopped,
                "original worktree changed during replacement",
            )?;
            let new = freeze(lab, holder)?;
            self.transact(|tx, state| {
                let row = original(&state.rows, ticket, review_request)?;
                let allocation = &new.allocation;
                if row.snapshot != snapshot
                    || row.finding != Some(Finding::CleanStopped)
                    || state.replacements.get(&ticket.tree) != Some(&intent)
                    || state.meta.generation != generation
                    || state.tree_count() > MAX_TREES
                    || allocation.tree != planned_tree
                    || state.rows.iter().any(|r| r.ticket.tree == allocation.tree)
                    || !no_registered_overlap(&state, ticket, old)
                    || !same_scope(old, allocation)
                    || allocation.owner != intent.owner
                    || allocation.generation != generation
                    || state.fence_taken(allocation.generation, allocation.fence)
                    || lab.leases.stopped
                    || Instant::now() >= until
                {
                    return Err(Error::InvalidData);
                }
                let new_ticket = make_ticket(&self.anchor, &new)?;
                save(
                    tx,
                    &Entry {
                        snapshot: new,
                        ticket: new_ticket.clone(),
                        intent: None,
                        finding: None,
                    },
                )?;
                intent.completed = Some(new_ticket);
                intent.save(tx)
            })
        })();
        if let Err(error) = handed_back {
            lab.revoke(holder)?;
            return Err(error);
        }
        #[cfg(all(test, any(unix, windows)))]
        super::process::replacement_checkpoint("recorded");
        Ok(holder)
    }
}

//! Durable coordination evidence for a single private Git fixture.
use super::super::{Claim, GENERATION, Holder, Leases, Part, allocate_generation};
use super::{
    DirectoryIdentity, Finding, Hash, Lab, Repository, Snapshot, StopProof, directory_identity,
    hash, inspect, physical, require,
};
use crate::batch::is_digest;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Instant;
use workflow_application::{Error, Ledger, Tx};
use workflow_store::SqliteLedger;

mod pending;
#[cfg(test)]
mod process;
mod replacement;
use pending::Pending;
pub(in crate::integration) use replacement::ResumedCheckout;
pub(in crate::integration::leases) use replacement::{ReplacementSite, ReplacementStatus};

const PROJECT: &str = "private-s717";
const DIRECTORY: &str = "lease-journal";
const JOURNALED: &str = "lease-journal-required";
const META: &str = "lease-inspection";
const ROWS: &str = "original-leases";
const MAX_TREES: usize = 64;
const MAX_SETTLED: usize = 4;
const MAX_RECORD_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::integration::leases) struct Anchor {
    root: Hash,
    lineage: [u8; 16],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::integration::leases) struct Ticket {
    tree: usize,
    digest: Hash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::integration::leases) enum Outcome {
    Recorded(Finding),
    /// The previously committed finding. The worktree was not inspected again.
    Replay {
        recorded: Finding,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Meta {
    anchor: Anchor,
    generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<Pending>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    settled: Vec<Pending>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    request: u64,
    generation: u64,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    snapshot: Snapshot,
    ticket: Ticket,
    intent: Option<Intent>,
    finding: Option<Finding>,
}

#[derive(PartialEq, Eq)]
enum ClaimRecord {
    Pending {
        intent: Pending,
        allow_missing_admin: bool,
    },
    Settled(Pending),
    Registered(Box<Entry>),
}

#[derive(Clone, Copy)]
enum ClaimSearch {
    Exact(u64),
    All,
    After(u64),
}

struct State {
    meta: Meta,
    rows: Vec<Entry>,
    replacements: BTreeMap<usize, replacement::Replacement>,
}

pub(in crate::integration::leases) struct Journal {
    db: SqliteLedger,
    anchor: Anchor,
    directory: PathBuf,
    directory_id: DirectoryIdentity,
    identity_file_id: Option<DirectoryIdentity>,
    cold_prepared: Option<Vec<Pending>>,
    cold_replacements: BTreeMap<usize, replacement::Replacement>,
}

fn identity_file_id(directory: &Path) -> super::Check<Option<DirectoryIdentity>> {
    // The ledger holds an exclusive lock on this file. Inspect metadata only.
    let metadata = physical(&directory.join("identity"), false)?;
    require(metadata.len() <= 4096, "oversized lease journal identity")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Some((metadata.dev(), metadata.ino())))
    }
    #[cfg(not(unix))]
    {
        Ok(metadata.created().ok())
    }
}

pub(in crate::integration) fn require_unjournaled(repo: &Repository) -> super::Check<()> {
    for name in [DIRECTORY, JOURNALED] {
        match std::fs::symlink_metadata(repo.fixture_root().join(name)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err("persistent lease claims require the lease journal".into()),
        }
    }
    Ok(())
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(value).map_err(|_| Error::InvalidData)
}

fn decode<T: DeserializeOwned + Serialize>(raw: &[u8]) -> Result<T, Error> {
    if raw.len() > MAX_RECORD_BYTES {
        return Err(Error::InvalidData);
    }
    let value = serde_json::from_slice(raw).map_err(|_| Error::InvalidData)?;
    if encode(&value)? != raw {
        return Err(Error::InvalidData);
    }
    Ok(value)
}

fn save_meta(tx: &mut dyn Tx, meta: &Meta) -> Result<(), Error> {
    let bytes = encode(meta)?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(Error::InvalidData);
    }
    tx.put("office", META, bytes)
}

fn root_id(root: &Path) -> super::Check<Hash> {
    require(
        root.is_absolute()
            && root
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("workflow-s5b-")),
        "not a private lease fixture",
    )?;
    physical(root, true)?;
    let path = root.canonicalize().map_err(|_| "unknown lease fixture")?;
    Ok(hash(path.as_os_str().as_encoded_bytes()))
}

fn recorded_branch(branch: &str) -> bool {
    branch.strip_prefix("refs/heads/").is_some_and(|name| {
        name.len() <= 256
            && name.split('/').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
    })
}

fn requested_parts(claim: &Claim<'_>) -> u8 {
    u8::from(claim.parts.contains(&Part::Left))
        | (u8::from(claim.parts.contains(&Part::Right)) << 1)
}

fn live_claim(lab: &mut Lab<'_>, holder: Holder) -> super::Check<()> {
    require(!lab.leases.stopped, "lease writes are stopped")?;
    let lease = lab.leases.held(holder)?;
    require(
        !lease.revoked && Instant::now() < lease.until,
        "lease not writable",
    )
}

fn make_ticket(anchor: &Anchor, snapshot: &Snapshot) -> Result<Ticket, Error> {
    let original = &snapshot.allocation;
    if original.root != anchor.root
        || [
            original.job,
            original.owner,
            original.generation,
            original.fence,
        ]
        .contains(&0)
        || original.tree == 0
        || !(1..=3).contains(&original.parts)
        || !matches!(original.base.len(), 40 | 64)
        || !is_digest(&original.base, original.base.len())
        || snapshot.head != original.base
        || !recorded_branch(&original.branch)
    {
        return Err(Error::InvalidData);
    }
    Ok(Ticket {
        tree: original.tree,
        digest: hash(encode(&("lease-first-allocation-v1", anchor, snapshot))?),
    })
}

fn save(tx: &mut dyn Tx, entry: &Entry) -> Result<(), Error> {
    tx.put(ROWS, &entry.ticket.tree.to_string(), encode(entry)?)
}

impl State {
    fn load(tx: &dyn Tx, expected: &Anchor) -> Result<Self, Error> {
        let meta: Meta = decode(&tx.get("office", META)?.ok_or(Error::InvalidData)?)?;
        if tx.lineage() != expected.lineage || meta.anchor != *expected {
            return Err(Error::InvalidData);
        }
        let stored = tx.scan(ROWS, None, MAX_TREES + 1)?;
        if stored.len().saturating_add(meta.pending.len()) > MAX_TREES {
            return Err(Error::InvalidData);
        }
        let mut rows = Vec::with_capacity(stored.len());
        let mut requests = BTreeSet::new();
        let mut generations = BTreeSet::new();
        let mut fences = BTreeSet::new();
        let mut highest = 0;
        for (key, raw) in stored {
            let row: Entry = decode(&raw)?;
            let allocation = &row.snapshot.allocation;
            if row.ticket != make_ticket(expected, &row.snapshot)?
                || key != row.ticket.tree.to_string()
                || allocation.generation > meta.generation
                || !fences.insert((allocation.generation, allocation.fence))
                || row.intent.is_none() && row.finding.is_some()
            {
                return Err(Error::InvalidData);
            }
            if let Some(intent) = row.intent
                && (intent.request == 0
                    || intent.generation <= row.snapshot.allocation.generation
                    || intent.generation > meta.generation
                    || !requests.insert(intent.request)
                    || !generations.insert(intent.generation))
            {
                return Err(Error::InvalidData);
            }
            highest = highest.max(row.snapshot.allocation.generation);
            if let Some(intent) = row.intent {
                highest = highest.max(intent.generation);
            }
            rows.push(row);
        }
        let replacements = replacement::Replacement::load(tx, &rows, &mut highest)?;
        let state = Self {
            meta,
            rows,
            replacements,
        };
        for (index, intent) in state.meta.pending.iter().enumerate() {
            if !intent.valid()
                || intent.generation > state.meta.generation
                || state.has_review_generation(intent.generation)
                || state.meta.pending[..index].iter().any(|earlier| {
                    earlier.tree == intent.tree
                        || earlier.overlaps(intent.job, &intent.branch, intent.parts)
                        || (earlier.generation == intent.generation
                            && earlier.fence == intent.fence)
                })
                || state.rows.iter().any(|row| {
                    let allocation = &row.snapshot.allocation;
                    allocation.tree == intent.tree
                        || allocation.job == intent.job
                        || allocation.branch == intent.branch
                        || (allocation.generation == intent.generation
                            && allocation.fence == intent.fence)
                        || (state.replacements.contains_key(&row.ticket.tree)
                            && intent.overlaps(
                                allocation.job,
                                &allocation.branch,
                                allocation.parts,
                            ))
                })
                || state
                    .replacements
                    .values()
                    .any(|other| other.planned_tree == Some(intent.tree))
            {
                return Err(Error::InvalidData);
            }
            highest = highest.max(intent.generation);
        }
        if state.meta.settled.len() > MAX_SETTLED {
            return Err(Error::InvalidData);
        }
        for (index, settled) in state.meta.settled.iter().enumerate() {
            let conflicts = |generation, fence, job, branch: &str| {
                generation == settled.generation
                    && (fence == settled.fence || job == settled.job || branch == settled.branch)
            };
            if !settled.valid()
                || !settled.prepared
                || settled.generation > state.meta.generation
                || state.has_review_generation(settled.generation)
                || state.meta.settled[..index]
                    .iter()
                    .chain(&state.meta.pending)
                    .any(|other| conflicts(other.generation, other.fence, other.job, &other.branch))
                || state.rows.iter().any(|row| {
                    let a = &row.snapshot.allocation;
                    conflicts(a.generation, a.fence, a.job, &a.branch)
                })
            {
                return Err(Error::InvalidData);
            }
            highest = highest.max(settled.generation);
        }
        if highest != state.meta.generation {
            return Err(Error::InvalidData);
        }
        Ok(state)
    }

    fn tree_count(&self) -> usize {
        self.rows.len()
            + self.meta.pending.len()
            + self
                .replacements
                .values()
                .filter(|intent| intent.pending())
                .count()
    }

    fn slot_taken(&self, tree: usize) -> bool {
        self.rows.iter().any(|row| row.ticket.tree == tree)
            || self.meta.pending.iter().any(|intent| intent.tree == tree)
            || self
                .replacements
                .values()
                .any(|intent| intent.planned_tree == Some(tree))
    }

    fn next_available(&self, mut tree: usize) -> Result<usize, Error> {
        if self
            .replacements
            .values()
            .any(replacement::Replacement::has_unknown_pending_slot)
        {
            return Err(Error::InvalidData);
        }
        while self.slot_taken(tree) {
            tree = tree.checked_add(1).ok_or(Error::SequenceExhausted)?;
        }
        Ok(tree)
    }

    fn has_review_generation(&self, generation: u64) -> bool {
        self.rows.iter().any(|row| {
            row.intent
                .is_some_and(|intent| intent.generation == generation)
        })
    }

    fn has_settled_generation(&self, generation: u64) -> bool {
        self.meta
            .settled
            .iter()
            .any(|row| row.generation == generation)
    }

    fn check_claim(
        &self,
        generation: u64,
        fence: u64,
        job: u64,
        branch: &str,
        parts: u8,
    ) -> Result<(), Error> {
        if self.tree_count() >= MAX_TREES
            || generation < self.meta.generation
            || self.meta.pending.iter().any(|intent| {
                intent.overlaps(job, branch, parts)
                    || (intent.generation == generation && intent.fence >= fence)
            })
            || self.has_review_generation(generation)
            || self.has_settled_generation(generation)
        {
            return Err(Error::InvalidData);
        }
        for row in &self.rows {
            let original = &row.snapshot.allocation;
            // Only an explicit replacement can reuse an observed job or branch.
            if original.job == job
                || original.branch == branch
                || (original.generation == generation && original.fence >= fence)
                || (self.replacements.contains_key(&row.ticket.tree) && original.parts & parts != 0)
            {
                return Err(Error::InvalidData);
            }
        }
        Ok(())
    }

    fn fence_taken(&self, generation: u64, fence: u64) -> bool {
        self.rows.iter().any(|row| {
            let allocation = &row.snapshot.allocation;
            (allocation.generation, allocation.fence) == (generation, fence)
        }) || self
            .meta
            .pending
            .iter()
            .any(|intent| (intent.generation, intent.fence) == (generation, fence))
    }

    fn register_snapshot(
        &mut self,
        tx: &mut dyn Tx,
        anchor: &Anchor,
        snapshot: &Snapshot,
    ) -> Result<Ticket, Error> {
        let ticket = make_ticket(anchor, snapshot)?;
        if let Some(old) = self.rows.iter().find(|row| row.ticket.tree == ticket.tree) {
            if old.ticket != ticket || old.snapshot != *snapshot {
                return Err(Error::InvalidData);
            }
            return Ok(ticket);
        }
        let allocation = &snapshot.allocation;
        if self.tree_count() >= MAX_TREES
            || self.slot_taken(ticket.tree)
            || self.has_review_generation(allocation.generation)
            || self.has_settled_generation(allocation.generation)
            || self.fence_taken(allocation.generation, allocation.fence)
            || self
                .meta
                .pending
                .iter()
                .any(|intent| intent.overlaps(allocation.job, &allocation.branch, allocation.parts))
        {
            return Err(Error::InvalidData);
        }
        self.meta.generation = self.meta.generation.max(snapshot.allocation.generation);
        save_meta(tx, &self.meta)?;
        save(
            tx,
            &Entry {
                snapshot: snapshot.clone(),
                ticket: ticket.clone(),
                intent: None,
                finding: None,
            },
        )?;
        Ok(ticket)
    }

    fn row(&mut self, ticket: &Ticket) -> Result<&mut Entry, Error> {
        self.rows
            .iter_mut()
            .find(|row| row.ticket == *ticket)
            .ok_or(Error::InvalidData)
    }
}

impl Journal {
    pub(in crate::integration::leases) fn create(
        repo: &Repository,
    ) -> super::Check<(Self, Anchor)> {
        let root = repo.fixture_root();
        let digest = root_id(root)?;
        let directory = root.join(DIRECTORY);
        std::fs::File::create_new(root.join(JOURNALED))
            .map_err(|_| "cannot mark the fixture as journaled")?;
        let db = SqliteLedger::init(&directory, PROJECT)
            .map_err(|_| "cannot create the private lease journal")?;
        let anchor = db
            .transact(|tx| {
                let anchor = Anchor {
                    root: digest,
                    lineage: tx.lineage(),
                };
                let meta = Meta {
                    anchor: anchor.clone(),
                    generation: 0,
                    pending: vec![],
                    settled: vec![],
                };
                save_meta(tx, &meta)?;
                Ok(anchor)
            })
            .map_err(|_| "cannot bind the private lease journal")?;
        Ok((
            Self {
                db,
                anchor: anchor.clone(),
                directory_id: directory_identity(&directory)?,
                identity_file_id: identity_file_id(&directory)?,
                cold_prepared: None,
                cold_replacements: BTreeMap::new(),
                directory,
            },
            anchor,
        ))
    }

    pub(in crate::integration::leases) fn open(
        repo: &Repository,
        anchor: &Anchor,
    ) -> super::Check<Self> {
        Self::open_at(repo.fixture_root(), anchor)
    }

    fn open_at(root: &Path, anchor: &Anchor) -> super::Check<Self> {
        require(
            root_id(root)? == anchor.root,
            "lease journal fixture changed",
        )?;
        let dir = root.join(DIRECTORY);
        physical(&dir, true)?;
        let db = SqliteLedger::open(&dir, PROJECT)
            .map_err(|_| "cannot open the private lease journal")?;
        let mut journal = Self {
            db,
            anchor: anchor.clone(),
            directory_id: directory_identity(&dir)?,
            identity_file_id: identity_file_id(&dir)?,
            cold_prepared: None,
            cold_replacements: BTreeMap::new(),
            directory: dir,
        };
        let (highest, prepared, replacements) = journal.transact(|_, state| {
            Ok((
                state.meta.generation,
                state
                    .meta
                    .pending
                    .into_iter()
                    .filter(|row| row.prepared)
                    .collect(),
                state
                    .replacements
                    .into_iter()
                    .filter(|(_, row)| row.resumable())
                    .collect(),
            ))
        })?;
        journal.cold_prepared = Some(prepared);
        journal.cold_replacements = replacements;
        GENERATION.fetch_max(highest, Ordering::Relaxed);
        Ok(journal)
    }

    fn check_directory(&self) -> super::Check<()> {
        require(
            directory_identity(&self.directory)? == self.directory_id
                && identity_file_id(&self.directory)? == self.identity_file_id,
            "lease journal directory changed",
        )?;
        physical(&self.directory.join("active"), false)?;
        Ok(())
    }

    pub(in crate::integration::leases) fn claim_new(
        &self,
        lab: &mut Lab<'_>,
        claim: Claim<'_>,
    ) -> super::Check<Holder> {
        require(
            root_id(lab.repo.fixture_root())? == self.anchor.root,
            "lease journal fixture changed",
        )?;
        let fence = lab.preflight_claim(&claim)?;
        let generation = lab.leases.generation;
        let first = lab.repo.next_checkout_number()?;
        let pending = self.transact(|tx, mut state| {
            let tree = state.next_available(first)?;
            let mut intent = Pending::new(tree, generation, fence, &claim);
            intent.prepared = true;
            if !intent.valid() {
                return Err(Error::InvalidData);
            }
            state.check_claim(generation, fence, claim.job, claim.branch, intent.parts)?;
            state.meta.pending.push(intent.clone());
            state.meta.generation = generation;
            save_meta(tx, &state.meta)?;
            Ok(intent)
        })?;
        #[cfg(all(test, any(unix, windows)))]
        process::claim_checkpoint("intent", generation);
        require(
            lab.repo.next_checkout_number()? == first,
            "ordinary checkout number changed",
        )?;
        let pending = self.transact(|tx, mut state| {
            let current = state
                .meta
                .pending
                .iter_mut()
                .find(|intent| **intent == pending && intent.prepared)
                .ok_or(Error::InvalidData)?;
            current.prepared = false;
            let launched = current.clone();
            save_meta(tx, &state.meta)?;
            Ok(launched)
        })?;
        #[cfg(all(test, any(unix, windows)))]
        process::claim_checkpoint("launch", generation);
        let holder = match lab.claim_checked(claim, Some(pending.tree)) {
            Ok(holder) => holder,
            Err(error) => {
                lab.leases.next_fence = lab.leases.next_fence.max(fence);
                return Err(error);
            }
        };
        #[cfg(all(test, any(unix, windows)))]
        process::claim_checkpoint("checkout", generation);
        let custody = (|| {
            let snapshot = super::freeze(lab, holder)?;
            let allocation = &snapshot.allocation;
            self.transact(|tx, mut state| {
                let position = state
                    .meta
                    .pending
                    .iter()
                    .position(|intent| intent == &pending)
                    .ok_or(Error::InvalidData)?;
                if !pending.binds(allocation) {
                    return Err(Error::InvalidData);
                }
                state.meta.pending.remove(position);
                state.check_claim(
                    generation,
                    fence,
                    allocation.job,
                    &allocation.branch,
                    allocation.parts,
                )?;
                live_claim(lab, holder).map_err(|_| Error::InvalidData)?;
                state.register_snapshot(tx, &self.anchor, &snapshot)
            })?;
            self.check_directory()?;
            live_claim(lab, holder)
        })();
        if let Err(error) = custody {
            lab.revoke(holder)?;
            return Err(error);
        }
        Ok(holder)
    }

    fn transact<T>(
        &self,
        work: impl FnOnce(&mut dyn Tx, State) -> Result<T, Error>,
    ) -> super::Check<T> {
        self.check_directory()?;
        self.db
            .transact(|tx| {
                let state = State::load(tx, &self.anchor)?;
                work(tx, state)
            })
            .map_err(|_| "lease journal record or credentials do not match".into())
    }

    pub(in crate::integration::leases) fn register(
        &self,
        snapshot: &Snapshot,
    ) -> super::Check<Ticket> {
        self.transact(|tx, mut state| state.register_snapshot(tx, &self.anchor, snapshot))
    }

    fn lookup_claim(
        &self,
        generation: u64,
        claim: &Claim<'_>,
    ) -> super::Check<Option<ClaimRecord>> {
        self.find_claim(ClaimSearch::Exact(generation), claim)
    }

    /// Match exactly one historical allocation. The write deadline is irrelevant.
    fn find_claim(
        &self,
        search: ClaimSearch,
        claim: &Claim<'_>,
    ) -> super::Check<Option<ClaimRecord>> {
        let parts = requested_parts(claim);
        require(
            !matches!(search, ClaimSearch::Exact(0) | ClaimSearch::After(0))
                && claim.job != 0
                && claim.owner != 0
                && parts != 0
                && recorded_branch(claim.branch)
                && matches!(claim.base.len(), 40 | 64)
                && is_digest(claim.base, claim.base.len()),
            "invalid registered lease lookup",
        )?;
        self.transact(|_, state| {
            let related = |job, branch: &str| job == claim.job || branch == claim.branch;
            let matches = |epoch, job, branch: &str| {
                related(job, branch)
                    && match search {
                        ClaimSearch::Exact(value) => epoch == value,
                        ClaimSearch::All => true,
                        ClaimSearch::After(value) => epoch > value,
                    }
            };
            let exact = |job, owner, branch: &str, base: &str, mask| {
                job == claim.job
                    && owner == claim.owner
                    && branch == claim.branch
                    && base == claim.base
                    && mask == parts
            };
            if let ClaimSearch::After(start) = search {
                let mut anchors = state
                    .meta
                    .settled
                    .iter()
                    .filter(|row| row.generation == start && related(row.job, &row.branch));
                let anchor = anchors.next().ok_or(Error::InvalidData)?;
                if anchors.next().is_some()
                    || !exact(
                        anchor.job,
                        anchor.owner,
                        &anchor.branch,
                        &anchor.base,
                        anchor.parts,
                    )
                {
                    return Err(Error::InvalidData);
                }
            }
            let exact_generation = matches!(search, ClaimSearch::Exact(_));
            let no_registered_trees = state.rows.is_empty() && state.replacements.is_empty();
            let single_intent = state.meta.pending.len() == 1;
            let mut pending = state
                .meta
                .pending
                .into_iter()
                .filter(|a| matches(a.generation, a.job, &a.branch));
            let mut registered = state.rows.into_iter().filter(|row| {
                let a = &row.snapshot.allocation;
                matches(a.generation, a.job, &a.branch)
            });
            let mut settled = state
                .meta
                .settled
                .into_iter()
                .filter(|a| matches(a.generation, a.job, &a.branch));
            let closed = settled.next();
            let intent = pending.next();
            let row = registered.next();
            if pending.next().is_some()
                || registered.next().is_some()
                || settled.next().is_some()
                || (intent.is_some() && row.is_some())
                || (closed.is_some() && (!exact_generation || intent.is_some() || row.is_some()))
            {
                return Err(Error::InvalidData);
            }
            if let Some(closed) = closed {
                if !exact(
                    closed.job,
                    closed.owner,
                    &closed.branch,
                    &closed.base,
                    closed.parts,
                ) {
                    return Err(Error::InvalidData);
                }
                return Ok(Some(ClaimRecord::Settled(closed)));
            }
            if let Some(intent) = intent {
                if !exact(
                    intent.job,
                    intent.owner,
                    &intent.branch,
                    &intent.base,
                    intent.parts,
                ) {
                    return Err(Error::InvalidData);
                }
                // Preserve the original first-slot observation for launched and old intents.
                let allow_missing_admin =
                    no_registered_trees && (intent.prepared || (single_intent && intent.tree == 1));
                return Ok(Some(ClaimRecord::Pending {
                    intent,
                    allow_missing_admin,
                }));
            }
            if let Some(row) = row {
                let a = &row.snapshot.allocation;
                if !exact(a.job, a.owner, &a.branch, &a.base, a.parts)
                    || (!exact_generation
                        && state
                            .replacements
                            .get(&row.ticket.tree)
                            .is_some_and(replacement::Replacement::pending))
                {
                    return Err(Error::InvalidData);
                }
                return Ok(Some(ClaimRecord::Registered(Box::new(row))));
            }
            Ok(None)
        })
    }

    /// Locate the unique generation of an original claim after a lost response.
    pub(in crate::integration::leases) fn claim_generation(
        &self,
        claim: &Claim<'_>,
    ) -> super::Check<Option<u64>> {
        Ok(self
            .find_claim(ClaimSearch::All, claim)?
            .map(|record| match record {
                ClaimRecord::Pending { intent, .. } => intent.generation,
                ClaimRecord::Registered(row) => row.snapshot.allocation.generation,
                ClaimRecord::Settled(row) => row.generation,
            }))
    }

    /// Locate a unique later claim using the caller's exact settled original as the anchor.
    pub(in crate::integration::leases) fn claim_generation_after(
        &self,
        settled_generation: u64,
        claim: &Claim<'_>,
    ) -> super::Check<Option<u64>> {
        Ok(self
            .find_claim(ClaimSearch::After(settled_generation), claim)?
            .map(|record| match record {
                ClaimRecord::Pending { intent, .. } => intent.generation,
                ClaimRecord::Registered(row) => row.snapshot.allocation.generation,
                ClaimRecord::Settled(row) => row.generation,
            }))
    }

    /// Record that an original prepared claim never started from this cold-open journal.
    pub(in crate::integration::leases) fn settle_unstarted(
        &self,
        repo: &Repository,
        generation: u64,
        claim: &Claim<'_>,
    ) -> super::Check<bool> {
        require(
            root_id(repo.fixture_root())? == self.anchor.root,
            "lease journal fixture changed",
        )?;
        let cold = self
            .cold_prepared
            .as_ref()
            .ok_or("settlement requires a cold-open lease journal")?;
        let original = match self.lookup_claim(generation, claim)? {
            Some(ClaimRecord::Settled(_)) => return Ok(false),
            Some(ClaimRecord::Pending { intent, .. })
                if intent.prepared && cold.contains(&intent) =>
            {
                intent
            }
            _ => return Err("original claim is not a cold-open prepared intent".into()),
        };
        require(
            repo.oid(claim.branch)? == claim.base
                && self.claim_site(repo, generation, claim)? == Some(ReplacementSite::Absent)
                && repo.oid(claim.branch)? == claim.base,
            "prepared claim does not have an absent checkout at its original base",
        )?;
        self.transact(|tx, mut state| {
            if state.meta.settled.len() >= MAX_SETTLED {
                return Err(Error::InvalidData);
            }
            let index = state
                .meta
                .pending
                .iter()
                .position(|intent| intent == &original)
                .ok_or(Error::InvalidData)?;
            state.meta.settled.push(state.meta.pending.remove(index));
            save_meta(tx, &state.meta)?;
            Ok(true)
        })
    }

    /// Inspect whether an original pending claim is still before Git launch.
    pub(in crate::integration::leases) fn claim_prepared(
        &self,
        generation: u64,
        claim: &Claim<'_>,
    ) -> super::Check<Option<bool>> {
        Ok(match self.lookup_claim(generation, claim)? {
            Some(ClaimRecord::Pending { intent, .. }) => Some(intent.prepared),
            _ => None,
        })
    }

    pub(in crate::integration::leases) fn registered_ticket(
        &self,
        generation: u64,
        claim: &Claim<'_>,
    ) -> super::Check<Option<Ticket>> {
        match self.lookup_claim(generation, claim)? {
            Some(ClaimRecord::Pending { .. }) => {
                Err("lease journal record or credentials do not match".into())
            }
            Some(ClaimRecord::Registered(row)) => Ok(Some(row.ticket)),
            Some(ClaimRecord::Settled(_)) | None => Ok(None),
        }
    }

    pub(in crate::integration::leases) fn begin(
        &self,
        ticket: &Ticket,
        request: u64,
    ) -> super::Check<u64> {
        self.transact(|tx, mut state| {
            if request == 0
                || state.rows.iter().any(|row| {
                    row.ticket != *ticket
                        && row.intent.is_some_and(|intent| intent.request == request)
                })
            {
                return Err(Error::InvalidData);
            }
            let floor = state.meta.generation;
            let row = state.row(ticket)?;
            if let Some(intent) = row.intent {
                return if intent.request == request {
                    Ok(intent.generation)
                } else {
                    Err(Error::InvalidData)
                };
            }
            let generation = allocate_generation(floor).ok_or(Error::SequenceExhausted)?;
            row.intent = Some(Intent {
                request,
                generation,
            });
            save(tx, row)?;
            state.meta.generation = generation;
            save_meta(tx, &state.meta)?;
            Ok(generation)
        })
    }

    pub(in crate::integration::leases) fn review(
        &self,
        repo: &mut Repository,
        ticket: &Ticket,
        request: u64,
        stopped: &StopProof,
    ) -> super::Check<Outcome> {
        require(
            root_id(repo.fixture_root())? == self.anchor.root,
            "lease journal fixture changed",
        )?;
        let (row, intent) = self.transact(|_, state| {
            let row = state
                .rows
                .into_iter()
                .find(|row| row.ticket == *ticket)
                .ok_or(Error::InvalidData)?;
            let intent = row
                .intent
                .filter(|intent| intent.request == request)
                .ok_or(Error::InvalidData)?;
            if stopped.allocation != row.snapshot.allocation {
                return Err(Error::InvalidData);
            }
            Ok((row, intent))
        })?;
        if let Some(recorded) = row.finding {
            return Ok(Outcome::Replay { recorded });
        }
        let snapshot = row.snapshot;

        // No Git or external adapter is called within a ledger transaction.
        // This registry is new and empty. It never leaves this read-only review.
        let current = Lab {
            repo,
            leases: Leases {
                generation: intent.generation,
                next_fence: 0,
                stopped: true,
                rows: BTreeMap::new(),
            },
        };
        let finding = inspect(&current, &snapshot, stopped);
        self.transact(|tx, mut state| {
            let row = state.row(ticket)?;
            if row.intent != Some(intent) || row.snapshot != snapshot {
                return Err(Error::InvalidData);
            }
            if let Some(recorded) = row.finding {
                return Ok(Outcome::Replay { recorded });
            }
            row.finding = Some(finding);
            save(tx, row)?;
            Ok(Outcome::Recorded(finding))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Claim, Duration, Instant, Part};
    use super::super::{freeze, stopped};
    use super::*;
    use std::fs;

    #[test]
    fn lookup_checks_all_historical_claim_bindings_without_writing() {
        let branch = "refs/heads/main";
        let other = "refs/heads/independent";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        let (journal, anchor) = Journal::create(&repo).unwrap();
        let mut lab = Lab::new(&mut repo).unwrap();
        let claim = || Claim {
            job: 1,
            owner: 2,
            branch,
            base: &base,
            parts: [Part::Left].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let holder = journal.claim_new(&mut lab, claim()).unwrap();
        let generation = holder.generation;
        let snapshot = freeze(&lab, holder).unwrap();
        let ticket = make_ticket(&anchor, &snapshot).unwrap();
        let head = journal.db.head().unwrap();
        let listing = [
            "--no-optional-locks",
            "worktree",
            "list",
            "--porcelain",
            "-z",
        ];
        let registered = lab.repo.run(&listing).unwrap();
        assert_eq!(
            journal.registered_ticket(generation, &claim()).unwrap(),
            Some(ticket.clone())
        );
        let expired = Claim {
            until: Instant::now(),
            ..claim()
        };
        assert_eq!(
            journal.registered_ticket(generation, &expired).unwrap(),
            Some(ticket)
        );

        let absent = Claim {
            job: 3,
            branch: other,
            ..claim()
        };
        assert_eq!(
            journal.registered_ticket(generation, &absent).unwrap(),
            None
        );
        assert_eq!(
            journal.registered_ticket(generation + 1, &claim()).unwrap(),
            None
        );
        let wrong_base = if base == "a".repeat(base.len()) {
            "b"
        } else {
            "a"
        }
        .repeat(base.len());
        for wrong in [
            Claim {
                owner: 4,
                ..claim()
            },
            Claim {
                branch: other,
                ..claim()
            },
            Claim { job: 3, ..claim() },
            Claim {
                base: &wrong_base,
                ..claim()
            },
            Claim {
                parts: [Part::Right].into(),
                ..claim()
            },
            Claim {
                parts: [Part::Left, Part::Right].into(),
                ..claim()
            },
        ] {
            assert!(journal.registered_ticket(generation, &wrong).is_err());
        }

        let bad_input = "invalid registered lease lookup".to_owned();
        assert_eq!(
            journal.registered_ticket(0, &claim()),
            Err(bad_input.clone())
        );
        for invalid in [
            Claim { job: 0, ..claim() },
            Claim {
                owner: 0,
                ..claim()
            },
            Claim {
                branch: "refs/tags/main",
                ..claim()
            },
            Claim {
                base: "short",
                ..claim()
            },
            Claim {
                parts: BTreeSet::new(),
                ..claim()
            },
        ] {
            assert_eq!(
                journal.registered_ticket(generation, &invalid),
                Err(bad_input.clone())
            );
        }
        assert_eq!(journal.db.head().unwrap(), head);
        assert_eq!(lab.repo.run(&listing).unwrap(), registered);
    }

    #[test]
    fn lookup_cannot_pick_one_of_two_legacy_tickets_with_the_same_job_and_generation() {
        let branch = "refs/heads/main";
        let other = "refs/heads/legacy";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        repo.run(&["update-ref", other, &base, ""]).unwrap();
        let mut lab = Lab::new(&mut repo).unwrap();
        let claim = |branch, part| Claim {
            job: 1,
            owner: 2,
            branch,
            base: &base,
            parts: [part].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let first = lab.claim(claim(branch, Part::Left)).unwrap();
        let second = lab.claim(claim(other, Part::Right)).unwrap();
        let (journal, _) = Journal::create(lab.repo).unwrap();
        let ticket = journal.register(&freeze(&lab, first).unwrap()).unwrap();
        let exact = claim(branch, Part::Left);
        assert_eq!(
            journal.registered_ticket(first.generation, &exact).unwrap(),
            Some(ticket)
        );

        journal.register(&freeze(&lab, second).unwrap()).unwrap();
        let head = journal.db.head().unwrap();
        assert!(journal.registered_ticket(first.generation, &exact).is_err());
        assert_eq!(journal.db.head().unwrap(), head);
    }

    #[test]
    fn a_fresh_table_with_an_observed_generation_cannot_reissue_its_first_fence() {
        let branch = "refs/heads/main";
        let alternate = "refs/heads/independent";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        repo.run(&["update-ref", alternate, &base, ""]).unwrap();
        let (journal, anchor) = Journal::create(&repo).unwrap();
        let mut original = Lab::new(&mut repo).unwrap();
        let claim = |job, branch, part| Claim {
            job,
            owner: 2,
            branch,
            base: &base,
            parts: [part].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let old = journal
            .claim_new(&mut original, claim(1, branch, Part::Left))
            .unwrap();
        let watermark = journal.db.head().unwrap();
        drop(original);
        drop(journal);

        let mut current = Lab::new(&mut repo).unwrap();
        // Model a fresh process allocating its table before loading the journal's floor.
        current.leases.generation = old.generation;
        assert_eq!(current.leases.next_fence + 1, old.fence);
        let journal = Journal::open(current.repo, &anchor).unwrap();
        let listing = [
            "--no-optional-locks",
            "worktree",
            "list",
            "--porcelain",
            "-z",
        ];
        let registered = current.repo.run(&listing).unwrap();
        let next = current.repo.next_checkout_number().unwrap();
        let tree = current.repo.fixture_root().join(format!("tree-{next}"));
        assert!(
            journal
                .claim_new(&mut current, claim(3, alternate, Part::Right))
                .is_err()
        );
        assert!(current.leases.rows.is_empty());
        assert_eq!(current.leases.next_fence, 0);
        assert_eq!(current.repo.next_checkout_number().unwrap(), next);
        assert_eq!(current.repo.run(&listing).unwrap(), registered);
        assert!(!tree.try_exists().unwrap());
        assert_eq!(journal.db.head().unwrap(), watermark);
    }

    #[test]
    fn returned_claims_are_persisted_once_and_block_reclaim_after_reopen() {
        let branch = "refs/heads/main";
        let other = "refs/heads/independent";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        repo.run(&["update-ref", other, &base, ""]).unwrap();
        let (journal, anchor) = Journal::create(&repo).unwrap();
        let start = journal.db.head().unwrap();
        let mut lab = Lab::new(&mut repo).unwrap();
        let claim = |job, branch, part| Claim {
            job,
            owner: 2,
            branch,
            base: &base,
            parts: [part].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let first = journal
            .claim_new(&mut lab, claim(1, branch, Part::Left))
            .unwrap();
        let locked = journal.db.head().unwrap();
        assert_eq!(locked.revision, start.revision + 3);
        let snapshot = freeze(&lab, first).unwrap();
        assert_eq!(
            journal.register(&snapshot).unwrap(),
            make_ticket(&anchor, &snapshot).unwrap()
        );
        assert_eq!(journal.db.head().unwrap(), locked);

        let second = journal
            .claim_new(&mut lab, claim(3, other, Part::Right))
            .unwrap();
        assert_eq!(first.generation, second.generation);
        let committed = journal.db.head().unwrap();
        assert_eq!(committed.revision, locked.revision + 3);
        drop(lab);
        drop(journal);

        let journal = Journal::open(&repo, &anchor).unwrap();
        let mut current = Lab::new(&mut repo).unwrap();
        let next = current.repo.next_checkout_number().unwrap();
        assert!(
            journal
                .claim_new(&mut current, claim(1, branch, Part::Left))
                .is_err()
        );
        assert!(
            journal
                .claim_new(&mut current, claim(3, other, Part::Right))
                .is_err()
        );
        assert!(current.leases.rows.is_empty());
        assert_eq!(current.repo.next_checkout_number().unwrap(), next);
        assert_eq!(journal.db.head().unwrap(), committed);
    }

    #[test]
    fn a_legacy_first_snapshot_can_still_register_after_review_advances_generation() {
        let branch = "refs/heads/main";
        let other = "refs/heads/legacy";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        repo.run(&["update-ref", other, &base, ""]).unwrap();
        let mut old = Lab::new(&mut repo).unwrap();
        let claim = |job, branch, part| Claim {
            job,
            owner: 2,
            branch,
            base: &base,
            parts: [part].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let first = old.claim(claim(1, branch, Part::Left)).unwrap();
        let delayed = old.claim(claim(3, other, Part::Right)).unwrap();
        let first = freeze(&old, first).unwrap();
        let delayed = freeze(&old, delayed).unwrap();
        let (journal, anchor) = Journal::create(old.repo).unwrap();
        let first_ticket = journal.register(&first).unwrap();
        assert!(journal.begin(&first_ticket, 1).unwrap() > delayed.allocation.generation);
        let before = journal.db.head().unwrap();
        assert_eq!(
            journal.register(&delayed).unwrap(),
            make_ticket(&anchor, &delayed).unwrap()
        );
        assert_eq!(journal.db.head().unwrap().revision, before.revision + 1);
    }

    #[test]
    fn durable_intent_keeps_distinct_trees_and_has_only_one_conclusion() {
        let branch = "refs/heads/main";
        let other = "refs/heads/second";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        repo.run(&["update-ref", other, &base, ""]).unwrap();
        let mut old = Lab::new(&mut repo).unwrap();
        let claim = |job, owner, branch, part| Claim {
            job,
            owner,
            branch,
            base: &base,
            parts: [part].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let first = old.claim(claim(1, 2, branch, Part::Left)).unwrap();
        let second = old.claim(claim(3, 4, other, Part::Right)).unwrap();
        let f = freeze(&old, first).unwrap();
        let s = freeze(&old, second).unwrap();
        let (journal, anchor) = Journal::create(old.repo).unwrap();
        let first_ticket = journal.register(&f).unwrap();
        let second_ticket = journal.register(&s).unwrap();
        let registered = journal.db.head().unwrap();
        assert_eq!(journal.register(&f).unwrap(), first_ticket);
        let mut conflicting = f.clone();
        conflicting.allocation.parts = s.allocation.parts;
        assert!(journal.register(&conflicting).is_err());
        let mut missing = first_ticket.clone();
        missing.tree += 20;
        assert!(journal.begin(&missing, 7).is_err());
        assert_eq!(journal.db.head().unwrap(), registered);
        drop(journal);

        let journal = Journal::open(old.repo, &anchor).unwrap();
        let first_generation = journal.begin(&first_ticket, 7).unwrap();
        assert!(first_generation > first.generation);
        let intended = journal.db.head().unwrap();
        assert!(journal.begin(&second_ticket, 7).is_err());
        assert!(journal.begin(&first_ticket, 8).is_err());
        assert_eq!(journal.db.head().unwrap(), intended);
        drop(journal);

        let dirty = old.leases.rows[&first.fence].dir.join("left");
        let clean = old.leases.rows[&second.fence].dir.join("right");
        fs::write(&dirty, b"7\n").unwrap();
        old.leases.stopped = true;
        old.revoke(first).unwrap();
        old.revoke(second).unwrap();
        let first_stop = stopped(&old, first).unwrap();
        let second_stop = stopped(&old, second).unwrap();
        let mut bad_anchor = anchor.clone();
        bad_anchor.lineage[0] ^= 1;
        assert!(Journal::open(old.repo, &bad_anchor).is_err());
        let journal = Journal::open(old.repo, &anchor).unwrap();
        assert_eq!(journal.begin(&first_ticket, 7).unwrap(), first_generation);
        assert!(
            journal
                .review(old.repo, &first_ticket, 7, &second_stop)
                .is_err()
        );
        assert!(
            journal
                .review(old.repo, &second_ticket, 9, &second_stop)
                .is_err()
        );
        assert_eq!(journal.db.head().unwrap(), intended);
        let late_branch = "refs/heads/late";
        old.repo
            .run(&["update-ref", late_branch, &base, ""])
            .unwrap();
        let late_snapshot = {
            let mut late = Lab::new(old.repo).unwrap();
            let holder = journal
                .claim_new(&mut late, claim(5, 6, late_branch, Part::Left))
                .unwrap();
            freeze(&late, holder).unwrap()
        };
        let second_generation = journal.begin(&second_ticket, 9).unwrap();
        assert!(late_snapshot.allocation.generation > first_generation);
        assert!(second_generation > late_snapshot.allocation.generation);
        journal.register(&late_snapshot).unwrap();

        assert_eq!(
            journal
                .review(old.repo, &first_ticket, 7, &first_stop)
                .unwrap(),
            Outcome::Recorded(Finding::Retain)
        );
        let before_second = journal.db.head().unwrap();
        // The response is lost after the result is committed.
        let _ = journal
            .review(old.repo, &second_ticket, 9, &second_stop)
            .unwrap();
        let done = journal.db.head().unwrap();
        assert_eq!(done.revision, before_second.revision + 1);
        drop(journal);

        fs::write(&clean, b"8\n").unwrap();
        let journal = Journal::open(old.repo, &anchor).unwrap();
        assert_eq!(
            journal
                .review(old.repo, &second_ticket, 9, &second_stop)
                .unwrap(),
            Outcome::Replay {
                recorded: Finding::CleanStopped,
            }
        );
        assert_eq!(
            journal
                .review(old.repo, &first_ticket, 7, &first_stop)
                .unwrap(),
            Outcome::Replay {
                recorded: Finding::Retain,
            }
        );
        assert_eq!(journal.db.head().unwrap(), done);
        assert_eq!(fs::read(dirty).unwrap(), b"7\n");
        assert_eq!(fs::read(clean).unwrap(), b"8\n");
        let mut new = Lab::new(old.repo).unwrap();
        assert_eq!(inspect(&new, &s, &second_stop), Finding::Retain);
        assert!(new.leases.held(first).is_err());
    }

    #[test]
    fn pending_checkout_blocks_overlaps_and_allows_an_independent_new_generation() {
        let branch = "refs/heads/main";
        let other = "refs/heads/independent";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        repo.run(&["update-ref", other, &base, ""]).unwrap();
        let (journal, anchor) = Journal::create(&repo).unwrap();
        let mut lab = Lab::new(&mut repo).unwrap();
        let claim = |job, branch, part| Claim {
            job,
            owner: 2,
            branch,
            base: &base,
            parts: [part].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let generation = lab.leases.generation;
        let intent = Pending::new(1, generation, 1, &claim(1, branch, Part::Left));
        let legacy = encode(&intent).unwrap();
        assert!(
            serde_json::from_slice::<serde_json::Value>(&legacy)
                .unwrap()
                .get("prepared")
                .is_none()
        );
        assert_eq!(decode::<Pending>(&legacy).unwrap(), intent);
        journal
            .transact(|tx, mut state| {
                state.meta.generation = generation;
                state.meta.pending.push(intent.clone());
                tx.put("office", META, encode(&state.meta)?)
            })
            .unwrap();
        let reserved = journal.db.head().unwrap();
        let list = ["worktree", "list", "--porcelain"];
        let original = lab.repo.run(&list).unwrap();
        let lookup = claim(1, branch, Part::Left);
        assert!(journal.registered_ticket(generation, &lookup).is_err());
        let worktrees = lab.repo.fixture_root().join("source/.git/worktrees");
        assert!(!worktrees.exists());
        assert_eq!(
            journal.claim_site(lab.repo, generation, &lookup).unwrap(),
            Some(ReplacementSite::Absent)
        );
        assert!(
            journal
                .claim_new(&mut lab, claim(2, other, Part::Right))
                .is_err()
        );
        assert_eq!(journal.db.head().unwrap(), reserved);
        drop(lab);
        drop(journal);

        let journal = Journal::open(&repo, &anchor).unwrap();
        let mut lab = Lab::new(&mut repo).unwrap();
        for candidate in [
            claim(1, other, Part::Right),
            claim(2, branch, Part::Right),
            claim(2, other, Part::Left),
        ] {
            assert!(journal.claim_new(&mut lab, candidate).is_err());
        }
        assert_eq!(lab.repo.run(&list).unwrap(), original);
        assert_eq!(journal.db.head().unwrap(), reserved);
        assert!(lab.leases.rows.is_empty());
        let next = journal
            .claim_new(&mut lab, claim(2, other, Part::Right))
            .unwrap();
        assert_eq!(
            lab.leases.rows[&next.fence].dir,
            lab.repo.fixture_root().join("tree-2")
        );
        assert_eq!(journal.db.head().unwrap().revision, reserved.revision + 3);
        assert_eq!(
            journal.claim_prepared(generation, &lookup).unwrap(),
            Some(false)
        );
        assert_eq!(
            journal
                .claim_prepared(next.generation, &claim(2, other, Part::Right))
                .unwrap(),
            None
        );
        assert!(journal.registered_ticket(generation, &lookup).is_err());
        let after_claim = journal.db.head().unwrap();
        let displaced = worktrees.with_file_name("retained-worktrees");
        fs::rename(&worktrees, &displaced).unwrap();
        let pending_site = journal.claim_site(lab.repo, generation, &lookup);
        let registered_site =
            journal.claim_site(lab.repo, next.generation, &claim(2, other, Part::Right));
        fs::rename(&displaced, &worktrees).unwrap();
        assert_eq!(pending_site.unwrap(), Some(ReplacementSite::Retain));
        assert_eq!(registered_site.unwrap(), Some(ReplacementSite::Retain));
        assert_eq!(journal.db.head().unwrap(), after_claim);
        assert!(
            journal
                .transact(|_, state| Ok(state.meta.pending == vec![intent]))
                .unwrap()
        );
    }

    #[test]
    fn pending_checkout_load_rejects_duplicate_and_invalid_intents() {
        let branch = "refs/heads/main";
        let repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        let (journal, anchor) = Journal::create(&repo).unwrap();
        let before = journal.db.head().unwrap();
        let intent = Pending::new(
            1,
            1,
            1,
            &Claim {
                job: 1,
                owner: 2,
                branch,
                base: &base,
                parts: [Part::Left].into(),
                until: Instant::now() + Duration::from_secs(120),
            },
        );
        for invalid in [
            vec![intent.clone(), intent.clone()],
            vec![Pending {
                owner: 0,
                ..intent.clone()
            }],
            vec![Pending {
                generation: 2,
                ..intent.clone()
            }],
            vec![
                intent.clone(),
                Pending {
                    tree: 2,
                    job: 2,
                    branch: "refs/heads/disjoint".into(),
                    parts: 2,
                    ..intent.clone()
                },
            ],
        ] {
            let result: Result<(), Error> = journal.db.transact(|tx| {
                let mut state = State::load(tx, &anchor)?;
                state.meta.generation = 1;
                state.meta.pending = invalid;
                save_meta(tx, &state.meta)?;
                assert!(State::load(tx, &anchor).is_err());
                Err(Error::InvalidData)
            });
            assert!(result.is_err());
            assert_eq!(journal.db.head().unwrap(), before);
        }
    }

    fn seed_settlement(journal: &Journal, generation: u64, claim: &Claim<'_>, prepared: bool) {
        let mut intent = Pending::new(1, generation, 1, claim);
        intent.prepared = prepared;
        journal
            .transact(|tx, mut state| {
                state.meta.generation = generation;
                state.meta.pending.push(intent);
                save_meta(tx, &state.meta)
            })
            .unwrap();
    }

    #[test]
    fn settlement_requires_cold_prepared_evidence_and_rejects_late_registration() {
        let branch = "refs/heads/main";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        let claim = || Claim {
            job: 1,
            owner: 2,
            branch,
            base: &base,
            parts: [Part::Left].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let mut lab = Lab::new(&mut repo).unwrap();
        let generation = lab.leases.generation;
        let (journal, anchor) = Journal::create(lab.repo).unwrap();
        seed_settlement(&journal, generation, &claim(), false);
        drop(journal);
        let journal = Journal::open(lab.repo, &anchor).unwrap();
        let before = journal.db.head().unwrap();
        assert_eq!(
            journal.claim_prepared(generation, &claim()).unwrap(),
            Some(false)
        );
        assert!(
            journal
                .settle_unstarted(lab.repo, generation, &claim())
                .is_err()
        );
        assert_eq!(journal.db.head().unwrap(), before);

        // Emulate a newly prepared intent in the test fixture's own ledger.
        journal
            .transact(|tx, mut state| {
                state.meta.pending[0].prepared = true;
                save_meta(tx, &state.meta)
            })
            .unwrap();
        let prepared = journal.db.head().unwrap();
        assert!(
            journal
                .settle_unstarted(lab.repo, generation, &claim())
                .is_err()
        );
        assert_eq!(journal.db.head().unwrap(), prepared);
        drop(journal);
        let journal = Journal::open(lab.repo, &anchor).unwrap();
        let tree = lab.repo.oid(&format!("{base}^{{tree}}")).unwrap();
        let drift = lab
            .repo
            .run(&[
                "commit-tree",
                &tree,
                "-p",
                &base,
                "-m",
                "fixture branch drift",
            ])
            .unwrap();
        lab.repo
            .run(&["update-ref", branch, &drift, &base])
            .unwrap();
        assert!(
            journal
                .settle_unstarted(lab.repo, generation, &claim())
                .is_err()
        );
        assert_eq!(journal.db.head().unwrap(), prepared);
        lab.repo
            .run(&["update-ref", branch, &base, &drift])
            .unwrap();

        assert!(
            journal
                .settle_unstarted(lab.repo, generation, &claim())
                .unwrap()
        );
        let settled = journal.db.head().unwrap();
        assert_eq!(settled.revision, prepared.revision + 1);
        let late = lab.claim_checked(claim(), Some(1)).unwrap();
        let snapshot = freeze(&lab, late).unwrap();
        assert!(journal.register(&snapshot).is_err());
        assert!(
            !journal
                .settle_unstarted(lab.repo, generation, &claim())
                .unwrap()
        );
        assert_eq!(journal.db.head().unwrap(), settled);
    }

    #[test]
    fn settlement_bound_retains_history_and_highest_generation_on_reopen() {
        let branch = "refs/heads/main";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        let claim = || Claim {
            job: 1,
            owner: 2,
            branch,
            base: &base,
            parts: [Part::Left].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let (journal, anchor) = Journal::create(&repo).unwrap();
        drop(journal);
        let mut originals = Vec::new();
        for _ in 0..=MAX_SETTLED {
            let lab = Lab::new(&mut repo).unwrap();
            let generation = lab.leases.generation;
            let journal = Journal::open(lab.repo, &anchor).unwrap();
            seed_settlement(&journal, generation, &claim(), true);
            drop(journal);
            let journal = Journal::open(lab.repo, &anchor).unwrap();
            let before = journal.db.head().unwrap();
            if originals.len() == MAX_SETTLED {
                assert!(
                    journal
                        .settle_unstarted(lab.repo, generation, &claim())
                        .is_err()
                );
                assert_eq!(journal.db.head().unwrap(), before);
                assert_eq!(
                    journal.claim_prepared(generation, &claim()).unwrap(),
                    Some(true)
                );
                journal
                    .transact(|_, state| {
                        let closed: Vec<_> = state
                            .meta
                            .settled
                            .iter()
                            .map(|row| row.generation)
                            .collect();
                        assert_eq!(closed, originals);
                        Ok(())
                    })
                    .unwrap();
                let bad_highest: Result<(), Error> = journal.db.transact(|tx| {
                    let mut state = State::load(tx, &anchor).unwrap();
                    state.meta.generation += 1;
                    save_meta(tx, &state.meta).unwrap();
                    assert!(matches!(State::load(tx, &anchor), Err(Error::InvalidData)));
                    Err(Error::InvalidData)
                });
                assert!(matches!(bad_highest, Err(Error::InvalidData)));
                journal
                    .transact(|tx, mut state| {
                        state.meta.pending[0]
                            .branch
                            .push_str(&"x".repeat(MAX_RECORD_BYTES));
                        assert!(matches!(
                            save_meta(tx, &state.meta),
                            Err(Error::InvalidData)
                        ));
                        Ok(())
                    })
                    .unwrap();
                assert_eq!(journal.db.head().unwrap(), before);
            } else {
                assert!(
                    journal
                        .settle_unstarted(lab.repo, generation, &claim())
                        .unwrap()
                );
                originals.push(generation);
                drop(journal);
                let reopened = Journal::open(lab.repo, &anchor).unwrap();
                let receipt = reopened.db.head().unwrap();
                assert!(
                    !reopened
                        .settle_unstarted(lab.repo, generation, &claim())
                        .unwrap()
                );
                assert_eq!(reopened.db.head().unwrap(), receipt);
                reopened
                    .transact(|_, state| {
                        assert_eq!(state.meta.generation, generation);
                        Ok(())
                    })
                    .unwrap();
            }
        }
    }

    #[test]
    fn two_prepared_slots_without_git_administration_can_close_in_either_order() {
        let branch = "refs/heads/main";
        let other = "refs/heads/prepared-right";
        for order in [[0, 1], [1, 0]] {
            let mut repo = Repository::new(branch).unwrap();
            let base = repo.oid(branch).unwrap();
            repo.run(&["update-ref", other, &base, ""]).unwrap();
            let claim = |index| Claim {
                job: index as u64 + 1,
                owner: 2,
                branch: if index == 0 { branch } else { other },
                base: &base,
                parts: [if index == 0 { Part::Left } else { Part::Right }].into(),
                until: Instant::now() + Duration::from_secs(120),
            };
            let generations = [
                Lab::new(&mut repo).unwrap().leases.generation,
                Lab::new(&mut repo).unwrap().leases.generation,
            ];
            let (journal, anchor) = Journal::create(&repo).unwrap();
            journal
                .transact(|tx, mut state| {
                    state.meta.generation = generations[1];
                    for (index, generation) in generations.into_iter().enumerate() {
                        let mut intent = Pending::new(index + 1, generation, 1, &claim(index));
                        intent.prepared = true;
                        state.meta.pending.push(intent);
                    }
                    save_meta(tx, &state.meta)
                })
                .unwrap();
            drop(journal);

            let root = repo.fixture_root().to_path_buf();
            let admin = root.join("source/.git/worktrees");
            assert!(!admin.exists());
            let journal = Journal::open(&repo, &anchor).unwrap();
            let before = journal.db.head().unwrap();
            let [first, second] = order;
            for index in order {
                assert_eq!(
                    journal
                        .claim_site(&repo, generations[index], &claim(index))
                        .unwrap(),
                    Some(ReplacementSite::Absent)
                );
            }

            let obstruction = root.join(format!("tree-{}", first + 1));
            fs::create_dir(&obstruction).unwrap();
            assert_eq!(
                journal
                    .claim_site(&repo, generations[first], &claim(first))
                    .unwrap(),
                Some(ReplacementSite::Retain)
            );
            assert!(
                journal
                    .settle_unstarted(&repo, generations[first], &claim(first))
                    .is_err()
            );
            assert!(fs::read_dir(&obstruction).unwrap().next().is_none());
            assert_eq!(journal.db.head().unwrap(), before);
            fs::remove_dir(&obstruction).unwrap();

            assert!(
                journal
                    .settle_unstarted(&repo, generations[first], &claim(first))
                    .unwrap()
            );
            assert_eq!(
                journal
                    .claim_site(&repo, generations[second], &claim(second))
                    .unwrap(),
                Some(ReplacementSite::Absent)
            );
            assert_eq!(
                journal
                    .claim_prepared(generations[second], &claim(second))
                    .unwrap(),
                Some(true)
            );
            assert!(!admin.exists());
            assert!(
                journal
                    .settle_unstarted(&repo, generations[second], &claim(second))
                    .unwrap()
            );
            assert_eq!(journal.db.head().unwrap().revision, before.revision + 2);
            drop(journal);

            let journal = Journal::open(&repo, &anchor).unwrap();
            let mut lab = Lab::new(&mut repo).unwrap();
            for index in order {
                assert!(
                    !journal
                        .settle_unstarted(lab.repo, generations[index], &claim(index))
                        .unwrap()
                );
                let fresh = journal.claim_new(&mut lab, claim(index)).unwrap();
                assert!(fresh.generation > generations[index]);
                assert_eq!(
                    journal
                        .claim_site(lab.repo, generations[index], &claim(index))
                        .unwrap(),
                    None
                );
            }
        }
    }

    #[test]
    fn successor_lookup_requires_exact_settlement_and_never_selects_the_highest_match() {
        let branch = "refs/heads/main";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        let claim = || Claim {
            job: 1,
            owner: 2,
            branch,
            base: &base,
            parts: [Part::Left].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let (journal, anchor) = Journal::create(&repo).unwrap();
        let first = Lab::new(&mut repo).unwrap().leases.generation;
        seed_settlement(&journal, first, &claim(), true);
        assert!(journal.claim_generation_after(first, &claim()).is_err());
        drop(journal);

        let journal = Journal::open(&repo, &anchor).unwrap();
        assert!(journal.settle_unstarted(&repo, first, &claim()).unwrap());
        let settled = journal.db.head().unwrap();
        assert_eq!(
            journal.claim_generation_after(first, &claim()).unwrap(),
            None
        );
        assert!(journal.claim_generation_after(0, &claim()).is_err());
        let mut wrong = claim();
        wrong.owner += 1;
        assert!(journal.claim_generation_after(first, &wrong).is_err());
        assert_eq!(journal.db.head().unwrap(), settled);

        let second = Lab::new(&mut repo).unwrap().leases.generation;
        seed_settlement(&journal, second, &claim(), true);
        let pending = journal.db.head().unwrap();
        assert_eq!(
            journal.claim_generation_after(first, &claim()).unwrap(),
            Some(second)
        );
        assert!(journal.claim_generation(&claim()).is_err());
        assert!(journal.claim_generation_after(second, &claim()).is_err());
        assert_eq!(journal.db.head().unwrap(), pending);
        drop(journal);

        let journal = Journal::open(&repo, &anchor).unwrap();
        assert!(journal.settle_unstarted(&repo, second, &claim()).unwrap());
        assert_eq!(
            journal.claim_generation_after(second, &claim()).unwrap(),
            None
        );
        assert!(journal.claim_generation_after(first, &claim()).is_err());
        let third = Lab::new(&mut repo).unwrap().leases.generation;
        seed_settlement(&journal, third, &claim(), true);
        let pending = journal.db.head().unwrap();
        assert!(journal.claim_generation_after(first, &claim()).is_err());
        assert_eq!(
            journal.claim_generation_after(second, &claim()).unwrap(),
            Some(third)
        );
        assert_eq!(journal.claim_prepared(third, &claim()).unwrap(), Some(true));
        assert_eq!(journal.db.head().unwrap(), pending);
    }
}

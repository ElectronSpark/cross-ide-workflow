//! Ordinary allocation intents that survive interrupted checkout.
use super::super::Allocation;
use super::*;

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending {
    pub(super) tree: usize,
    pub(super) job: u64,
    pub(super) branch: String,
    pub(super) generation: u64,
    pub(super) owner: u64,
    pub(super) base: String,
    pub(super) parts: u8,
    pub(super) fence: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) prepared: bool,
}

impl Pending {
    pub(super) fn new(tree: usize, generation: u64, fence: u64, claim: &Claim<'_>) -> Self {
        Self {
            tree,
            job: claim.job,
            branch: claim.branch.into(),
            generation,
            owner: claim.owner,
            base: claim.base.into(),
            parts: requested_parts(claim),
            fence,
            prepared: false,
        }
    }

    pub(super) fn valid(&self) -> bool {
        self.tree > 0
            && ![self.job, self.generation, self.owner, self.fence].contains(&0)
            && (1..=3).contains(&self.parts)
            && recorded_branch(&self.branch)
            && matches!(self.base.len(), 40 | 64)
            && is_digest(&self.base, self.base.len())
    }

    pub(super) fn overlaps(&self, job: u64, branch: &str, parts: u8) -> bool {
        self.job == job || self.branch == branch || self.parts & parts != 0
    }

    pub(super) fn binds(&self, allocation: &Allocation) -> bool {
        self.tree == allocation.tree
            && self.job == allocation.job
            && self.branch == allocation.branch
            && self.generation == allocation.generation
            && self.owner == allocation.owner
            && self.base == allocation.base
            && self.parts == allocation.parts
            && self.fence == allocation.fence
    }
}

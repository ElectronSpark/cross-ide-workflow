//! Persistent authorization generations. The Web process alone retains key hashes.
use super::*;

const KEY: &str = "seat_registry";
type Registry = BTreeMap<u64, Seat>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Seat {
    identity: u64,
    credential: u64,
    epoch: String,
    writable: bool,
}

fn load(tx: &dyn Tx) -> Result<Registry, Error> {
    let Some(bytes) = tx.get("office", KEY)? else {
        return Ok(Registry::new());
    };
    let registry: Registry = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidData)?;
    if registry.iter().any(|(actor, seat)| {
        !(2..=1_000_000).contains(actor)
            || *actor == antigravity::ACTOR
            || seat.identity == 0
            || seat.credential == 0
            || seat.epoch.is_empty()
    }) {
        return Err(Error::InvalidData);
    }
    Ok(registry)
}

fn save(tx: &mut dyn Tx, registry: &Registry) -> Result<(), Error> {
    tx.put(
        "office",
        KEY,
        serde_json::to_vec(registry).map_err(|_| Error::InvalidData)?,
    )
}

pub(super) fn update(
    tx: &mut dyn Tx,
    cmd: &SeatChange,
    epoch: &str,
    replacing: bool,
) -> Result<(), Error> {
    let actor = cmd.actor;
    let mut team = Team::load(tx)?;
    let mut registry = load(tx)?;
    if team.inbox.groups(actor).is_none() && !registry.contains_key(&actor) {
        // A temporary key alone cannot qualify its holder for a repair.
        return Ok(());
    }
    let mut s = Office::get(tx)?;
    let reason = match cmd.op.as_str() {
        "issue" if replacing || registry.contains_key(&actor) => "岗位换证",
        "issue" => "岗位发证",
        "observe" => "改为只读",
        "revoke" => "撤销凭据",
        _ => return Err(Error::InvalidData),
    };
    let at = now();
    let invalidate = replacing
        || registry.contains_key(&actor)
        || cmd.op != "issue"
        || team.decisions.has_unsigned_evidence(actor, at);
    let lost = invalidate && team.decisions.lose_role(actor, at);
    let withdrawn = resource_center::withdraw_reviewer(tx, actor, reason)?;
    if cmd.op != "issue" && !registry.contains_key(&actor) && !lost && !withdrawn {
        // Summary-only access has no authority to transfer or withdraw.
        return Ok(());
    }
    if lost {
        team.save(tx)?;
    }
    let seat = registry.entry(actor).or_insert_with(|| Seat {
        identity: 1,
        credential: 0,
        epoch: String::new(),
        writable: false,
    });
    seat.credential = seat
        .credential
        .checked_add(1)
        .ok_or(Error::SequenceExhausted)?;
    seat.epoch = epoch.into();
    seat.writable = cmd.op == "issue" && team.inbox.active(actor);
    s.log(format!(
        "协作 · 岗位 {actor} · {reason} · 凭据代次 {}",
        seat.credential
    ));
    save(tx, &registry)?;
    s.put(tx)
}

pub(super) fn membership_loss(tx: &mut dyn Tx, actor: u64, reason: &str) -> Result<(), Error> {
    let mut registry = load(tx)?;
    if let Some(seat) = registry.get_mut(&actor) {
        seat.identity = seat
            .identity
            .checked_add(1)
            .ok_or(Error::SequenceExhausted)?;
        seat.writable = false;
        save(tx, &registry)?;
    }
    resource_center::withdraw_reviewer(tx, actor, reason)?;
    Ok(())
}

fn eligible_reviewer(
    active: bool,
    issued: Option<(u64, u64, u64)>,
    current: Option<(u64, u64, u64)>,
) -> bool {
    active
        && matches!(
            (issued, current),
            (Some((role, identity, credential)), Some(ticket))
                if role != 0
                    && identity != 0
                    && credential != 0
                    && (role, identity, credential) == ticket
        )
}

pub(in crate::bootstrap) struct Reviewer {
    active: bool,
    current: Option<(u64, u64, u64)>,
}

impl Reviewer {
    fn new(inbox: &Inbox, registry: &Registry, actor: u64, epoch: &str) -> Self {
        let current = registry
            .get(&actor)
            .filter(|seat| seat.writable && seat.epoch == epoch)
            .map(|seat| (actor, seat.identity, seat.credential));
        Self {
            active: inbox.active(actor),
            current,
        }
    }
    pub fn matches(&self, issued: Option<(u64, u64, u64)>) -> bool {
        eligible_reviewer(self.active, issued, self.current)
    }
    pub fn binding(&self) -> Option<(u64, u64, u64)> {
        self.current.filter(|_| self.matches(self.current))
    }
}

pub(in crate::bootstrap) fn reviewer(
    tx: &dyn Tx,
    actor: u64,
    epoch: &str,
) -> Result<Reviewer, Error> {
    Ok(Reviewer::new(
        &Team::load(tx)?.inbox,
        &load(tx)?,
        actor,
        epoch,
    ))
}

pub(super) fn available(tx: &dyn Tx, inbox: &Inbox, epoch: &str) -> Result<Vec<u64>, Error> {
    let registry = load(tx)?;
    Ok(registry
        .keys()
        .copied()
        .filter(|&id| {
            Reviewer::new(inbox, &registry, id, epoch)
                .binding()
                .is_some()
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_assignment_requires_all_three_identifiers() {
        let valid = Some((4, 2, 3));
        assert!(eligible_reviewer(true, valid, valid));
        assert!(!eligible_reviewer(false, valid, valid));
        for stale in [None, Some((5, 2, 3)), Some((4, 3, 3)), Some((4, 2, 4))] {
            assert!(!eligible_reviewer(true, stale, valid));
            assert!(!eligible_reviewer(true, valid, stale));
        }
        for missing in [None, Some((0, 2, 3)), Some((4, 0, 3)), Some((4, 2, 0))] {
            assert!(!eligible_reviewer(true, missing, missing));
        }
    }
}

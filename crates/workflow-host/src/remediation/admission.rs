//! Isolated S6a admission for the fixed style fixture. Rollback requires its own one-off grant.
use super::{Action, BAD, BRANCH, Check, FILE, GOOD, Operation, digest, require};
use sha2::{Digest, Sha256};
use workflow_application::{
    maintenance as m,
    resources::{Arbiter, Mode as PoolMode, Ticket},
};

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Repair,
    Autonomous,
}

pub(super) struct Grant {
    op: Operation,
    issued: u64,
    until: u64,
    style_limit: Option<u64>,
}

impl Grant {
    pub fn once(op: &Operation, issued: u64, until: u64) -> Self {
        Self {
            op: op.clone(),
            issued,
            until,
            style_limit: None,
        }
    }

    pub fn style(op: &Operation, issued: u64, until: u64) -> Self {
        Self {
            style_limit: Some(100),
            ..Self::once(op, issued, until)
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Snapshot {
    now: u64,
    stopped: bool,
}
impl Snapshot {
    pub fn at(now: u64) -> Self {
        Self {
            now,
            stopped: false,
        }
    }
    pub fn stopped(now: u64) -> Self {
        Self { now, stopped: true }
    }
    pub fn using(self, mode: Mode, grant: Option<&Grant>) -> Admission<'_> {
        Admission {
            at: self,
            mode,
            grant,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Admission<'a> {
    at: Snapshot,
    mode: Mode,
    grant: Option<&'a Grant>,
}

impl Admission<'_> {
    pub fn scope(self, op: &Operation) -> Check<()> {
        let grant = self.grant.ok_or("approval required")?;
        require(
            grant.op == *op && grant.issued < grant.until && grant.issued <= self.at.now,
            "approval required",
        )?;
        if let Some(limit) = grant.style_limit {
            require(
                matches!(self.mode, Mode::Autonomous)
                    && op.action == Action::Merge
                    && op.branch == BRANCH
                    && op.path == FILE
                    && op.content == digest(GOOD)
                    && (BAD.len() + GOOD.len()) as u64 <= limit,
                "approval required",
            )?;
        }
        Ok(())
    }

    pub fn prepare(self, op: &Operation) -> Check<Option<Automatic>> {
        self.scope(op)?;
        let grant = self.grant.ok_or("approval required")?;
        let Some(limit) = grant.style_limit else {
            require(!self.at.stopped, "stopped")?;
            require(self.at.now < grant.until, "approval expired")?;
            return Ok(None);
        };
        // The only automatic scope in this fixture is the accepted wrap change on one branch.
        // Reconstruct its queued snapshot at issuance and test it against the actual decision time.
        let id = u64::from(op.id);
        let scope = m::Scope {
            project: 1,
            object: 1,
            baseline: id,
            environment: Sha256::digest(&op.environment).into(),
            plan: Sha256::digest(&op.plan).into(),
        };
        let approval = m::Approval {
            target: 1,
            file: 1,
            max_bytes: limit,
            rollback: Sha256::digest(BAD).into(),
        };
        let change = m::Change {
            target: approval.target,
            file: approval.file,
            bytes: (BAD.len() + GOOD.len()) as u64,
            rollback: approval.rollback,
            candidate: Sha256::digest(serde_json::to_vec(op).map_err(|_| "invalid operation")?)
                .into(),
            matrix: scope.plan,
            wrapping_only: true,
            independently_verified: true,
            accepted: true,
        };
        let policy = m::Grant {
            scope,
            rule: 1,
            requested: m::Mode::Manage,
            expires: grant.until,
            read: true,
            isolated: true,
            patch: true,
            merge: Some(approval),
        };
        let mut arbiter = Arbiter::default();
        arbiter.pool("merge", &[], 1, PoolMode::Logical)?;
        let mut control = m::Control::new(arbiter, m::Authority::new(vec![policy]), 1, 2, 9)?;
        let ticket = control.reserve_merge(id, scope, policy.rule, change, grant.issued)?;
        control.enqueue(
            id,
            ticket,
            scope,
            policy.rule,
            m::Action::Merge(change),
            grant.issued,
        )?;
        if self.at.stopped {
            control.stop(true)?;
        }
        let prepared = control.prepare(id, self.at.now);
        if self.at.stopped || self.at.now >= grant.until {
            require(
                prepared.is_err() && control.status(id) == Some(m::Outcome::Queued),
                "invalid intent advanced",
            )?;
            return Err(if self.at.stopped {
                "stopped"
            } else {
                "approval expired"
            }
            .into());
        }
        require(
            prepared? && control.status(id) == Some(m::Outcome::Pending),
            "missing pending intent",
        )?;
        Ok(Some(Automatic { control, ticket }))
    }
}

#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
pub(super) struct Automatic {
    control: m::Control,
    ticket: Ticket,
}

impl Automatic {
    // Used only by the separate drill target that imports this private module.
    #[cfg(test)]
    #[allow(dead_code)]
    pub(super) fn reservation(&mut self) -> (&mut m::Control, Ticket) {
        (&mut self.control, self.ticket)
    }

    pub fn reconcile(&mut self, op: &Operation) -> Check<()> {
        let id = u64::from(op.id);
        let record = serde_json::to_vec(op).map_err(|_| "invalid operation")?;
        require(
            self.control.reconcile(id, Sha256::digest(record).into())?,
            "duplicate merge receipt",
        )?;
        self.control.confirm_release(id, self.ticket)
    }
}

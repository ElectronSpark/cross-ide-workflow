//! A simulated publisher and a separate caller-side pending receipt.
use super::{Action, Approval, Check, Operation, blocked, require};

pub(super) struct Endpoint {
    history: Vec<Operation>,
    pending: Option<Operation>,
    deployed: String,
}

impl Endpoint {
    pub(super) fn new(baseline: &str) -> Self {
        Self {
            history: Vec::new(),
            pending: None,
            deployed: baseline.into(),
        }
    }

    fn destination(op: &Operation) -> &str {
        if op.action == Action::Rollback {
            &op.before
        } else {
            &op.after
        }
    }

    fn send(
        &mut self,
        merged: &Operation,
        request: &Operation,
        grant: Option<&Approval>,
    ) -> Check<()> {
        require(self.pending.is_none(), "reconcile first")?;
        request.authorize(merged.goal, grant)?;
        require(
            !self.history.iter().any(|op| op.id == request.id),
            "already issued",
        )?;
        let expected = match (self.history.last(), request.action) {
            (None, Action::Publish) if merged.action == Action::Merge => merged,
            (Some(last), Action::Rollback) if last.action == Action::Publish => last,
            _ => return Err("invalid release transition".into()),
        };
        require(
            request.goal == expected.goal
                && request.tree == expected.tree
                && request.before == expected.before
                && request.after == expected.after,
            "release target changed",
        )?;
        let from = if request.action == Action::Rollback {
            &request.after
        } else {
            &request.before
        };
        require(&self.deployed == from, "deployment drift")?;
        self.pending = Some(request.clone());
        self.deployed = Self::destination(request).into();
        self.history.push(request.clone());
        Ok(())
    }

    fn reconcile(&mut self, id: u32) -> Check<()> {
        let expected = self.pending.as_ref().ok_or("nothing pending")?;
        require(
            expected.id == id
                && self.history.last() == Some(expected)
                && Self::destination(expected) == self.deployed,
            "wrong receipt",
        )?;
        self.pending = None;
        Ok(())
    }

    pub(super) fn counts(&self) -> (usize, usize) {
        let count = |action| self.history.iter().filter(|op| op.action == action).count();
        (count(Action::Publish), count(Action::Rollback))
    }

    pub(super) fn exercise(&mut self, merged: &Operation) -> Check<()> {
        let publish = Operation {
            id: 6,
            action: Action::Publish,
            ..merged.clone()
        };
        let rollback = Operation {
            id: 7,
            action: Action::Rollback,
            ..publish.clone()
        };
        let consent = Approval(publish.clone());
        let restore = Approval(rollback.clone());
        blocked(self.send(merged, &publish, None), "approval required")?;
        let stale = Operation {
            after: merged.before.clone(),
            ..publish.clone()
        };
        blocked(
            self.send(merged, &stale, Some(&Approval(stale.clone()))),
            "release target changed",
        )?;
        require(self.counts() == (0, 0), "automatic release")?;
        self.send(merged, &publish, Some(&consent))?;
        self.reconcile(publish.id)?;
        blocked(
            self.send(merged, &rollback, Some(&consent)),
            "approval required",
        )?;
        self.send(merged, &rollback, Some(&restore))?;
        blocked(
            self.send(merged, &rollback, Some(&restore)),
            "reconcile first",
        )?;
        blocked(self.reconcile(publish.id), "wrong receipt")?;
        self.reconcile(rollback.id)?;
        blocked(
            self.send(merged, &rollback, Some(&restore)),
            "already issued",
        )?;
        require(
            self.counts() == (1, 1) && self.deployed == merged.before,
            "release history mismatch",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integration::Goal;

    #[test]
    fn rollback_checks_deployed_version_before_and_after_the_effect() {
        let merged = Operation {
            id: 1,
            action: Action::Merge,
            goal: Goal {
                branch: "refs/heads/main",
                revision: 1,
            },
            before: "baseline".into(),
            after: "integrated".into(),
            tree: "result".into(),
        };
        let publish = Operation {
            id: 2,
            action: Action::Publish,
            ..merged.clone()
        };
        let restore = Operation {
            id: 3,
            action: Action::Rollback,
            ..publish.clone()
        };
        let mut endpoint = Endpoint::new(&merged.before);
        endpoint
            .send(&merged, &publish, Some(&Approval(publish.clone())))
            .unwrap();
        endpoint.reconcile(publish.id).unwrap();
        let grant = Approval(restore.clone());
        endpoint.deployed = "different".into();
        blocked(
            endpoint.send(&merged, &restore, Some(&grant)),
            "deployment drift",
        )
        .unwrap();
        assert_eq!(endpoint.counts(), (1, 0));
        endpoint.deployed = merged.after.clone();
        endpoint.send(&merged, &restore, Some(&grant)).unwrap();
        endpoint.deployed = "later".into();
        blocked(endpoint.reconcile(restore.id), "wrong receipt").unwrap();
        assert_eq!(endpoint.pending.as_ref(), Some(&restore));
    }
}

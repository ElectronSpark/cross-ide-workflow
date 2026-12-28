//! Local H5 publisher: caller receipts and simulated endpoint effects are separate.
use super::{Action, Check, Goal, Operation, blocked, git::Repository, require};

const ENVIRONMENT: &str = "fixture-release";

pub(super) struct VerifiedMerge<'a> {
    repo: &'a Repository,
    merged: &'a Operation,
    goal: Goal,
}

impl<'a> VerifiedMerge<'a> {
    pub(super) fn reconcile(
        repo: &'a mut Repository,
        merged: &'a Operation,
        goal: Goal,
    ) -> Check<Self> {
        require(
            merged.action == Action::Merge && merged.goal == goal,
            "wrong merge",
        )?;
        require(
            repo.oid(goal.branch)? == merged.after,
            "release tip changed",
        )?;
        repo.reconcile(merged)?;
        Ok(Self { repo, merged, goal })
    }

    fn verify(&self) -> Check<()> {
        self.repo.observe(self.merged)?;
        require(
            self.repo.oid(self.goal.branch)? == self.merged.after,
            "release tip changed",
        )
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Release {
    op: Operation,
    merge_id: u32,
    publish_id: u32,
    environment: &'static str,
}

impl Release {
    fn destination(&self) -> &str {
        match self.op.action {
            Action::Rollback => &self.op.before,
            _ => &self.op.after,
        }
    }
}

struct Consent(Release);

#[derive(Default)]
struct Caller {
    pending: Option<Release>,
}

pub(super) struct Endpoint {
    history: Vec<Release>,
    deployed: String,
}

impl Endpoint {
    pub(super) fn new(baseline: &str) -> Self {
        Self {
            history: Vec::new(),
            deployed: baseline.into(),
        }
    }

    fn preflight(&self, verified: &VerifiedMerge<'_>, request: &Release) -> Check<()> {
        require(request.environment == ENVIRONMENT, "wrong environment")?;
        let merged = verified.merged;
        require(
            request.merge_id == merged.id
                && request.op.goal == verified.goal
                && request.op.tree == merged.tree
                && request.op.before == merged.before
                && request.op.after == merged.after,
            "release target changed",
        )?;
        if let Some(prior) = self
            .history
            .iter()
            .find(|prior| prior.op.id == request.op.id)
        {
            return Err(if prior == request {
                "already issued"
            } else {
                "operation conflict"
            }
            .into());
        }
        let from = match (self.history.last(), request.op.action) {
            (None, Action::Publish) if request.publish_id == request.op.id => {
                verified.verify()?;
                &request.op.before
            }
            (Some(prior), Action::Rollback)
                if prior.op.action == Action::Publish
                    && prior.op.id == request.publish_id
                    && prior.merge_id == request.merge_id
                    && prior.environment == request.environment =>
            {
                &request.op.after
            }
            _ => return Err("invalid release transition".into()),
        };
        require(&self.deployed == from, "deployment drift")
    }

    pub(super) fn counts(&self) -> (usize, usize) {
        let count = |action| {
            self.history
                .iter()
                .filter(|r| r.op.action == action)
                .count()
        };
        (count(Action::Publish), count(Action::Rollback))
    }

    pub(super) fn exercise(&mut self, verified: &VerifiedMerge<'_>) -> Check<()> {
        let merged = verified.merged;
        let publish = Release {
            op: Operation {
                id: 6,
                action: Action::Publish,
                ..merged.clone()
            },
            merge_id: merged.id,
            publish_id: 6,
            environment: ENVIRONMENT,
        };
        let rollback = Release {
            op: Operation {
                id: 7,
                action: Action::Rollback,
                ..publish.op.clone()
            },
            ..publish.clone()
        };
        let consent = Consent(publish.clone());
        let restore = Consent(rollback.clone());
        let mut caller = Caller::default();
        blocked(
            caller.send(self, verified, &publish, None),
            "approval required",
        )?;
        let other = Release {
            environment: "wrong fixture",
            ..publish.clone()
        };
        blocked(
            caller.send(self, verified, &other, Some(&Consent(other.clone()))),
            "wrong environment",
        )?;
        let stale = Release {
            op: Operation {
                after: merged.before.clone(),
                ..publish.op.clone()
            },
            ..publish.clone()
        };
        blocked(
            caller.send(self, verified, &stale, Some(&Consent(stale.clone()))),
            "release target changed",
        )?;
        let wrong_merge = Release {
            merge_id: publish.op.id,
            ..publish.clone()
        };
        blocked(
            caller.send(
                self,
                verified,
                &wrong_merge,
                Some(&Consent(wrong_merge.clone())),
            ),
            "release target changed",
        )?;
        require(self.counts() == (0, 0), "automatic release")?;
        caller.send(self, verified, &publish, Some(&consent))?;
        caller = Caller {
            pending: caller.pending.take(),
        };
        blocked(
            caller.send(self, verified, &publish, Some(&consent)),
            "reconcile first",
        )?;
        blocked(
            caller.reconcile(&Endpoint::new(&merged.before), &publish),
            "wrong receipt",
        )?;
        caller.reconcile(self, &publish)?;

        let same_id = Release {
            publish_id: rollback.op.id,
            ..publish.clone()
        };
        blocked(
            caller.send(self, verified, &same_id, Some(&Consent(same_id.clone()))),
            "operation conflict",
        )?;
        blocked(
            caller.send(self, verified, &rollback, Some(&consent)),
            "approval required",
        )?;
        let wrong_origin = Release {
            publish_id: rollback.op.id,
            ..rollback.clone()
        };
        blocked(
            caller.send(
                self,
                verified,
                &wrong_origin,
                Some(&Consent(wrong_origin.clone())),
            ),
            "invalid release transition",
        )?;
        self.deployed = merged.before.clone();
        blocked(
            caller.send(self, verified, &rollback, Some(&restore)),
            "deployment drift",
        )?;
        require(
            self.counts() == (1, 0) && caller.pending.is_none(),
            "drift caused rollout",
        )?;
        self.deployed = merged.after.clone();
        caller.send(self, verified, &rollback, Some(&restore))?;
        caller = Caller {
            pending: caller.pending.take(),
        };
        blocked(
            caller.send(self, verified, &rollback, Some(&restore)),
            "reconcile first",
        )?;
        blocked(caller.reconcile(self, &publish), "wrong receipt")?;
        blocked(caller.reconcile(self, &wrong_origin), "wrong receipt")?;
        let wrong_receipt = Endpoint {
            history: vec![wrong_origin],
            deployed: self.deployed.clone(),
        };
        blocked(caller.reconcile(&wrong_receipt, &rollback), "wrong receipt")?;
        let other_publish = Release {
            op: Operation {
                tree: merged.before.clone(),
                ..publish.op.clone()
            },
            ..publish.clone()
        };
        for history in [
            vec![rollback.clone()],
            vec![other_publish, rollback.clone()],
            vec![publish.clone(), rollback.clone(), rollback.clone()],
        ] {
            let invalid = Endpoint {
                history,
                deployed: rollback.destination().into(),
            };
            blocked(caller.reconcile(&invalid, &rollback), "wrong receipt")?;
            require(
                caller.pending.as_ref() == Some(&rollback),
                "lost pending rollback",
            )?;
        }
        self.deployed = merged.after.clone();
        blocked(caller.reconcile(self, &rollback), "wrong receipt")?;
        require(
            caller.pending.as_ref() == Some(&rollback),
            "lost pending rollback",
        )?;
        self.deployed = merged.before.clone();
        caller.reconcile(self, &rollback)?;
        blocked(
            caller.send(self, verified, &rollback, Some(&restore)),
            "already issued",
        )?;
        require(self.counts() == (1, 1), "release history mismatch")
    }
}

impl Caller {
    fn send(
        &mut self,
        endpoint: &mut Endpoint,
        verified: &VerifiedMerge<'_>,
        request: &Release,
        grant: Option<&Consent>,
    ) -> Check<()> {
        require(self.pending.is_none(), "reconcile first")?;
        require(grant.is_some_and(|g| &g.0 == request), "approval required")?;
        endpoint.preflight(verified, request)?;
        self.pending = Some(request.clone());
        endpoint.deployed = request.destination().into();
        endpoint.history.push(request.clone());
        // The simulated effect is applied, but no remote receipt is returned.
        Ok(())
    }

    fn reconcile(&mut self, endpoint: &Endpoint, request: &Release) -> Check<()> {
        let exact_history = match (request.op.action, endpoint.history.as_slice()) {
            (Action::Publish, [published]) => {
                request.publish_id == request.op.id && published == request
            }
            (Action::Rollback, [published, rolled_back]) => {
                let expected_publish = Release {
                    op: Operation {
                        id: request.publish_id,
                        action: Action::Publish,
                        ..request.op.clone()
                    },
                    ..request.clone()
                };
                request.publish_id != request.op.id
                    && published == &expected_publish
                    && rolled_back == request
            }
            _ => false,
        };
        require(
            self.pending.as_ref() == Some(request)
                && request.environment == ENVIRONMENT
                && exact_history
                && endpoint.deployed == request.destination(),
            "wrong receipt",
        )?;
        self.pending = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rollback_checks_deployed_version_before_and_after_the_effect() {
        let report = crate::integration::exercise().unwrap();
        assert!(report.iter().any(|line| line.starts_with("H5 ")));
    }
}

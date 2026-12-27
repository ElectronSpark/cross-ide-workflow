//! Pure routing and tally rules. Callers resolve group matches and eligibility
//! in one directory snapshot. Results must already be checked for scope,
//! current authority, independence and evidence. Key each by the original
//! source role, never a forwarding role or session. Omit unresolved results.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Explicit,
    Group(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrozenRoster<R> {
    version: u64,
    route: Route,
    members: BTreeSet<R>,
    required: BTreeSet<R>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RosterError<R> {
    Empty,
    Unauthorized(R),
    MissingRequired(R),
}

#[derive(Debug, PartialEq, Eq)]
pub enum TallyError<R> {
    OutsideRoster(R),
    ConflictingResults(R),
    NoRequiredReviewers,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Review {
    Pass,
    Return,
    Abstain,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReviewStatus {
    Pending,
    Returned,
    Passed,
}

impl<R: Ord> FrozenRoster<R> {
    pub fn freeze(
        version: u64,
        route: Route,
        candidates: impl IntoIterator<Item = R>,
        eligible: &BTreeSet<R>,
        required: impl IntoIterator<Item = R>,
    ) -> Result<Self, RosterError<R>> {
        let mut members = BTreeSet::new();
        for role in candidates {
            if eligible.contains(&role) {
                members.insert(role);
            } else if route == Route::Explicit {
                return Err(RosterError::Unauthorized(role));
            }
        }
        let mut mandatory = BTreeSet::new();
        for role in required {
            if !members.contains(&role) {
                return Err(RosterError::MissingRequired(role));
            }
            mandatory.insert(role);
        }
        if members.is_empty() {
            return Err(RosterError::Empty);
        }
        Ok(Self {
            version,
            route,
            members,
            required: mandatory,
        })
    }

    pub fn directory_version(&self) -> u64 {
        self.version
    }
    pub fn route(&self) -> &Route {
        &self.route
    }
    pub fn members(&self) -> &BTreeSet<R> {
        &self.members
    }
    pub fn required(&self) -> &BTreeSet<R> {
        &self.required
    }

    fn collect_once<V: Eq>(
        &self,
        results: impl IntoIterator<Item = (R, V)>,
    ) -> Result<BTreeMap<R, V>, TallyError<R>> {
        let mut unique = BTreeMap::new();
        for (role, result) in results {
            if !self.members.contains(&role) {
                return Err(TallyError::OutsideRoster(role));
            }
            if let Some(previous) = unique.get(&role) {
                if previous != &result {
                    return Err(TallyError::ConflictingResults(role));
                }
            } else {
                unique.insert(role, result);
            }
        }
        Ok(unique)
    }

    pub fn review(
        &self,
        results: impl IntoIterator<Item = (R, Review)>,
    ) -> Result<ReviewStatus, TallyError<R>> {
        if self.required.is_empty() {
            return Err(TallyError::NoRequiredReviewers);
        }
        let unique = self.collect_once(results)?;
        let mut status = ReviewStatus::Passed;
        for role in &self.required {
            match unique.get(role) {
                Some(Review::Return) => return Ok(ReviewStatus::Returned),
                Some(Review::Pass) => {}
                Some(Review::Abstain) | None => status = ReviewStatus::Pending,
            }
        }
        Ok(status)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Opinion<O> {
    Support(O),
    NoObjection,
    Object,
    Abstain,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Advice<O> {
    Pending,
    Disputed,
    Recommend(O),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Consultation<R> {
    roster: FrozenRoster<R>,
    threshold: NonZeroUsize,
}

impl<R: Ord> Consultation<R> {
    pub fn new(roster: FrozenRoster<R>, threshold: NonZeroUsize) -> Self {
        Self { roster, threshold }
    }

    /// A mandatory source must support the proposed option or explicitly
    /// accept any option. Abstention and silence give no such assurance.
    pub fn tally<O: Ord + Clone>(
        &self,
        opinions: impl IntoIterator<Item = (R, Opinion<O>)>,
        deadline_reached: bool,
        evidence_conflicts: bool,
    ) -> Result<Advice<O>, TallyError<R>> {
        let unique = self.roster.collect_once(opinions)?;
        if evidence_conflicts {
            return Ok(Advice::Disputed);
        }
        if !deadline_reached && unique.len() < self.roster.members.len() {
            return Ok(Advice::Pending);
        }
        let mut counts = BTreeMap::<&O, usize>::new();
        for opinion in unique.values() {
            if let Opinion::Support(option) = opinion {
                *counts.entry(option).or_default() += 1;
            }
        }
        let mut qualified = counts
            .into_iter()
            .filter(|(_, n)| *n >= self.threshold.get());
        let Some((winner, _)) = qualified.next() else {
            return Ok(Advice::Disputed);
        };
        if qualified.next().is_some() {
            return Ok(Advice::Disputed);
        }
        let mut advice = Advice::Recommend(winner.clone());
        for role in &self.roster.required {
            match unique.get(role) {
                Some(Opinion::Support(option)) if option == winner => {}
                Some(Opinion::NoObjection) => {}
                Some(Opinion::Abstain) | None => advice = Advice::Pending,
                _ => return Ok(Advice::Disputed),
            }
        }
        Ok(advice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Opinion::{Abstain, NoObjection, Object, Support};

    fn roster(required: &[u8]) -> FrozenRoster<u8> {
        FrozenRoster::freeze(
            7,
            Route::Explicit,
            [1, 2, 2, 3],
            &BTreeSet::from([1, 2, 3]),
            required.iter().copied(),
        )
        .unwrap()
    }

    #[test]
    fn freeze_enforces_explicit_access_and_keeps_the_group_snapshot() {
        let mut eligible = BTreeSet::from([1, 2]);
        let group = Route::Group("test".into());
        assert_eq!(
            FrozenRoster::freeze(7, Route::Explicit, [1, 3], &eligible, []),
            Err(RosterError::Unauthorized(3))
        );
        assert_eq!(
            FrozenRoster::freeze(7, group.clone(), [3], &eligible, []),
            Err(RosterError::Empty)
        );
        assert_eq!(
            FrozenRoster::freeze(7, group.clone(), [1, 3], &eligible, [3]),
            Err(RosterError::MissingRequired(3))
        );
        let frozen =
            FrozenRoster::freeze(7, group.clone(), [1, 1, 2, 3], &eligible, [2, 2]).unwrap();
        eligible.remove(&2);
        eligible.insert(3);
        assert_eq!(frozen.directory_version(), 7);
        assert_eq!(frozen.route(), &group);
        assert_eq!(frozen.members(), &BTreeSet::from([1, 2]));
        assert_eq!(frozen.required(), &BTreeSet::from([2]));
        assert_eq!(
            frozen.review([(3, Review::Pass)]),
            Err(TallyError::OutsideRoster(3))
        );
    }

    #[test]
    fn independent_review_cannot_pass_by_default_or_by_majority() {
        use Review::{Pass, Return};
        let r = roster(&[1, 2]);
        assert_eq!(roster(&[]).review([]), Err(TallyError::NoRequiredReviewers));
        assert_eq!(
            r.review([(1, Pass), (1, Pass), (3, Pass)]),
            Ok(ReviewStatus::Pending)
        );
        assert_eq!(
            r.review([(1, Pass), (2, Review::Abstain)]),
            Ok(ReviewStatus::Pending)
        );
        assert_eq!(r.review([(2, Return)]), Ok(ReviewStatus::Returned));
        assert_eq!(
            r.review([(1, Pass), (2, Return), (3, Pass)]),
            Ok(ReviewStatus::Returned)
        );
        assert_eq!(r.review([(2, Pass), (1, Pass)]), Ok(ReviewStatus::Passed));
        assert_eq!(
            r.review([(1, Pass), (1, Return)]),
            Err(TallyError::ConflictingResults(1))
        );
    }

    #[test]
    fn advice_requires_closure_and_mandatory_clearance() {
        let c = Consultation::new(roster(&[3]), NonZeroUsize::new(2).unwrap());
        let tally = |third| {
            c.tally(
                [(1, Support('a')), (2, Support('a')), (3, third)],
                false,
                false,
            )
        };
        assert_eq!(tally(NoObjection), Ok(Advice::Recommend('a')));
        assert_eq!(tally(Object), Ok(Advice::Disputed));
        assert_eq!(tally(Abstain), Ok(Advice::Pending));
        assert_eq!(tally(Support('b')), Ok(Advice::Disputed));
        let pair = || [(1, Support('a')), (2, Support('a'))];
        assert_eq!(c.tally(pair(), true, false), Ok(Advice::Pending));
        let c = Consultation::new(roster(&[1]), NonZeroUsize::new(2).unwrap());
        assert_eq!(c.tally(pair(), false, false), Ok(Advice::Pending));
        assert_eq!(c.tally(pair(), true, false), Ok(Advice::Recommend('a')));
        assert_eq!(c.tally(pair(), true, true), Ok(Advice::Disputed));
        assert_eq!(
            c.tally([(1, Support('a')), (1, Support('a'))], true, false),
            Ok(Advice::Disputed)
        );
        let c = Consultation::new(roster(&[]), NonZeroUsize::MIN);
        assert_eq!(
            c.tally([(1, Support('a')), (2, Support('b'))], true, false),
            Ok(Advice::Disputed)
        );
    }
}

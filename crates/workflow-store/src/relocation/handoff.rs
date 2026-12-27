//! 按岗位和落地版回放交接。原件有效性由账本外重新核对，不能从已记事件推断。
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Step {
    Offer,
    Claim,
    Land,
    Restore,
    Review,
    Return,
    Repair,
    Accept,
    Switch,
    Observe,
}
use Step::*;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Event {
    item: usize,
    step: Step,
    actor: u32,
    version: Option<u32>,
    receipt: u64,
}

#[derive(Default, Clone)]
struct Progress {
    phase: Option<Step>,
    version: Option<u32>,
    used: BTreeSet<u32>,
    claim: Option<u64>,
    conflict: bool,
}
impl Progress {
    fn accepted(&self) -> bool {
        !self.conflict && matches!(self.phase, Some(Accept | Switch | Observe))
    }
    fn delivered(&self) -> bool {
        !self.conflict && self.phase == Some(Observe)
    }
}

#[derive(Serialize)]
struct Item {
    owner: u32, // 每条线一个负责人
    depends: Vec<usize>,
}

struct Policy<'a> {
    coordinator: u32,
    reviewer: u32,
    items: Vec<Item>,
    manifest: &'a str,
}

// 合成证据清单模拟独立重核后的外部原件，不给演练授予实际签收或交权能力。
type Originals = BTreeSet<String>;

impl Policy<'_> {
    fn binding(&self) -> Check<String> {
        ensure(self.reviewer != self.coordinator && !self.items.is_empty())?;
        for (i, item) in self.items.iter().enumerate() {
            ensure(
                item.owner != self.coordinator
                    && item.owner != self.reviewer
                    && item.depends.iter().all(|d| *d < i),
            )?;
        }
        Ok(hash(&serde_json::to_vec(&(
            self.manifest,
            self.coordinator,
            self.reviewer,
            &self.items,
        ))?))
    }
    fn seal(&self, event: Event) -> Check<String> {
        Ok(hash(&serde_json::to_vec(&(self.binding()?, event))?))
    }

    fn apply(&self, state: &mut [Progress], e: Event) -> Check<()> {
        let item = self.items.get(e.item).ok_or(Fault::Missing)?;
        ensure(item.depends.iter().all(|d| state[*d].accepted()))?;
        if e.step == Offer {
            ensure(
                self.items.iter().zip(state.iter()).all(|(other, s)| {
                    item.owner != other.owner || s.phase.is_none() || s.accepted()
                }),
            )?;
        }
        let mine = &mut state[e.item];
        let actor = match e.step {
            Offer | Accept | Switch => self.coordinator,
            Review | Observe => self.reviewer,
            _ => item.owner,
        };
        ensure(e.actor == actor && e.receipt > 0 && !mine.conflict)?;
        ensure(matches!(
            (mine.phase, e.step),
            (None, Offer)
                | (Some(Offer), Claim)
                | (Some(Claim), Land)
                | (Some(Land | Repair), Restore)
                | (Some(Restore), Review)
                | (Some(Restore | Review), Return)
                | (Some(Return), Repair)
                | (Some(Review), Accept)
                | (Some(Accept), Switch)
                | (Some(Switch), Observe)
        ))?;
        if matches!(e.step, Land | Repair) {
            let version = e.version.ok_or(Fault::Gap)?;
            ensure(version != 0 && mine.used.insert(version))?;
            mine.version = e.version;
        }
        ensure(mine.version == e.version)?;
        if e.step == Claim {
            mine.claim = Some(e.receipt);
        }
        mine.phase = Some(e.step);
        Ok(())
    }

    fn view(&self, db: &Connection, originals: &Originals) -> Check<Vec<Progress>> {
        let key: String = db.query_row("SELECT binding FROM policy", [], |r| r.get(0))?;
        ensure(key == self.binding()?)?;
        let mut rows = db.prepare("SELECT seq,receipt,body FROM history ORDER BY seq")?;
        let mut rows = rows.query([])?;
        let mut at = 0usize;
        let mut state = vec![Progress::default(); self.items.len()];
        let mut invalid = BTreeSet::new();
        while let Some(r) = rows.next()? {
            at += 1;
            let e: Event = serde_json::from_slice(&r.get::<_, Vec<u8>>(2)?)?;
            ensure(r.get::<_, usize>(0)? == at && r.get::<_, u64>(1)? == e.receipt)?;
            self.apply(&mut state, e)?;
            if !originals.contains(&self.seal(e)?) {
                invalid.insert(e.item);
            }
        }
        // 先恢复真实进度，再按拓扑顺序标冲突，保留领取、原版和收件号。
        for (i, it) in self.items.iter().enumerate() {
            if invalid.contains(&i)
                || (state[i].claim.is_some() && it.depends.iter().any(|d| !state[*d].accepted()))
            {
                state[i].conflict = true;
            }
        }
        Ok(state)
    }

    fn append(&self, db: &mut Connection, originals: &Originals, e: Event) -> Check<bool> {
        ensure(originals.contains(&self.seal(e)?))?;
        let tx = db.transaction()?;
        let mut state = self.view(&tx, originals)?;
        let body = serde_json::to_vec(&e)?;
        let prev = tx
            .query_row(
                "SELECT body FROM history WHERE receipt=?",
                [e.receipt],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()?;
        if let Some(prior) = prev {
            ensure(prior == body)?;
            return Ok(false);
        }
        self.apply(&mut state, e)?;
        tx.execute(
            "INSERT INTO history(receipt,body) VALUES (?,?)",
            params![e.receipt, body],
        )?;
        tx.commit()?;
        Ok(true)
    }

    // 一次真实检查推进一个时点。同一领取和进展依据连续两个间隔仅产生一个提示键。
    fn check(
        &self,
        db: &mut Connection,
        originals: &Originals,
        item: usize,
        tick: Tick,
    ) -> Check<bool> {
        let tx = db.transaction()?;
        let state = self.view(&tx, originals)?;
        let row = state.get(item).ok_or(Fault::Missing)?;
        let claim = row.claim.ok_or(Fault::Gap)?;
        let basis = serde_json::to_vec(&(row.version, tick.checkpoint))?;
        // 在途证明即使来自人工检查或迟到的同一时点，也永久封住本次领取的提醒。
        if tick.in_flight {
            tx.execute(
                "INSERT INTO watch VALUES (?,?,?,0,1) ON CONFLICT(claim) DO UPDATE SET blocked=1,streak=0",
                params![claim,tick.at,basis],
            )?;
            tx.commit()?;
            return Ok(false);
        }
        if row.conflict || !matches!(row.phase, Some(Claim | Land | Repair)) || !tick.scheduled {
            return Ok(false);
        }
        let prev = tx
            .query_row(
                "SELECT at,basis,streak,blocked FROM watch WHERE claim=?",
                [claim],
                |r| {
                    Ok((
                        r.get::<_, u64>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, u8>(2)?,
                        r.get::<_, bool>(3)?,
                    ))
                },
            )
            .optional()?;
        let mut streak = 0;
        if let Some((last, old, count, blocked)) = prev {
            if blocked || tick.at <= last {
                return Ok(false);
            }
            if old == basis && tick.at - last == 1 {
                streak = count;
            }
        }
        if !tick.idle || tick.stop || !tick.available {
            streak = 0;
        } else {
            streak = (streak + 1).min(3);
        }
        tx.execute(
            "INSERT OR REPLACE INTO watch VALUES (?,?,?,?,0)",
            params![claim, tick.at, basis, streak],
        )?;
        let sent = streak == 3
            && tx.execute(
                "INSERT OR IGNORE INTO reminders VALUES (?,?)",
                params![claim, basis],
            )? == 1;
        tx.commit()?;
        Ok(sent)
    }
}

#[derive(Clone, Copy)]
struct Tick {
    at: u64,
    checkpoint: u64,
    scheduled: bool,
    available: bool,
    idle: bool,
    in_flight: bool,
    stop: bool,
}

fn init(path: &Path, policy: &Policy<'_>) -> Check<Connection> {
    let db = open(path, true)?;
    db.execute_batch(
        "CREATE TABLE policy(binding TEXT PRIMARY KEY);
         CREATE TABLE history(seq INTEGER PRIMARY KEY,receipt INTEGER UNIQUE NOT NULL,body BLOB NOT NULL);
         CREATE TABLE watch(claim INTEGER PRIMARY KEY,at INTEGER,basis BLOB,streak INTEGER,blocked INTEGER);
         CREATE TABLE reminders(claim INTEGER,basis BLOB,PRIMARY KEY(claim,basis));"
    )?;
    db.execute("INSERT INTO policy VALUES (?)", [policy.binding()?])?;
    Ok(db)
}

pub(super) fn run(root: &Path, digest: &str) -> Check<(String, String)> {
    let policy = Policy {
        coordinator: 1,
        reviewer: 4,
        manifest: digest,
        items: vec![
            Item {
                owner: 2,
                depends: vec![],
            },
            Item {
                owner: 2,
                depends: vec![0],
            },
            Item {
                owner: 3,
                depends: vec![],
            },
        ],
    };
    let path = root.join("handoff.sqlite");
    let mut db = init(&path, &policy)?;
    let mut originals = Originals::new();
    let event = |item, step, actor, receipt| Event {
        item,
        step,
        actor,
        receipt,
        version: (!matches!(step, Offer | Claim)).then_some(1),
    };
    let add = |db: &mut Connection, verified: &mut Originals, e| {
        verified.insert(policy.seal(e)?);
        policy.append(db, verified, e)
    };
    for e in [
        event(0, Offer, 1, 1),
        event(0, Claim, 2, 2),
        event(0, Land, 2, 3),
        event(0, Restore, 2, 4),
    ] {
        ensure(add(&mut db, &mut originals, e)?)?;
    }
    for actor in [
        policy.items[0].owner,
        policy.items[2].owner,
        policy.coordinator,
    ] {
        ensure(add(&mut db, &mut originals, event(0, Review, actor, 5)).is_err())?;
    }
    let review = event(0, Review, 4, 5);
    ensure(add(&mut db, &mut originals, review)?)?;
    ensure(add(&mut db, &mut originals, event(0, Accept, 2, 6)).is_err())?;
    let accept = event(0, Accept, 1, 6);
    ensure(add(&mut db, &mut originals, accept)?)?;
    ensure(!policy.append(&mut db, &originals, accept)?)?;
    ensure(!policy.view(&db, &originals)?[0].delivered())?;
    for e in [
        event(1, Offer, 1, 7),
        event(1, Claim, 2, 8),
        event(1, Land, 2, 9),
    ] {
        ensure(add(&mut db, &mut originals, e)?)?;
    }
    originals.remove(&policy.seal(review)?);
    let conflict = policy.view(&db, &originals)?;
    ensure(conflict[1].conflict && conflict[1].version == Some(1) && conflict[1].claim == Some(8))?;
    ensure(add(&mut db, &mut originals, event(1, Restore, 2, 10)).is_err())?;
    for e in [event(2, Offer, 1, 11), event(2, Claim, 3, 12)] {
        ensure(add(&mut db, &mut originals, e)?)?;
    }
    let tick = Tick {
        at: 0,
        checkpoint: 7,
        scheduled: true,
        available: true,
        idle: true,
        in_flight: false,
        stop: false,
    };
    for at in 0..=2 {
        ensure(policy.check(&mut db, &originals, 2, Tick { at, ..tick })? == (at == 2))?;
    }
    drop(db);
    let mut db = open(&path, false)?;
    for at in 2..=4 {
        ensure(!policy.check(&mut db, &originals, 2, Tick { at, ..tick })?)?;
    }
    ensure(!policy.check(
        &mut db,
        &originals,
        2,
        Tick {
            at: 4,
            scheduled: false,
            in_flight: true,
            ..tick
        },
    )?)?;
    for at in 5..=8 {
        ensure(!policy.check(
            &mut db,
            &originals,
            2,
            Tick {
                at,
                checkpoint: 8,
                ..tick
            },
        )?)?;
    }
    originals.insert(policy.seal(review)?);
    ensure(add(&mut db, &mut originals, event(0, Switch, 1, 13))?)?;
    ensure(!policy.view(&db, &originals)?[0].delivered())?;
    ensure(add(&mut db, &mut originals, event(0, Observe, 4, 14))?)?;
    ensure(policy.view(&db, &originals)?[0].delivered())?;
    let count: usize = db.query_row("SELECT count(*) FROM reminders", [], |r| r.get(0))?;
    ensure(count == 1)?;
    Ok((
        "D3 拒绝负责人复核及签收，前置失效保留下游领取号和版本，独立线继续".into(),
        format!("D5 签收和切换后仍未交付，独立观察后才完成，重开后提示键共 {count} 个"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returned_item_requires_unused_landing_and_new_review() {
        let policy = Policy {
            coordinator: 1,
            reviewer: 4,
            manifest: "test",
            items: vec![Item {
                owner: 2,
                depends: vec![],
            }],
        };
        let mut state = [Progress::default()];
        let mut apply = |step, actor, version| {
            policy.apply(
                &mut state,
                Event {
                    item: 0,
                    step,
                    actor,
                    version,
                    receipt: 1,
                },
            )
        };
        apply(Offer, 1, None).unwrap();
        apply(Claim, 2, None).unwrap();
        apply(Land, 2, Some(1)).unwrap();
        apply(Restore, 2, Some(1)).unwrap();
        apply(Review, 4, Some(1)).unwrap();
        apply(Return, 2, Some(1)).unwrap();
        assert!(apply(Repair, 2, Some(1)).is_err());
        apply(Repair, 2, Some(2)).unwrap();
        assert!(apply(Accept, 1, Some(2)).is_err());
        apply(Restore, 2, Some(2)).unwrap();
        assert!(apply(Review, 4, Some(1)).is_err());
        apply(Review, 4, Some(2)).unwrap();
        apply(Accept, 1, Some(2)).unwrap();
        assert!(!state[0].delivered());
    }
}

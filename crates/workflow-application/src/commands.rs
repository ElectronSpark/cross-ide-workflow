use super::*;

fn available(tx: &dyn Tx, slot: &str) -> Result<(), Error> {
    control::check_slot(tx, slot)?;
    if operations::unsettled(tx, slot)? {
        return Err(Error::Pending);
    }
    Ok(())
}

fn next(
    tx: &dyn Tx,
    principal: Principal,
    basis: &mut Basis,
    dispatch: Option<&str>,
) -> Result<Item, Error> {
    control::check_global(tx)?;
    let items = rows::<Item>(tx, "items")?;
    let held: BTreeSet<_> = items
        .iter()
        .filter(|(_, i)| i.stage().holds_slot())
        .map(|(_, i)| &i.intake().slot)
        .collect();
    let mut reason = if items.is_empty() {
        WaitReason::Empty
    } else {
        WaitReason::NoEligibleItem
    };
    let mut blocked = None;
    let mut best = None;
    let now = counter(tx, "time")?;
    for (_, i) in &items {
        if !i.claimable_by(principal.caller.actor, principal.context) {
            continue;
        }
        let slot = &i.intake().slot;
        if !flow::eligible(tx, i, dispatch)? {
            continue;
        }
        if let Err(e) = available(tx, slot) {
            if matches!(e, Error::Stopped | Error::Pending) {
                blocked = Some(e);
                continue;
            }
            return Err(e);
        }
        if held.contains(slot) {
            reason = WaitReason::Occupied;
            continue;
        }
        let rank = flow::rank(tx, i, now)?;
        if best.as_ref().is_none_or(|(b, _)| rank < *b) {
            best = Some((rank, i))
        }
    }
    if let Some((_, i)) = best {
        return Ok(i.clone());
    }
    if let Some(e) = blocked {
        return Err(e);
    }
    basis.wait = Some(reason);
    Err(Error::NoReadyItem)
}

pub(super) fn commit(
    tx: &mut dyn Tx,
    principal: Principal,
    id: CommandId,
    action: Action,
) -> Result<Outcome, Error> {
    routed(tx, principal, id, action, None)
}

/// 仅宿主派生注册或分配时指定逻辑槽。未受管的手动入口不能截领目标工单。
pub(super) fn routed(
    tx: &mut dyn Tx,
    principal: Principal,
    id: CommandId,
    action: Action,
    dispatch: Option<&str>,
) -> Result<Outcome, Error> {
    check_access(tx, principal.caller)?;
    principal.authorize(&action)?;
    let index = key(id.0);
    if let Some(old) = read::<Commitment>(tx, "commands", &index)? {
        return if principal.may_read(&old) && old.action == action {
            Ok(old.outcome)
        } else {
            Err(Error::CommandConflict)
        };
    }
    check_write(tx, principal.caller)?;
    control::check_global(tx)?;
    let commit_seq = counter(tx, "commands")?
        .checked_add(1)
        .ok_or(Error::SequenceExhausted)?;
    let event_before = counter(tx, "events")?;
    let sequence = event_before
        .checked_add(1)
        .ok_or(Error::SequenceExhausted)?;
    let mut basis = Basis::default();
    let result = match apply(tx, principal, id, &action, sequence, &mut basis, dispatch) {
        Err(
            e @ (Error::NoReadyItem
            | Error::StaleVersion
            | Error::UnknownTask
            | Error::SourceConflict
            | Error::Rejected(_)),
        ) => Err(e),
        Err(e) => return Err(e),
        Ok(receipt) => Ok(receipt),
    };
    let outcome = Outcome {
        commit_seq,
        event_before,
        observed_version: basis.observed_version,
        wait: basis.wait,
        result,
    };
    write(tx, "counters", "commands", &commit_seq)?;
    write(
        tx,
        "commands",
        &index,
        &Commitment {
            id,
            caller: principal.caller,
            context: principal.context,
            action,
            outcome,
        },
    )?;
    Ok(outcome)
}

fn apply(
    tx: &mut dyn Tx,
    principal: Principal,
    id: CommandId,
    action: &Action,
    sequence: u64,
    basis: &mut Basis,
    dispatch: Option<&str>,
) -> Result<Receipt, Error> {
    let caller = principal.caller;
    let context = principal.context;
    let mut branch = None;
    let mut current = match action {
        Action::Register(intake) => {
            if intake.source.starts_with("flow/") && dispatch.is_none() {
                return Err(Error::NotAuthorized);
            }
            available(tx, &intake.slot)?;
            if let Some(original) = read::<Receipt>(tx, "sources", &intake.source)? {
                let old = item(tx, original.task)?;
                basis.observed_version = Some(old.version());
                if old.intake() != intake {
                    return Err(Error::SourceConflict);
                }
                return Ok(original);
            }
            Item::new(TaskId(sequence), intake.clone())?
        }
        Action::ClaimNext => next(tx, principal, basis, dispatch)?,
        Action::TakeReview { task, .. } | Action::Update { task, .. } => item(tx, *task)?,
        Action::Respond { binding, .. } => item(tx, binding.task)?,
    };
    let task = current.task();
    // 持票上下文核验先于版本和占用查询，防止换端探测原单版本或占用命令号。
    if caller.role == Role::Worker
        && matches!(action, Action::Update { .. })
        && let Some(ticket) = current.ticket()
    {
        if ticket.owner != caller.actor {
            return Err(Error::Rejected(RuleError::WrongOwner));
        }
        if read::<Option<ContextId>>(tx, "holders", &key(task.0))? != Some(context) {
            return Err(Error::NotAuthorized);
        }
    }
    if !matches!(action, Action::Register(_)) {
        available(tx, &current.intake().slot)?;
        flow::guard(tx, principal, &current, action)?;
        basis.observed_version = Some(current.version());
    }
    // 对单个对象的更改先在局部完成。业务拒绝可以记终局，不能留下半张工单。
    match action {
        Action::Register(_) => {}
        Action::ClaimNext => {
            current.apply(caller.actor, context, &Change::Claim(AttemptId(sequence)))?;
            write(tx, "holders", &key(task.0), &context)?;
        }
        Action::TakeReview {
            revision, digest, ..
        } => {
            let (seat, ctx) = principal.review_identity()?;
            let binding = ReviewBinding {
                task,
                revision: *revision,
                digest: *digest,
                branch: BranchId(sequence),
                reviewer: caller.actor,
                seat,
                context: ctx,
            };
            current.take_review(binding)?;
            branch = Some(binding.branch);
        }
        Action::Respond {
            binding,
            evidence,
            verdict,
        } => {
            let proof = format!("{}:{:02x?}", task.0, evidence.digest);
            if tx.get("late", &proof)?.is_some() {
                return Err(Error::Rejected(RuleError::EvidenceReused));
            }
            let result = current.respond(*binding, *evidence, verdict);
            if matches!(result, Err(RuleError::LateReview | RuleError::ClosedBranch)) {
                evidence::verify(tx, action)?;
                write(tx, "late", &proof, &id)?;
            }
            result?;
            branch = Some(binding.branch);
        }
        Action::Update {
            expected_version,
            change,
            ..
        } => {
            if current.version() != *expected_version {
                return Err(Error::StaleVersion);
            }
            current.apply(caller.actor, context, change)?;
        }
    }
    evidence::verify(tx, action)?;
    let receipt = Receipt {
        sequence,
        task,
        version: current.version(),
        revision: current.revision(),
        stage: current.stage(),
        ticket: current.ticket(),
        branch,
    };
    if let Action::Register(intake) = action {
        write(tx, "sources", &intake.source, &receipt)?;
    }
    write(tx, "items", &key(task.0), &current)?;
    write(tx, "counters", "events", &sequence)?;
    let event = Event {
        caller,
        context,
        command: id,
        action: action.clone(),
        receipt,
    };
    write(tx, "events", &key(sequence), &event)?;
    // 派生数据失败须整笔回滚，不能被外层当作业务拒绝。
    operations::on_event(tx, &event).map_err(|_| Error::InvalidData)?;
    flow::on_event(tx, &event).map_err(|_| Error::InvalidData)?;
    Ok(receipt)
}

//! 独立迁移核对对象，热重启只更换协调进程。两者均不执行交权。
//! 调用方核验原件、身份和范围，持有共同切换锁，在账本事务内重读并提交。
//! 本模块不读取文件，不签收交接，不更新任务任期、执行尝试或资源栅栏。

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

/// 从源快照独立盘点，按前置项在先的顺序提供。id 绑定来源、对象与版本。
#[derive(Debug, Clone, Copy)]
pub struct SourceItem<'a> {
    pub id: &'a str,
    pub required: bool,
    pub restricted: bool,
    pub depends: &'a [&'a str],
}

/// 受限对象只允许保留受控引用或明确排除。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Copy,
    Rebuild,
    Reference,
}

/// 由调用方对照当前原件、版本和目标核验。仅受限对象可省略内容摘要。
#[derive(Debug, Clone, Copy)]
pub struct Verification<'a> {
    pub evidence_ref: &'a str,
    pub digest: Option<&'a str>,
}

/// 每个对象恰有一种处理方式。未核实、冲突或证据失效时 verification 为 None。
#[derive(Debug, Clone, Copy)]
pub enum Treatment<'a> {
    Include {
        mode: Mode,
        target_ref: &'a str,
        verification: Option<Verification<'a>>,
    },
    Exclude {
        reason: &'a str,
    },
}

/// 当前目标批次中的一行。排除项也须指定责任人。
#[derive(Debug, Clone, Copy)]
pub struct ManifestRow<'a> {
    pub id: &'a str,
    pub custodian: &'a str,
    pub treatment: Treatment<'a>,
}

/// 三类互斥。pending 非零时仍须核对，全部核清也不代表已交权。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestCounts {
    pub total: usize,
    pub verified: usize,
    pub pending: usize,
    pub excluded: usize,
}

/// 清单结构或依据不完整。除空盘点外，错误携带所涉对象的编号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestError<'a> {
    EmptyInventory,
    InvalidId(&'a str),
    DuplicateSource(&'a str),
    DuplicateRow(&'a str),
    MissingRow(&'a str),
    UnknownRow(&'a str),
    MissingCustodian(&'a str),
    InvalidDependency { item: &'a str, dependency: &'a str },
    InvalidExclusion(&'a str),
    InvalidTarget(&'a str),
    InvalidVerification(&'a str),
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.trim() == id
}

/// 按独立盘点逐项对账，拒绝用同数量的其他对象替换漏项。
/// 清单行顺序任意。源依赖必须唯一且在前，纳入项不得依赖排除项。
/// 只检查引用和结论，路径安全、内容比对和交接历史仍由各自的核验方负责。
pub fn check_manifest<'a>(
    inventory: &[SourceItem<'a>],
    rows: &[ManifestRow<'a>],
) -> Result<ManifestCounts, ManifestError<'a>> {
    use ManifestError::*;
    if inventory.is_empty() {
        return Err(EmptyInventory);
    }
    let mut by_id = BTreeMap::new();
    for row in rows {
        if !valid_id(row.id) {
            return Err(InvalidId(row.id));
        }
        if by_id.insert(row.id, row).is_some() {
            return Err(DuplicateRow(row.id));
        }
    }
    let mut counts = ManifestCounts {
        total: inventory.len(),
        verified: 0,
        pending: 0,
        excluded: 0,
    };
    let mut included = BTreeMap::new();
    for item in inventory {
        let id = item.id;
        if !valid_id(id) {
            return Err(InvalidId(id));
        }
        if included.contains_key(id) {
            return Err(DuplicateSource(id));
        }
        let row = by_id.remove(id).ok_or(MissingRow(id))?;
        if row.custodian.trim().is_empty() {
            return Err(MissingCustodian(id));
        }
        let keep = matches!(row.treatment, Treatment::Include { .. });
        let mut dependencies = BTreeSet::new();
        for &dependency in item.depends {
            if !dependencies.insert(dependency)
                || !included.get(dependency).is_some_and(|&kept| kept || !keep)
            {
                return Err(InvalidDependency {
                    item: id,
                    dependency,
                });
            }
        }
        included.insert(id, keep);
        match row.treatment {
            Treatment::Exclude { reason } => {
                if item.required || reason.trim().is_empty() {
                    return Err(InvalidExclusion(id));
                }
                counts.excluded += 1;
            }
            Treatment::Include {
                mode,
                target_ref,
                verification,
            } => {
                if target_ref.trim().is_empty() || (item.restricted && mode != Mode::Reference) {
                    return Err(InvalidTarget(id));
                }
                let Some(proof) = verification else {
                    counts.pending += 1;
                    continue;
                };
                let valid_digest = proof
                    .digest
                    .map_or(item.restricted, |d| !d.trim().is_empty());
                if !valid_digest || proof.evidence_ref.trim().is_empty() {
                    return Err(InvalidVerification(id));
                }
                counts.verified += 1;
            }
        }
    }
    if let Some((&id, _)) = by_id.first_key_value() {
        return Err(UnknownRow(id));
    }
    Ok(counts)
}

/// 同一工程、同一范围的有效协调进程。水位只计范围内业务事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head<'a> {
    pub instance_id: &'a str,
    pub generation: u64,
    pub watermark: u64,
}

/// 原操作号固定旧实例、旧代次、停写后的最终水位和候选实例。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Restart<'a> {
    pub operation_id: &'a str,
    pub expected: Head<'a>,
    pub candidate_id: &'a str,
}

/// 针对此操作刚复核的证据。未知一律按 false 处理，心跳和超时不能替代停写证明。
#[derive(Debug, Clone, Copy, Default)]
pub struct RestartProof {
    pub stop_clear: bool,
    pub authorized: bool,
    pub dispatch_and_writes_paused: bool,
    pub all_writers_acknowledged: bool,
    pub transactions_and_replacements_drained: bool,
    pub external_effects_reconciled: bool,
    pub candidate_read_only: bool,
    pub compatible: bool,
    /// 从快照连续重放且摘要核验通过的最后业务水位。
    pub replayed_through: Option<u64>,
    /// 核对队列、占用、收发游标和待发记录。
    pub projections_match: bool,
}

/// 任一条件不满足时不得交权。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartBlock {
    InvalidRequest,
    GenerationExhausted,
    StopOrPermission,
    StaleHead,
    WritersNotStopped,
    UnresolvedEffects,
    CandidateNotReady,
}

impl<'a> Restart<'a> {
    fn target(self) -> Result<Head<'a>, RestartBlock> {
        if ![
            self.operation_id,
            self.expected.instance_id,
            self.candidate_id,
        ]
        .into_iter()
        .all(valid_id)
            || self.candidate_id == self.expected.instance_id
        {
            return Err(RestartBlock::InvalidRequest);
        }
        let generation = self
            .expected
            .generation
            .checked_add(1)
            .ok_or(RestartBlock::GenerationExhausted)?;
        Ok(Head {
            instance_id: self.candidate_id,
            generation,
            ..self.expected
        })
    }
}

/// 返回拟提交的新实例和代次。调用方须在同一事务中按原操作号去重、比对并记录切换。
/// 提交后仍须核验实际占用、重发当前代次凭据并验证旧写入被拒，才可考虑恢复写入。
pub fn plan_restart<'a>(
    request: Restart<'a>,
    current: Head<'_>,
    proof: RestartProof,
) -> Result<Head<'a>, RestartBlock> {
    use RestartBlock::*;
    if !proof.stop_clear || !proof.authorized {
        return Err(StopOrPermission);
    }
    if current != request.expected {
        return Err(StaleHead);
    }
    if !proof.dispatch_and_writes_paused
        || !proof.all_writers_acknowledged
        || !proof.transactions_and_replacements_drained
    {
        return Err(WritersNotStopped);
    }
    if !proof.external_effects_reconciled {
        return Err(UnresolvedEffects);
    }
    if !proof.candidate_read_only
        || !proof.compatible
        || !proof.projections_match
        || proof.replayed_through != Some(current.watermark)
    {
        return Err(CandidateNotReady);
    }
    request.target()
}

/// 确认丢失后，从同一权威账本快照按原操作号查询。缺回执或读取失败归为 Unknown。
#[derive(Debug, Clone, Copy)]
pub enum Lookup<'a> {
    Committed {
        recorded: Restart<'a>,
        receipt_ref: &'a str,
        current: Head<'a>,
    },
    ConfirmedAbsent {
        operation_id: &'a str,
        current: Head<'a>,
        old_eligible: bool,
    },
    Unknown,
}

/// 前端保持停写。只选择只读绑定，不重提操作，也不自动回退。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery<'a> {
    BindNew {
        current: Head<'a>,
        receipt_ref: &'a str,
    },
    DiscardCandidateAndBindOld(Head<'a>),
    Hold,
}

/// 原操作内容、当前实例与代次必须互证。没有确证时两端都保持停写。
pub fn recover_restart<'a>(request: Restart<'a>, lookup: Lookup<'a>) -> Recovery<'a> {
    let Ok(target) = request.target() else {
        return Recovery::Hold;
    };
    match lookup {
        Lookup::Committed {
            recorded,
            receipt_ref,
            current,
        } if recorded == request && current == target && !receipt_ref.trim().is_empty() => {
            Recovery::BindNew {
                current,
                receipt_ref,
            }
        }
        Lookup::ConfirmedAbsent {
            operation_id,
            current,
            old_eligible: true,
        } if operation_id == request.operation_id && current == request.expected => {
            Recovery::DiscardCandidateAndBindOld(current)
        }
        _ => Recovery::Hold,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ManifestError::*;
    use Treatment::*;

    const BASE: SourceItem<'static> = SourceItem {
        id: "base",
        required: true,
        restricted: false,
        depends: &[],
    };
    const EXTRA: SourceItem<'static> = SourceItem {
        id: "extra",
        required: false,
        ..BASE
    };
    const VERIFIED: ManifestRow<'static> = ManifestRow {
        id: BASE.id,
        custodian: "owner",
        treatment: Include {
            mode: Mode::Copy,
            target_ref: "candidate",
            verification: Some(Verification {
                evidence_ref: "check",
                digest: Some("digest"),
            }),
        },
    };
    const SKIP: ManifestRow<'static> = ManifestRow {
        id: EXTRA.id,
        treatment: Exclude {
            reason: "temporary",
        },
        ..VERIFIED
    };

    #[test]
    fn pending_is_neither_verified_nor_excluded() {
        let child = SourceItem {
            id: "child",
            depends: &[BASE.id],
            ..BASE
        };
        let pending = ManifestRow {
            id: child.id,
            treatment: Include {
                mode: Mode::Rebuild,
                target_ref: "copy",
                verification: None,
            },
            ..VERIFIED
        };
        assert_eq!(
            check_manifest(&[BASE, child, EXTRA], &[SKIP, pending, VERIFIED]),
            Ok(ManifestCounts {
                total: 3,
                verified: 1,
                pending: 1,
                excluded: 1
            })
        );
    }

    #[test]
    fn inventory_controls_membership_and_required_items() {
        assert_eq!(check_manifest(&[], &[]), Err(EmptyInventory));
        assert_eq!(check_manifest(&[BASE], &[SKIP]), Err(MissingRow(BASE.id)));
        assert_eq!(
            check_manifest(&[BASE], &[VERIFIED, SKIP]),
            Err(UnknownRow(EXTRA.id))
        );
        assert_eq!(
            check_manifest(&[BASE], &[VERIFIED; 2]),
            Err(DuplicateRow(BASE.id))
        );
        assert_eq!(
            check_manifest(&[BASE; 2], &[VERIFIED]),
            Err(DuplicateSource(BASE.id))
        );
        assert_eq!(
            check_manifest(
                &[BASE],
                &[ManifestRow {
                    id: BASE.id,
                    ..SKIP
                }]
            ),
            Err(InvalidExclusion(BASE.id))
        );
        let no_reason = ManifestRow {
            treatment: Exclude { reason: " " },
            ..SKIP
        };
        assert_eq!(
            check_manifest(&[EXTRA], &[no_reason]),
            Err(InvalidExclusion(EXTRA.id))
        );
    }

    #[test]
    fn dependency_must_precede_item_and_survive_exclusion() {
        let child = SourceItem {
            depends: &[EXTRA.id],
            ..BASE
        };
        for inventory in [[EXTRA, child], [child, EXTRA]] {
            assert_eq!(
                check_manifest(&inventory, &[SKIP, VERIFIED]),
                Err(InvalidDependency {
                    item: BASE.id,
                    dependency: EXTRA.id
                })
            );
        }
        let cycle = SourceItem {
            depends: &[BASE.id],
            ..BASE
        };
        assert!(check_manifest(&[cycle], &[VERIFIED]).is_err());
    }

    #[test]
    fn restricted_items_need_controlled_evidence_without_copying_content() {
        let restricted = SourceItem {
            restricted: true,
            ..BASE
        };
        let reference = |evidence_ref| ManifestRow {
            treatment: Include {
                mode: Mode::Reference,
                target_ref: "controlled",
                verification: Some(Verification {
                    evidence_ref,
                    digest: None,
                }),
            },
            ..VERIFIED
        };
        assert_eq!(
            check_manifest(&[restricted], &[VERIFIED]),
            Err(InvalidTarget(BASE.id))
        );
        assert_eq!(
            check_manifest(&[BASE], &[reference("ok")]),
            Err(InvalidVerification(BASE.id))
        );
        assert_eq!(
            check_manifest(&[restricted], &[reference("")]),
            Err(InvalidVerification(BASE.id))
        );
        assert_eq!(
            check_manifest(&[restricted], &[reference("ok")])
                .unwrap()
                .verified,
            1
        );
    }

    const OLD: Head<'static> = Head {
        instance_id: "old",
        generation: 7,
        watermark: 19,
    };
    const NEW: Head<'static> = Head {
        instance_id: "new",
        generation: 8,
        ..OLD
    };
    const REQUEST: Restart<'static> = Restart {
        operation_id: "restart",
        expected: OLD,
        candidate_id: NEW.instance_id,
    };
    const READY: RestartProof = RestartProof {
        stop_clear: true,
        authorized: true,
        dispatch_and_writes_paused: true,
        all_writers_acknowledged: true,
        transactions_and_replacements_drained: true,
        external_effects_reconciled: true,
        candidate_read_only: true,
        compatible: true,
        replayed_through: Some(OLD.watermark),
        projections_match: true,
    };

    #[test]
    fn restart_advances_generation_only_after_all_checks() {
        assert_eq!(plan_restart(REQUEST, OLD, READY), Ok(NEW));
        for proof in [
            RestartProof {
                stop_clear: false,
                ..READY
            },
            RestartProof {
                authorized: false,
                ..READY
            },
            RestartProof {
                dispatch_and_writes_paused: false,
                ..READY
            },
            RestartProof {
                all_writers_acknowledged: false,
                ..READY
            },
            RestartProof {
                transactions_and_replacements_drained: false,
                ..READY
            },
            RestartProof {
                external_effects_reconciled: false,
                ..READY
            },
            RestartProof {
                candidate_read_only: false,
                ..READY
            },
            RestartProof {
                compatible: false,
                ..READY
            },
            RestartProof {
                replayed_through: None,
                ..READY
            },
            RestartProof {
                replayed_through: Some(18),
                ..READY
            },
            RestartProof {
                projections_match: false,
                ..READY
            },
        ] {
            assert!(plan_restart(REQUEST, OLD, proof).is_err());
        }
    }

    #[test]
    fn stale_heads_reused_instance_and_generation_overflow_block_handover() {
        for current in [
            Head {
                watermark: 20,
                ..OLD
            },
            Head {
                generation: 8,
                ..OLD
            },
            Head {
                instance_id: "other",
                ..OLD
            },
        ] {
            assert_eq!(
                plan_restart(REQUEST, current, READY),
                Err(RestartBlock::StaleHead)
            );
        }
        let same = Restart {
            candidate_id: OLD.instance_id,
            ..REQUEST
        };
        assert_eq!(
            plan_restart(same, OLD, READY),
            Err(RestartBlock::InvalidRequest)
        );
        let expected = Head {
            generation: u64::MAX,
            ..OLD
        };
        assert_eq!(
            plan_restart(
                Restart {
                    expected,
                    ..REQUEST
                },
                expected,
                READY
            ),
            Err(RestartBlock::GenerationExhausted)
        );
    }

    #[test]
    fn lost_reply_reuses_only_the_exact_committed_receipt() {
        let committed = |recorded, current, receipt_ref| Lookup::Committed {
            recorded,
            current,
            receipt_ref,
        };
        assert_eq!(
            recover_restart(REQUEST, committed(REQUEST, NEW, "ack")),
            Recovery::BindNew {
                current: NEW,
                receipt_ref: "ack"
            }
        );
        let changed = Restart {
            candidate_id: "other",
            ..REQUEST
        };
        for lookup in [
            Lookup::Unknown,
            committed(REQUEST, OLD, "ack"),
            committed(REQUEST, NEW, ""),
            committed(changed, NEW, "ack"),
        ] {
            assert_eq!(recover_restart(REQUEST, lookup), Recovery::Hold);
        }
    }

    #[test]
    fn old_instance_requires_authoritative_absence_and_eligibility() {
        let absent = |operation_id, current, old_eligible| Lookup::ConfirmedAbsent {
            operation_id,
            current,
            old_eligible,
        };
        let id = REQUEST.operation_id;
        assert_eq!(
            recover_restart(REQUEST, absent(id, OLD, true)),
            Recovery::DiscardCandidateAndBindOld(OLD)
        );
        for lookup in [
            absent(id, NEW, true),
            absent("other", OLD, true),
            absent(id, OLD, false),
        ] {
            assert_eq!(recover_restart(REQUEST, lookup), Recovery::Hold);
        }
    }
}

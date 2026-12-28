//! 模型策略只给出选择依据。实际派发仍需宿主核对绑定、授权、额度和原操作。
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const CODEX_MODELS: [&str; 2] = ["gpt-6.3-astra", "gpt-6.2-sol"];
const CODEX_EFFORTS: [&str; 3] = ["low", "medium", "high"];
const CODEX_TIERS: [&str; 2] = ["standard", "fast"];
const DEEPSEEK_MODEL: &str = "deepseek-v4-pro";
const PAID_LIMIT: u64 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Preference {
    Auto,
    Codex,
    Deepseek,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    pub allow_deepseek: Option<bool>,
    pub allow_fast: Option<bool>,
    pub prefer: Option<Preference>,
    pub codex_model: Option<String>,
    pub effort: Option<String>,
    pub tier: Option<String>,
    pub max_paid_calls: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Effective {
    pub allow_deepseek: bool,
    pub allow_fast: bool,
    pub prefer: Preference,
    pub codex_model: String,
    pub effort: String,
    pub tier: String,
    pub max_paid_calls: u64,
}

fn validate_options(
    model: Option<&str>,
    effort: Option<&str>,
    tier: Option<&str>,
    allow_fast: Option<bool>,
    max_paid_calls: Option<u64>,
) -> Result<(), &'static str> {
    if model.is_some_and(|v| !CODEX_MODELS.contains(&v)) {
        return Err("不支持此 Codex 模型");
    }
    if effort.is_some_and(|v| !CODEX_EFFORTS.contains(&v)) {
        return Err("不支持此 Codex 推理强度");
    }
    if tier.is_some_and(|v| !CODEX_TIERS.contains(&v)) {
        return Err("不支持此 Codex 服务档位");
    }
    if tier == Some("fast") && allow_fast == Some(false) {
        return Err("策略已禁用快速档");
    }
    if max_paid_calls.is_some_and(|v| v > PAID_LIMIT) {
        return Err("每单最多允许一次 DeepSeek 付费制作");
    }
    Ok(())
}

impl Layer {
    pub fn validate(&self) -> Result<(), &'static str> {
        validate_options(
            self.codex_model.as_deref(),
            self.effort.as_deref(),
            self.tier.as_deref(),
            self.allow_fast,
            self.max_paid_calls,
        )
    }
}

/// 按全局、工程、流程、Sprint、工单依次传入。缺省项继承，显式限制只能收窄。
pub fn resolve(layers: &[Layer]) -> Result<Effective, &'static str> {
    let mut policy = Effective {
        allow_deepseek: true,
        allow_fast: true,
        prefer: Preference::Auto,
        codex_model: CODEX_MODELS[0].into(),
        effort: "medium".into(),
        tier: "standard".into(),
        max_paid_calls: PAID_LIMIT,
    };
    for layer in layers {
        layer.validate()?;
        if !policy.allow_deepseek && layer.allow_deepseek == Some(true) {
            return Err("下级不能重新允许 DeepSeek");
        }
        if !policy.allow_fast
            && (layer.allow_fast == Some(true) || layer.tier.as_deref() == Some("fast"))
        {
            return Err("下级不能重新允许快速档");
        }
        if layer
            .max_paid_calls
            .is_some_and(|n| n > policy.max_paid_calls)
        {
            return Err("下级不能提高付费次数上限");
        }
        policy.allow_deepseek = layer.allow_deepseek.unwrap_or(policy.allow_deepseek);
        policy.allow_fast = layer.allow_fast.unwrap_or(policy.allow_fast);
        policy.max_paid_calls = layer.max_paid_calls.unwrap_or(policy.max_paid_calls);
        policy.prefer = layer.prefer.unwrap_or(policy.prefer);
        if let Some(model) = &layer.codex_model {
            policy.codex_model.clone_from(model);
        }
        if let Some(effort) = &layer.effort {
            policy.effort.clone_from(effort);
        }
        if let Some(tier) = &layer.tier {
            policy.tier.clone_from(tier);
        } else if layer.allow_fast == Some(false) {
            // 本层禁用快速档时，继承的快速偏好随之失效。
            policy.tier = "standard".into();
        }
    }
    Ok(policy)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Role {
    Make,
    Revise,
    Check,
    Review,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Complexity {
    Simple,
    Complex,
}

/// 由宿主从有效授权和在途记录中取得。paid_left 是当前可用的付费次数。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conditions {
    pub role: Role,
    pub complexity: Complexity,
    pub paid_left: u64,
    pub deepseek_ready: bool,
    pub codex_ready: bool,
    pub allow_failover: bool,
    pub uncertain: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    pub executor: String,
    pub model: String,
    pub effort: String,
    pub tier: String,
    pub reason: String,
    pub fallback: bool,
}

pub fn select(policy: &Effective, facts: Conditions) -> Result<Pick, &'static str> {
    if facts.uncertain {
        return Err("原操作结果未决，请先核对原件");
    }
    if !facts.codex_ready {
        return Err("Codex 不可用，无法保证复核");
    }
    // Effective 也可从持久记录反序列化，使用前复核可执行参数。
    validate_options(
        Some(&policy.codex_model),
        Some(&policy.effort),
        Some(&policy.tier),
        Some(policy.allow_fast),
        Some(policy.max_paid_calls),
    )?;
    let codex = |reason: &str, fallback| Pick {
        executor: "codex".into(),
        model: policy.codex_model.clone(),
        effort: policy.effort.clone(),
        tier: policy.tier.clone(),
        reason: reason.into(),
        fallback,
    };
    let paid = policy.allow_deepseek && policy.max_paid_calls > 0 && facts.paid_left > 0;
    let reason = match facts.role {
        Role::Revise => return Ok(codex("修订由 Codex 负责", false)),
        Role::Check => return Ok(codex("自检由 Codex 负责", false)),
        Role::Review => return Ok(codex("独验由 Codex 负责", false)),
        Role::Make => match policy.prefer {
            Preference::Codex => return Ok(codex("已指定 Codex 制作", false)),
            Preference::Auto if facts.complexity == Complexity::Complex => {
                return Ok(codex("复杂任务优先由 Codex 制作", false));
            }
            Preference::Auto if !paid => {
                return Ok(codex("无可用付费授权，由 Codex 制作", false));
            }
            Preference::Deepseek if !paid => return Err("策略或授权不允许 DeepSeek 付费制作"),
            Preference::Auto => "简单任务优先由 DeepSeek 制作",
            Preference::Deepseek => "已指定 DeepSeek 制作",
        },
    };
    if !facts.deepseek_ready {
        if facts.allow_failover {
            return Ok(codex("DeepSeek 不可用，按授权切换到 Codex", true));
        }
        return Err("DeepSeek 不可用，未获切换授权");
    }
    Ok(Pick {
        executor: "deepseek-harness".into(),
        model: DEEPSEEK_MODEL.into(),
        effort: "off".into(),
        tier: "standard".into(),
        reason: reason.into(),
        fallback: false,
    })
}

/// 静态能力目录，不代表已登录、余额可用或已取得派发许可。
pub fn catalog() -> Value {
    json!([
        {
            "executor": "codex",
            "models": CODEX_MODELS,
            "roles": [Role::Make, Role::Revise, Role::Check, Role::Review],
            "efforts": CODEX_EFFORTS,
            "tiers": CODEX_TIERS,
            "account": "已绑定的本机 Codex CLI 登录账户",
            "metering": "每阶段单独预扣一次，实际用量以账户记录为准",
            "limits": "受通道授权、订阅额度及期限限制，快速档另受策略限制"
        },
        {
            "executor": "deepseek-harness",
            "models": [DEEPSEEK_MODEL],
            "roles": [Role::Make],
            "efforts": ["off"],
            "tiers": ["standard"],
            "account": "本机 DeepSeek Harness 登录账户（deepseek-account）",
            "metering": "按付费请求预扣，按回执记录 token 用量，费用以账户账单为准",
            "limits": "每单最多一次显式授权的文本制作，须有 Codex 复核，不自动重发",
            "max_paid_calls": PAID_LIMIT
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, to_value};

    const READY: Conditions = Conditions {
        role: Role::Make,
        complexity: Complexity::Simple,
        paid_left: 1,
        deepseek_ready: true,
        codex_ready: true,
        allow_failover: false,
        uncertain: false,
    };

    fn layer(v: Value) -> Layer {
        from_value(v).unwrap()
    }

    #[test]
    fn empty_policy_sets_ceilings_without_granting_paid_calls() {
        assert_eq!(layer(json!({})), Layer::default());
        let policy = resolve(&[]).unwrap();
        assert_eq!(resolve(&[Layer::default()]).unwrap(), policy);
        assert!(policy.allow_deepseek && policy.allow_fast);
        assert_eq!(policy.prefer, Preference::Auto);
        assert_eq!(policy.max_paid_calls, 1);
        let pick = select(
            &policy,
            Conditions {
                paid_left: 0,
                ..READY
            },
        )
        .unwrap();
        assert_eq!(pick.executor, "codex");
        assert_eq!(pick.model, "gpt-6.3-astra");
        assert_eq!(pick.effort, "medium");
        assert_eq!(pick.tier, "standard");
        assert!(!pick.fallback);
    }

    #[test]
    fn five_layers_inherit_fields_and_override_preferences() {
        let policy = resolve(&[
            layer(json!({"prefer":"deepseek", "tier":"fast", "effort":"high"})),
            layer(json!({"codex_model":"gpt-6.2-sol"})),
            layer(json!({"prefer":"auto", "allow_deepseek":false})),
            layer(json!({"max_paid_calls":0, "effort":"low"})),
            layer(json!({"prefer":"codex", "allow_fast":false})),
        ])
        .unwrap();
        assert!(!policy.allow_deepseek && !policy.allow_fast);
        assert_eq!(policy.max_paid_calls, 0);
        assert_eq!(policy.prefer, Preference::Codex);
        let pick = select(&policy, READY).unwrap();
        assert_eq!(pick.model, "gpt-6.2-sol");
        assert_eq!(pick.effort, "low");
        assert_eq!(pick.tier, "standard");
    }

    #[test]
    fn limits_cannot_be_reopened_even_across_empty_layers() {
        let restricted =
            layer(json!({"allow_deepseek":false,"allow_fast":false,"max_paid_calls":0}));
        assert!(resolve(&[restricted.clone(), restricted.clone()]).is_ok());
        for change in [
            json!({"allow_deepseek":true}),
            json!({"allow_fast":true}),
            json!({"tier":"fast"}),
            json!({"max_paid_calls":1}),
        ] {
            assert!(resolve(&[restricted.clone(), Layer::default(), layer(change)]).is_err());
        }
    }

    #[test]
    fn unsupported_values_fail_before_override_and_after_deserialization() {
        let valid = layer(json!({
            "effort": "low",
            "tier": "standard",
            "codex_model": "gpt-6.2-sol",
            "max_paid_calls": 0
        }));
        for invalid in [
            json!({"codex_model":"deepseek-v4-pro"}),
            json!({"effort":"off"}),
            json!({"tier":"priority"}),
            json!({"tier":"fast","allow_fast":false}),
            json!({"max_paid_calls":2}),
        ] {
            let bad = layer(invalid.clone());
            assert!(bad.validate().is_err());
            assert!(resolve(&[bad, valid.clone()]).is_err());
            let mut saved = to_value(resolve(&[]).unwrap()).unwrap();
            for (key, value) in invalid.as_object().unwrap() {
                saved[key] = value.clone();
            }
            assert!(select(&from_value(saved).unwrap(), READY).is_err());
        }
    }

    #[test]
    fn only_simple_auto_or_explicit_deepseek_uses_paid_maker() {
        let complex = Conditions {
            complexity: Complexity::Complex,
            ..READY
        };
        for (prefer, facts, paid) in [
            ("auto", READY, true),
            ("auto", complex, false),
            ("codex", READY, false),
            ("codex", complex, false),
            ("deepseek", READY, true),
            ("deepseek", complex, true),
        ] {
            let policy = resolve(&[layer(
                json!({"prefer":prefer,"effort":"high","tier":"fast"}),
            )])
            .unwrap();
            let pick = select(&policy, facts).unwrap();
            assert!(!pick.fallback && !pick.reason.is_empty());
            if paid {
                assert_eq!(pick.executor, "deepseek-harness");
                assert_eq!(pick.model, "deepseek-v4-pro");
                assert_eq!(pick.effort, "off");
                assert_eq!(pick.tier, "standard");
            } else {
                assert_eq!(pick.executor, "codex");
                assert_eq!(pick.effort, "high");
                assert_eq!(pick.tier, "fast");
            }
        }
    }

    #[test]
    fn policy_cap_permission_and_live_balance_each_gate_paid_calls() {
        for (limits, paid_left) in [
            (json!({"allow_deepseek":false}), 1),
            (json!({"max_paid_calls":0}), 1),
            (json!({}), 0),
        ] {
            let mut policy = resolve(&[layer(limits)]).unwrap();
            let facts = Conditions {
                paid_left,
                allow_failover: true,
                ..READY
            };
            let pick = select(&policy, facts).unwrap();
            assert_eq!(pick.executor, "codex");
            assert!(!pick.fallback);
            policy.prefer = Preference::Deepseek;
            assert!(select(&policy, facts).is_err());
        }
    }

    #[test]
    fn unavailable_maker_requires_explicit_failover() {
        let offline = Conditions {
            deepseek_ready: false,
            ..READY
        };
        for prefer in [Preference::Auto, Preference::Deepseek] {
            let mut policy = resolve(&[]).unwrap();
            policy.prefer = prefer;
            assert!(select(&policy, offline).is_err());
            let pick = select(
                &policy,
                Conditions {
                    allow_failover: true,
                    ..offline
                },
            )
            .unwrap();
            assert_eq!(pick.executor, "codex");
            assert!(pick.fallback);
        }
    }

    #[test]
    fn all_roles_need_clear_operations_and_available_codex() {
        let policy = resolve(&[layer(json!({"prefer":"deepseek"}))]).unwrap();
        for role in [Role::Make, Role::Revise, Role::Check, Role::Review] {
            let facts = Conditions {
                role,
                allow_failover: true,
                ..READY
            };
            let pending = Conditions {
                uncertain: true,
                ..facts
            };
            let no_reviewer = Conditions {
                codex_ready: false,
                ..facts
            };
            assert!(select(&policy, pending).is_err());
            assert!(select(&policy, no_reviewer).is_err());
            if role != Role::Make {
                for paid_left in [0, 1] {
                    let pick = select(&policy, Conditions { paid_left, ..facts }).unwrap();
                    assert_eq!(pick.executor, "codex");
                    assert!(!pick.fallback);
                }
            }
        }
    }

    #[test]
    fn wire_is_strict_and_catalog_matches_eligible_roles() {
        fn strict<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
            value: T,
        ) {
            let mut data = to_value(&value).unwrap();
            assert_eq!(from_value::<T>(data.clone()).unwrap(), value);
            data["override"] = json!(true);
            assert!(from_value::<T>(data).is_err());
        }
        let policy = resolve(&[]).unwrap();
        strict(Layer::default());
        strict(READY);
        strict(select(&policy, READY).unwrap());
        strict(policy);
        assert!(from_value::<Layer>(json!({"prefer":"DeepSeek"})).is_err());
        assert!(from_value::<Layer>(json!({"max_paid_calls":-1})).is_err());
        let providers = catalog();
        assert_eq!(
            providers[0]["roles"],
            json!(["make", "revise", "check", "review"])
        );
        assert_eq!(providers[1]["roles"], json!(["make"]));
        assert_eq!(providers[1]["max_paid_calls"], 1);
    }
}

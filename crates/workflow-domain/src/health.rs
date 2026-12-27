//! 仅处理宿主已核实的两轮观测摘要，不执行唤醒。原始证据核验留在宿主侧。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Idle,
    NotLoaded,
    Busy,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advice {
    Hold,
    CheckOriginalBinding,
    CheckResumeEligibility,
}

/// 未决、停令、身份不明、过期或在途时，调用方必须传入 false。
pub fn observe(clear_to_check: bool, rounds: [Presence; 2]) -> Advice {
    use Presence::*;
    match (clear_to_check, rounds) {
        (true, [NotLoaded, NotLoaded]) => Advice::CheckOriginalBinding,
        (true, [Idle, Idle]) => Advice::CheckResumeEligibility,
        _ => Advice::Hold,
    }
}

#[cfg(test)]
mod tests {
    use super::{Advice::*, Presence::*, observe};

    #[test]
    fn unloaded_is_never_idle() {
        assert_eq!(observe(true, [NotLoaded, NotLoaded]), CheckOriginalBinding);
        assert_eq!(observe(true, [NotLoaded, Idle]), Hold);
        assert_eq!(observe(false, [Idle, Idle]), Hold);
        assert_eq!(observe(true, [Busy, Idle]), Hold);
        assert_eq!(observe(true, [Idle, Idle]), CheckResumeEligibility);
    }
}

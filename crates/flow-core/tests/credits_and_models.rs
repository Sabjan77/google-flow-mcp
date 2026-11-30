use flow_core::{
    ChargeState, CorrectionPlan, CorrectionStrategy, DefectKind, FlowError, ModelCatalog,
    NextAction, SpendPolicy, VisualDefect,
};

#[test]
fn rejects_generation_when_quote_exceeds_max_credits() {
    let catalog = ModelCatalog::default();
    let quote = catalog.quote("omni-1.2", 15, "720p").unwrap();
    assert_eq!(quote.estimated_credits, 45);

    let policy = SpendPolicy {
        no_spend: false,
        default_max_credits: 30,
    };
    let err = policy.authorize(&quote, None, Some(("acct@example.com", 100))).unwrap_err();
    assert!(matches!(
        err,
        FlowError::CreditCapExceeded {
            quoted: 45,
            max_allowed: 30
        }
    ));
    assert_eq!(err.charge_state(), ChargeState::No);
    assert_eq!(err.next_action(), NextAction::Abort);
}

#[test]
fn no_spend_blocks_video_but_allows_zero_credit_image() {
    let catalog = ModelCatalog::default();
    let policy = SpendPolicy {
        no_spend: true,
        default_max_credits: 30,
    };

    let vid_quote = catalog.quote("veo-lite", 5, "720p").unwrap();
    assert!(matches!(
        policy.authorize(&vid_quote, None, None),
        Err(FlowError::SpendLockout(_))
    ));

    let img_quote = catalog.quote("nano2", 0, "1080p").unwrap();
    assert_eq!(img_quote.estimated_credits, 0);
    assert!(policy.authorize(&img_quote, None, None).is_ok());
}

#[test]
fn surgical_trim_and_extend_chosen_when_defect_is_late_in_clip() {
    let defect = VisualDefect {
        kind: DefectKind::CharacterDrift,
        start_sec: 4.5,
        end_sec: 6.0,
        grid_tile: Some("R2C2".into()),
        observation: "Subject jacket color shifts from navy to red at 4.5s".into(),
        desired_fix: "Keep navy jacket consistent through end of shot".into(),
    };
    let plan = CorrectionPlan::formulate("clip_001", 8.0, &defect);
    assert_eq!(plan.strategy, CorrectionStrategy::TrimAndExtend);
    assert_eq!(plan.cut_at_sec, Some(4.15));
    assert_eq!(plan.regenerate_duration_secs, 4);
}

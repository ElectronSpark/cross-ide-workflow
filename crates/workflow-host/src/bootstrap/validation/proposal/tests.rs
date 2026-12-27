use super::*;

#[test]
fn pinned_suite_and_allowed_supplements() {
    let all = CHECKS.map(String::from);
    assert_eq!(cost(&all, &all, 3), Some(3));
    assert_eq!(cost(&all, &all, 2), None);
    assert_eq!(cost(&all[..1], &all[1..], 3), None);
    assert_eq!(cost(&[], &all, 3), None);
    assert_eq!(cost(&[], &[], 0), Some(0));
    assert_eq!(cost(&["approval".into(), "approval".into()], &all, 3), None);
    assert_eq!(cost(&["gui".into()], &all, 3), None);
    let two = vec!["scope".to_string(), "test".to_string()];
    assert!(freeze_cost(&[("scope".into(), 1)], &two, &two, 2).is_none());
    assert!(
        freeze_cost(
            &[("scope".into(), u64::MAX), ("test".into(), 1)],
            &two,
            &two,
            u64::MAX
        )
        .is_none()
    );
}

#[test]
fn duplicate_keys_and_embedded_authority_cannot_be_frozen() {
    for request in [
        r#"{"body":{"op":"freeze","job":1,"job":2,"budget":0,"checks":[],"preview":"x","until":9,"reason":"r"}}"#,
        r#"{"body":{"op":"freeze","job":1,"budget":0,"checks":[],"preview":"x","until":9,"reason":"r","allowed":[]}}"#,
    ] {
        assert!(check_call(request.as_bytes()).is_err());
    }
}

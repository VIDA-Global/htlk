use super::*;

#[test]
fn only_nested_observations_can_be_optional_and_never_exceed_their_population() {
    let policy = InferencePolicy::default();
    let limits = Limits::default();
    let check = |path, present, total| {
        let mut budget = Budget::new(&policy);
        budget.selected_samples = 2;
        let observation = object(vec![
            ("present", Value::Integer(present)),
            ("total", Value::Integer(total)),
            ("types", object(vec![("integer", Value::Integer(present))])?),
        ])?;
        check_observation(path, &observation, &limits, &mut budget)
    };
    check("", 2, 2).unwrap();
    check("/optional", 1, 2).unwrap();
    check("/required", 2, 2).unwrap();
    for (path, present, total) in [
        ("", 1, 2),
        ("", 2, 3),
        ("/optional", 2, 1),
        ("/optional", 1, policy.limits.nodes as i64 + 1),
    ] {
        assert!(matches!(
            check(path, present, total),
            Err(E::Shape("observation presence"))
        ));
    }
}

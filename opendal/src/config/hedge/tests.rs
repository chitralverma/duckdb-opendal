use super::*;

fn parse(values: &[(&str, &str)]) -> Result<HedgeConfig, String> {
    HedgeConfig::parse(
        values
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
    )
}

#[test]
fn shows_the_effective_stat_and_read_delays() {
    for (set, shown) in [
        (
            (STAT_DELAY, "1s"),
            [(DELAY, "2s"), (STAT_DELAY, "1s"), (READ_DELAY, "2s")],
        ),
        (
            (READ_DELAY, "3s"),
            [(DELAY, "2s"), (STAT_DELAY, "2s"), (READ_DELAY, "3s")],
        ),
    ] {
        let config = parse(&[(DELAY, "2s"), set]).unwrap();
        let mut options = Options::default();
        let _ = config.apply(
            Operator::new(opendal::services::Memory::default()).unwrap(),
            &mut options,
        );
        let delays: Vec<(&str, &str)> = options
            .0
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .filter(|(key, _)| key.ends_with(DELAY))
            .collect();
        assert_eq!(delays, shown, "{set:?}");
    }
}

#[test]
fn max_hedges_is_from_one_to_three() {
    for (value, accepted) in [("0", false), ("1", true), ("3", true), ("4", false)] {
        assert_eq!(parse(&[(MAX_HEDGES, value)]).is_ok(), accepted, "{value}");
    }
}

fn operations(value: &str) -> Result<String, String> {
    parse(&[(OPERATIONS, value)]).map(|config| config.operations.to_string())
}

#[test]
fn operations_take_stat_and_read_in_any_order() {
    for (value, parsed) in [
        ("stat", "stat"),
        ("read", "read"),
        ("read,stat", "stat,read"),
        (" stat , read ", "stat,read"),
    ] {
        assert_eq!(operations(value).as_deref(), Ok(parsed), "{value:?}");
    }
}

#[test]
fn operations_reject_unknown_empty_and_repeated_entries() {
    for value in [
        "write",
        "Stat",
        "stat read",
        "",
        "stat,",
        "stat,,read",
        "read,read",
    ] {
        assert!(operations(value).is_err(), "accepted {value:?}");
    }
}

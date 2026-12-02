use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};
use std::ops::RangeInclusive;
use std::time::Duration;

use opendal::layers::HedgeLayer;
use opendal::Operator;

use super::value::{invalid, unknown, HumanDuration};
use super::{Options, Section, ENABLED};

const DELAY: &str = "delay";
const DEFAULT_DELAY: HumanDuration = HumanDuration::new(Duration::from_secs(5));
const STAT_DELAY: &str = "stat_delay";
const READ_DELAY: &str = "read_delay";
const MAX_HEDGES: &str = "max_hedges";
const DEFAULT_MAX_HEDGES: usize = 1;
const MAX_HEDGES_RANGE: RangeInclusive<usize> = 1..=3;
const OPERATIONS: &str = "operations";
const DEFAULT_OPERATIONS: Operations = Operations {
    stat: true,
    read: true,
};
const STAT: &str = "stat";
const READ: &str = "read";

pub(super) const SECTION: Section = Section {
    name: c"hedge",
    parameter: c"hedge_config",
    description: c"Global OpenDAL hedging options.",
    keys: &[
        ENABLED, DELAY, STAT_DELAY, READ_DELAY, MAX_HEDGES, OPERATIONS,
    ],
};

/// The operations that get a hedge when they are slow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Operations {
    stat: bool,
    read: bool,
}

impl Operations {
    /// Parse a comma-separated list that names `stat` and `read` at most once each.
    fn parse(value: &str) -> Result<Self, String> {
        let error = || {
            invalid(
                SECTION.key(),
                OPERATIONS,
                value,
                "expected a comma-separated list of stat and read, each at most once",
            )
        };
        let mut operations = Self {
            stat: false,
            read: false,
        };
        for entry in value.split(',').map(str::trim) {
            let listed = match entry {
                STAT => &mut operations.stat,
                READ => &mut operations.read,
                _ => return Err(error()),
            };
            if std::mem::replace(listed, true) {
                return Err(error());
            }
        }
        Ok(operations)
    }
}

impl Display for Operations {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = [(self.stat, STAT), (self.read, READ)]
            .into_iter()
            .filter_map(|(listed, name)| listed.then_some(name))
            .collect();
        f.write_str(&names.join(","))
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HedgeConfig {
    /// Wait before each hedge of an operation without its own delay.
    delay: HumanDuration,
    stat_delay: HumanDuration,
    read_delay: HumanDuration,
    /// Maximum hedges for one request.
    max_hedges: usize,
    operations: Operations,
}

impl HedgeConfig {
    pub(crate) fn parse(values: BTreeMap<String, String>) -> Result<Self, String> {
        let section = SECTION.key();
        let mut delay = DEFAULT_DELAY;
        let (mut stat_delay, mut read_delay) = (None, None);
        let mut max_hedges = DEFAULT_MAX_HEDGES;
        let mut operations = DEFAULT_OPERATIONS;
        for (key, value) in values {
            let duration = || HumanDuration::parse_positive(section, &key, &value);
            match key.as_str() {
                DELAY => delay = duration()?,
                STAT_DELAY => stat_delay = Some(duration()?),
                READ_DELAY => read_delay = Some(duration()?),
                MAX_HEDGES => {
                    max_hedges = value
                        .parse()
                        .ok()
                        .filter(|count| MAX_HEDGES_RANGE.contains(count))
                        .ok_or_else(|| {
                            let expected = format!(
                                "expected an integer from {} to {}",
                                MAX_HEDGES_RANGE.start(),
                                MAX_HEDGES_RANGE.end()
                            );
                            invalid(section, &key, &value, &expected)
                        })?
                }
                OPERATIONS => operations = Operations::parse(&value)?,
                _ => return Err(unknown(SECTION, &key)),
            }
        }
        Ok(Self {
            delay,
            stat_delay: stat_delay.unwrap_or(delay),
            read_delay: read_delay.unwrap_or(delay),
            max_hedges,
            operations,
        })
    }

    pub(crate) fn apply(&self, op: Operator, options: &mut Options) -> Operator {
        options.set(DELAY, self.delay);
        options.set(STAT_DELAY, self.stat_delay);
        options.set(READ_DELAY, self.read_delay);
        options.set(MAX_HEDGES, self.max_hedges);
        options.set(OPERATIONS, self.operations);
        let mut layer = HedgeLayer::new()
            .with_stat_delay(self.stat_delay.get())
            .with_read_delay(self.read_delay.get())
            .with_max_hedges(self.max_hedges);
        if !self.operations.stat {
            layer = layer.without_stat_hedge();
        }
        if !self.operations.read {
            layer = layer.without_read_hedge();
        }
        op.layer(layer)
    }
}

#[cfg(test)]
mod tests {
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
}

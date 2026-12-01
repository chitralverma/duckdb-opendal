use std::collections::BTreeMap;

use opendal::layers::RetryLayer;
use opendal::Operator;

use super::value::{boolean, float, invalid, unknown, usize_value, HumanDuration};
use super::{Options, Section, ENABLED};

const MAX_TIMES: &str = "max_times";
const FACTOR: &str = "factor";
const JITTER: &str = "jitter";
const MIN_DELAY: &str = "min_delay";
const MAX_DELAY: &str = "max_delay";

pub(super) const SECTION: Section = Section {
    name: c"retry",
    parameter: c"retry_config",
    description: c"Global OpenDAL retry options.",
    keys: &[ENABLED, MAX_TIMES, FACTOR, JITTER, MIN_DELAY, MAX_DELAY],
};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RetryConfig {
    /// Maximum retries after the initial attempt.
    max_times: Option<usize>,
    /// Exponential backoff multiplier (finite and >= 1).
    factor: Option<f32>,
    /// Add random delay before each retry.
    jitter: bool,
    /// Lower bound for retry delay.
    min_delay: Option<HumanDuration>,
    /// Upper bound for retry delay.
    max_delay: Option<HumanDuration>,
}

impl RetryConfig {
    pub(crate) fn parse(values: BTreeMap<String, String>) -> Result<Self, String> {
        let section = SECTION.key();
        let mut config = Self::default();
        for (key, value) in values {
            match key.as_str() {
                MAX_TIMES => config.max_times = Some(usize_value(section, &key, &value)?),
                FACTOR => {
                    let factor = float(section, &key, &value)?;
                    if !factor.is_finite() || factor < 1.0 {
                        return Err(invalid(
                            section,
                            &key,
                            &value,
                            "expected a finite number >= 1",
                        ));
                    }
                    config.factor = Some(factor);
                }
                JITTER => config.jitter = boolean(section, &key, &value)?,
                MIN_DELAY => config.min_delay = Some(HumanDuration::parse(section, &key, &value)?),
                MAX_DELAY => config.max_delay = Some(HumanDuration::parse(section, &key, &value)?),
                _ => return Err(unknown(SECTION, &key)),
            }
        }
        if matches!((config.min_delay, config.max_delay), (Some(min), Some(max)) if min > max) {
            return Err(format!(
                "{section}.{MIN_DELAY} must not exceed {section}.{MAX_DELAY}"
            ));
        }
        Ok(config)
    }

    pub(crate) fn apply(&self, op: Operator, options: &mut Options) -> Operator {
        let mut layer = RetryLayer::new();
        if let Some(value) = self.max_times {
            layer = layer.with_max_times(value);
            options.set(MAX_TIMES, value);
        }
        if let Some(value) = self.factor {
            layer = layer.with_factor(value);
            options.set(FACTOR, value);
        }
        if self.jitter {
            layer = layer.with_jitter();
            options.set(JITTER, true);
        }
        if let Some(value) = self.min_delay {
            layer = layer.with_min_delay(value.get());
            options.set(MIN_DELAY, value);
        }
        if let Some(value) = self.max_delay {
            layer = layer.with_max_delay(value.get());
            options.set(MAX_DELAY, value);
        }
        op.layer(layer)
    }
}

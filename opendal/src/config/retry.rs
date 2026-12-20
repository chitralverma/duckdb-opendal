use std::collections::BTreeMap;
use std::time::Duration;

use opendal::layers::RetryLayer;
use opendal::Operator;

use crate::metrics::{Metrics, RetryEvents};

use super::value::{boolean, float, invalid, unknown, usize_value, HumanDuration};
use super::{Options, Section, ENABLED};

const MAX_TIMES: &str = "max_times";
const DEFAULT_MAX_TIMES: usize = 3;
const FACTOR: &str = "factor";
const DEFAULT_FACTOR: f32 = 4.0;
const JITTER: &str = "jitter";
const DEFAULT_JITTER: bool = true;
const MIN_DELAY: &str = "min_delay";
const DEFAULT_MIN_DELAY: HumanDuration = HumanDuration::new(Duration::from_millis(100));
const MAX_DELAY: &str = "max_delay";
const DEFAULT_MAX_DELAY: HumanDuration = HumanDuration::new(Duration::from_secs(10));

pub(super) const SECTION: Section = Section {
    name: c"retry",
    parameter: c"retry_config",
    description: c"Global OpenDAL retry options.",
    keys: &[ENABLED, MAX_TIMES, FACTOR, JITTER, MIN_DELAY, MAX_DELAY],
    selects_cache_folder: false,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct RetryConfig {
    /// Maximum retries after the initial attempt.
    max_times: usize,
    /// Exponential backoff multiplier (finite and >= 1).
    factor: f32,
    /// Add random delay before each retry.
    jitter: bool,
    /// Lower bound for retry delay.
    min_delay: HumanDuration,
    /// Upper bound for retry delay.
    max_delay: HumanDuration,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_times: DEFAULT_MAX_TIMES,
            factor: DEFAULT_FACTOR,
            jitter: DEFAULT_JITTER,
            min_delay: DEFAULT_MIN_DELAY,
            max_delay: DEFAULT_MAX_DELAY,
        }
    }
}

impl RetryConfig {
    pub(crate) fn parse(values: BTreeMap<String, String>) -> Result<Self, String> {
        let section = SECTION.key();
        let mut config = Self::default();
        let (mut min_delay, mut max_delay) = (None, None);
        for (key, value) in values {
            match key.as_str() {
                MAX_TIMES => config.max_times = usize_value(section, &key, &value)?,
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
                    config.factor = factor;
                }
                JITTER => config.jitter = boolean(section, &key, &value)?,
                MIN_DELAY => {
                    min_delay = Some(HumanDuration::parse_positive(section, &key, &value)?)
                }
                MAX_DELAY => {
                    max_delay = Some(HumanDuration::parse_positive(section, &key, &value)?)
                }
                _ => return Err(unknown(SECTION, &key)),
            }
        }
        (config.min_delay, config.max_delay) = match (min_delay, max_delay) {
            (Some(min), Some(max)) if min > max => {
                return Err(format!(
                    "{section}.{MIN_DELAY} must not exceed {section}.{MAX_DELAY}"
                ))
            }
            (Some(min), Some(max)) => (min, max),
            (Some(min), None) => (min, min.max(DEFAULT_MAX_DELAY)),
            (None, Some(max)) => (DEFAULT_MIN_DELAY.min(max), max),
            (None, None) => (DEFAULT_MIN_DELAY, DEFAULT_MAX_DELAY),
        };
        Ok(config)
    }

    pub(crate) fn apply(
        &self,
        op: Operator,
        scheme: &str,
        metrics: Option<Metrics>,
        options: &mut Options,
    ) -> Operator {
        options.set(MAX_TIMES, self.max_times);
        options.set(FACTOR, self.factor);
        options.set(JITTER, self.jitter);
        options.set(MIN_DELAY, self.min_delay);
        options.set(MAX_DELAY, self.max_delay);
        let mut layer = RetryLayer::new()
            .with_max_times(self.max_times)
            .with_factor(self.factor)
            .with_min_delay(self.min_delay.get())
            .with_max_delay(self.max_delay.get())
            .with_notify(RetryEvents {
                metrics,
                scheme: scheme.into(),
            });
        if self.jitter {
            layer = layer.with_jitter();
        }
        op.layer(layer)
    }
}

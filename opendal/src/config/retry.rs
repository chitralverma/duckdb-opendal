use std::collections::BTreeMap;

use opendal::layers::RetryLayer;
use opendal::Operator;

use super::value::{boolean, float, invalid, unknown, usize_value, HumanDuration};
use super::{Options, Section};

pub(super) const SECTION: Section = Section {
    name: c"retry",
    parameter: c"retry_config",
    description: c"Global OpenDAL retry options.",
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
                "max_times" => config.max_times = Some(usize_value(section, &key, &value)?),
                "factor" => {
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
                "jitter" => config.jitter = boolean(section, &key, &value)?,
                "min_delay" => {
                    config.min_delay = Some(HumanDuration::parse(section, &key, &value)?)
                }
                "max_delay" => {
                    config.max_delay = Some(HumanDuration::parse(section, &key, &value)?)
                }
                _ => return Err(unknown(section, &key)),
            }
        }
        if matches!((config.min_delay, config.max_delay), (Some(min), Some(max)) if min > max) {
            return Err(format!(
                "{section}.min_delay must not exceed {section}.max_delay"
            ));
        }
        Ok(config)
    }

    pub(crate) fn apply(&self, op: Operator, options: &mut Options) -> Operator {
        let mut layer = RetryLayer::new();
        if let Some(value) = self.max_times {
            layer = layer.with_max_times(value);
            options.set("max_times", value);
        }
        if let Some(value) = self.factor {
            layer = layer.with_factor(value);
            options.set("factor", value);
        }
        if self.jitter {
            layer = layer.with_jitter();
            options.set("jitter", true);
        }
        if let Some(value) = self.min_delay {
            layer = layer.with_min_delay(value.get());
            options.set("min_delay", value);
        }
        if let Some(value) = self.max_delay {
            layer = layer.with_max_delay(value.get());
            options.set("max_delay", value);
        }
        op.layer(layer)
    }
}

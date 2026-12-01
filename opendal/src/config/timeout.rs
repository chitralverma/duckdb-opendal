use std::collections::BTreeMap;

use opendal::layers::TimeoutLayer;
use opendal::Operator;

use super::value::{invalid, unknown, HumanDuration};
use super::{Options, Section, ENABLED};

const OPERATION_TIMEOUT: &str = "operation_timeout";
const IO_TIMEOUT: &str = "io_timeout";

pub(super) const SECTION: Section = Section {
    name: c"timeout",
    parameter: c"timeout_config",
    description: c"Global OpenDAL timeout options.",
    keys: &[ENABLED, OPERATION_TIMEOUT, IO_TIMEOUT],
};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TimeoutConfig {
    /// Timeout for control operations such as stat/delete.
    operation_timeout: Option<HumanDuration>,
    /// Timeout for I/O operations and body methods.
    io_timeout: Option<HumanDuration>,
}

impl TimeoutConfig {
    pub(crate) fn parse(values: BTreeMap<String, String>) -> Result<Self, String> {
        let section = SECTION.key();
        let mut config = Self::default();
        for (key, value) in values {
            let parsed = HumanDuration::parse(section, &key, &value)?;
            if parsed.is_zero() {
                return Err(invalid(section, &key, &value, "duration must be positive"));
            }
            match key.as_str() {
                OPERATION_TIMEOUT => config.operation_timeout = Some(parsed),
                IO_TIMEOUT => config.io_timeout = Some(parsed),
                _ => return Err(unknown(SECTION, &key)),
            }
        }
        Ok(config)
    }

    pub(crate) fn apply(&self, op: Operator, options: &mut Options) -> Operator {
        let mut layer = TimeoutLayer::new();
        if let Some(value) = self.operation_timeout {
            layer = layer.with_timeout(value.get());
            options.set(OPERATION_TIMEOUT, value);
        }
        if let Some(value) = self.io_timeout {
            layer = layer.with_io_timeout(value.get());
            options.set(IO_TIMEOUT, value);
        }
        op.layer(layer)
    }
}

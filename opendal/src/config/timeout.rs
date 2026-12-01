use std::collections::BTreeMap;
use std::time::Duration;

use opendal::layers::TimeoutLayer;
use opendal::Operator;

use super::value::{invalid, unknown, HumanDuration};
use super::{Options, Section, ENABLED};

const OPERATION_TIMEOUT: &str = "operation_timeout";
const DEFAULT_OPERATION_TIMEOUT: HumanDuration = HumanDuration::new(Duration::from_secs(30));
const IO_TIMEOUT: &str = "io_timeout";
const DEFAULT_IO_TIMEOUT: HumanDuration = HumanDuration::new(Duration::from_secs(120));

pub(super) const SECTION: Section = Section {
    name: c"timeout",
    parameter: c"timeout_config",
    description: c"Global OpenDAL timeout options.",
    keys: &[ENABLED, OPERATION_TIMEOUT, IO_TIMEOUT],
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct TimeoutConfig {
    /// Timeout for each attempt of a control operation such as stat.
    operation_timeout: HumanDuration,
    /// Timeout for each attempt of an I/O call such as one read chunk.
    io_timeout: HumanDuration,
}

impl Default for TimeoutConfig {
    fn default() -> Self {
        Self {
            operation_timeout: DEFAULT_OPERATION_TIMEOUT,
            io_timeout: DEFAULT_IO_TIMEOUT,
        }
    }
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
                OPERATION_TIMEOUT => config.operation_timeout = parsed,
                IO_TIMEOUT => config.io_timeout = parsed,
                _ => return Err(unknown(SECTION, &key)),
            }
        }
        Ok(config)
    }

    pub(crate) fn apply(&self, op: Operator, options: &mut Options) -> Operator {
        options.set(OPERATION_TIMEOUT, self.operation_timeout);
        options.set(IO_TIMEOUT, self.io_timeout);
        op.layer(
            TimeoutLayer::new()
                .with_timeout(self.operation_timeout.get())
                .with_io_timeout(self.io_timeout.get()),
        )
    }
}

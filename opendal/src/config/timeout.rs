use std::collections::BTreeMap;
use std::time::Duration;

use opendal::layers::TimeoutLayer;
use opendal::raw::Operation;
use opendal::Operator;

use super::value::{unknown, HumanDuration};
use super::{Options, Section, ENABLED};

const OPERATION_TIMEOUT: &str = "operation_timeout";
const DEFAULT_OPERATION_TIMEOUT: HumanDuration = HumanDuration::new(Duration::from_secs(30));
const IO_TIMEOUT: &str = "io_timeout";
const DEFAULT_IO_TIMEOUT: HumanDuration = HumanDuration::new(Duration::from_secs(120));
const LIST_TIMEOUT: &str = "list_timeout";
const DEFAULT_LIST_TIMEOUT: HumanDuration = HumanDuration::new(Duration::from_secs(600));

pub(super) const SECTION: Section = Section {
    name: c"timeout",
    parameter: c"timeout_config",
    description: c"Global OpenDAL timeout options.",
    keys: &[ENABLED, OPERATION_TIMEOUT, IO_TIMEOUT, LIST_TIMEOUT],
    selects_cache_folder: false,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct TimeoutConfig {
    /// Timeout for each attempt of a control operation such as stat.
    operation_timeout: HumanDuration,
    /// Timeout for each attempt of an I/O call such as one read chunk.
    io_timeout: HumanDuration,
    /// Timeout for each attempt to get the next entry of a listing, which a glob can spread over many requests.
    list_timeout: HumanDuration,
}

impl Default for TimeoutConfig {
    fn default() -> Self {
        Self {
            operation_timeout: DEFAULT_OPERATION_TIMEOUT,
            io_timeout: DEFAULT_IO_TIMEOUT,
            list_timeout: DEFAULT_LIST_TIMEOUT,
        }
    }
}

impl TimeoutConfig {
    pub(crate) fn parse(values: BTreeMap<String, String>) -> Result<Self, String> {
        let section = SECTION.key();
        let mut config = Self::default();
        for (key, value) in values {
            let parse = || HumanDuration::parse_positive(section, &key, &value);
            match key.as_str() {
                OPERATION_TIMEOUT => config.operation_timeout = parse()?,
                IO_TIMEOUT => config.io_timeout = parse()?,
                LIST_TIMEOUT => config.list_timeout = parse()?,
                _ => return Err(unknown(SECTION, &key)),
            }
        }
        Ok(config)
    }

    pub(crate) fn apply(&self, op: Operator, options: &mut Options) -> Operator {
        options.set(OPERATION_TIMEOUT, self.operation_timeout);
        options.set(IO_TIMEOUT, self.io_timeout);
        options.set(LIST_TIMEOUT, self.list_timeout);
        op.layer(
            TimeoutLayer::new()
                .with_timeout(self.operation_timeout.get())
                .with_io_timeout(self.io_timeout.get())
                .with_operation_timeout(Operation::List, self.list_timeout.get()),
        )
    }
}

use std::collections::BTreeMap;

use super::value::unknown;
use super::{Section, ENABLED};

pub(super) const SECTION: Section = Section {
    name: c"metrics",
    parameter: c"metrics_config",
    description: c"Global OpenDAL metrics options.",
    keys: &[ENABLED],
    selects_cache_folder: false,
};

/// Metrics have no options besides `enabled`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MetricsConfig;

impl MetricsConfig {
    pub(crate) fn parse(values: BTreeMap<String, String>) -> Result<Self, String> {
        match values.into_keys().next() {
            Some(key) => Err(unknown(SECTION, &key)),
            None => Ok(Self),
        }
    }
}

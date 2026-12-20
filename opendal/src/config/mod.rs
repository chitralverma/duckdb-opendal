use std::collections::BTreeMap;
use std::ffi::CStr;
use std::fmt::Display;

use opendal::Operator;

use crate::logging::HttpLogLayer;
use crate::metrics::{Metrics, MetricsLayer};

mod cache;
mod hedge;
mod io;
mod metrics;
mod retry;
mod timeout;
mod value;

pub(crate) use cache::{cache_folder, CacheGuard};
pub(crate) use io::IoConfig;
pub(crate) use value::iec;

use value::boolean;

/// An option section: the `<name>.` option prefix, the secret `parameter`, the
/// `opendal_<parameter>` setting and the `keys` it accepts.
#[derive(Clone, Copy)]
pub(crate) struct Section {
    pub(crate) name: &'static CStr,
    pub(crate) parameter: &'static CStr,
    pub(crate) description: &'static CStr,
    pub(crate) keys: &'static [&'static str],
    /// Whether the options select the cache folder. Set false only for a
    /// section that changes neither the cache settings nor the bytes it stores.
    pub(crate) selects_cache_folder: bool,
}

impl Section {
    pub(crate) fn key(self) -> &'static str {
        self.name.to_str().unwrap_or_default()
    }
}

pub(crate) const SECTIONS: [Section; 6] = [
    io::SECTION,
    retry::SECTION,
    timeout::SECTION,
    hedge::SECTION,
    cache::SECTION,
    metrics::SECTION,
];

fn split_option(option: &str) -> Option<(Section, &str)> {
    let (name, key) = option.split_once('.')?;
    let section = SECTIONS.iter().find(|section| section.key() == name)?;
    Some((*section, key))
}

const ENABLED: &str = "enabled";

/// A section that its `enabled` key turns on or off.
struct Toggle<T> {
    enabled: Option<bool>,
    configured: bool,
    config: T,
}

impl<T> Toggle<T> {
    fn parse(
        section: Section,
        mut values: BTreeMap<String, String>,
        parse: impl FnOnce(BTreeMap<String, String>) -> Result<T, String>,
    ) -> Result<Self, String> {
        let enabled = values
            .remove(ENABLED)
            .map(|value| boolean(section.key(), ENABLED, &value))
            .transpose()?;
        let configured = !values.is_empty();
        let config = parse(values)?;
        Ok(Self {
            enabled,
            configured,
            config,
        })
    }

    fn active(&self, on_by_default: bool) -> Option<&T> {
        self.enabled
            .unwrap_or(self.configured || on_by_default)
            .then_some(&self.config)
    }
}

/// The effective options of an applied section, as `opendal_info` shows them.
#[derive(Default)]
pub(crate) struct Options(pub(crate) Vec<(String, String)>);

impl Options {
    fn set(&mut self, key: &str, value: impl Display) {
        self.0.push((key.to_string(), value.to_string()));
    }

    fn set_some(&mut self, key: &str, value: Option<impl Display>) {
        if let Some(value) = value {
            self.set(key, value);
        }
    }
}

pub(crate) struct AppliedSection {
    pub(crate) name: &'static CStr,
    pub(crate) options: Options,
}

pub(crate) struct OperatorConfig {
    io: IoConfig,
    retry: Toggle<retry::RetryConfig>,
    timeout: Toggle<timeout::TimeoutConfig>,
    hedge: Toggle<hedge::HedgeConfig>,
    cache: Toggle<cache::CacheConfig>,
    metrics: Toggle<metrics::MetricsConfig>,
    cache_folder: String,
}

pub(crate) struct AppliedConfig {
    pub(crate) op: Operator,
    /// Reader and writer tuning, with the service defaults filled in.
    pub(crate) io: IoConfig,
    /// Set when reads go through the data cache.
    pub(crate) cache: Option<CacheGuard>,
    /// The applied sections, from inner to outer.
    pub(crate) sections: Vec<AppliedSection>,
    pub(crate) warning: Option<String>,
}

impl OperatorConfig {
    pub(crate) fn parse(
        values: Vec<(String, String)>,
        cache_folder: String,
    ) -> Result<Self, String> {
        let mut sections: BTreeMap<&'static str, BTreeMap<String, String>> = BTreeMap::new();
        for (option, value) in values {
            let Some((section, key)) = split_option(&option) else {
                return Err(format!("unknown OpenDAL option '{option}'"));
            };
            sections
                .entry(section.key())
                .or_default()
                .insert(key.to_string(), value);
        }
        let mut take = |section: Section| sections.remove(section.key()).unwrap_or_default();

        Ok(Self {
            io: IoConfig::parse(take(io::SECTION))?,
            retry: Toggle::parse(
                retry::SECTION,
                take(retry::SECTION),
                retry::RetryConfig::parse,
            )?,
            timeout: Toggle::parse(
                timeout::SECTION,
                take(timeout::SECTION),
                timeout::TimeoutConfig::parse,
            )?,
            hedge: Toggle::parse(
                hedge::SECTION,
                take(hedge::SECTION),
                hedge::HedgeConfig::parse,
            )?,
            cache: Toggle::parse(
                cache::SECTION,
                take(cache::SECTION),
                cache::CacheConfig::parse,
            )?,
            metrics: Toggle::parse(
                metrics::SECTION,
                take(metrics::SECTION),
                metrics::MetricsConfig::parse,
            )?,
            cache_folder,
        })
    }

    /// Calls `metrics` for the operator's sink only when its metrics are on.
    pub(crate) fn apply_layers(
        &self,
        mut op: Operator,
        scheme: &str,
        metrics: impl FnOnce() -> Metrics,
    ) -> AppliedConfig {
        let service = op.info().scheme();
        let remote = io::is_remote(service);
        let mut sections = Vec::new();
        let mut applied = |section: Section, options: Options| {
            sections.push(AppliedSection {
                name: section.name,
                options,
            })
        };
        let metrics = self.metrics.active(true).map(|_| metrics());
        // Innermost: an entry times the request without its wait for a slot.
        op = op.layer(HttpLogLayer);
        // Hedge inside timeout: the deadline of an attempt covers its hedges.
        if let Some(config) = self.hedge.active(false) {
            let mut options = Options::default();
            op = config.apply(op, &mut options);
            applied(hedge::SECTION, options);
        }
        // Retry outside timeout: each attempt gets its own deadline, and
        // OpenDAL retries an attempt that timed out.
        if let Some(config) = self.timeout.active(remote) {
            let mut options = Options::default();
            op = config.apply(op, &mut options);
            applied(timeout::SECTION, options);
        }
        let io = self.io.with_service_defaults(service);
        let mut options = Options::default();
        op = io.apply(op, &mut options);
        applied(io::SECTION, options);
        if let Some(config) = self.retry.active(remote) {
            let mut options = Options::default();
            op = config.apply(op, scheme, metrics.clone(), &mut options);
            applied(retry::SECTION, options);
        }
        let (cache, warning) = match self.cache.active(false) {
            Some(config) => {
                let mut options = Options::default();
                match config.apply(op.clone(), &self.cache_folder, &mut options) {
                    Ok((layered, guard)) => {
                        op = layered;
                        applied(cache::SECTION, options);
                        (Some(guard), None)
                    }
                    Err(error) => (None, Some(format!("OpenDAL cache disabled: {error}"))),
                }
            }
            None => (None, None),
        };
        // Outermost: operation values include cache hits, and HTTP values
        // include every request of the inner sections.
        if let Some(metrics) = metrics {
            op = op.layer(MetricsLayer::new(metrics));
            applied(metrics::SECTION, Options::default());
        }
        AppliedConfig {
            op,
            io,
            cache,
            sections,
            warning,
        }
    }
}

#[cfg(test)]
mod tests;

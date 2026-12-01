use std::collections::BTreeMap;
use std::num::NonZeroUsize;

use human_units::iec::Prefix;
use opendal::layers::ConcurrentLimitLayer;
use opendal::Operator;

use super::value::{iec, invalid, positive_usize, unknown, ByteSize};
use super::{Options, Section};

const READ_CONCURRENT: &str = "read.concurrent";
const READ_CHUNK_SIZE: &str = "read.chunk_size";
const WRITE_CONCURRENT: &str = "write.concurrent";
const WRITE_CHUNK_SIZE: &str = "write.chunk_size";
const CONCURRENT_LIMIT: &str = "concurrent_limit";

pub(super) const SECTION: Section = Section {
    name: c"io",
    parameter: c"io_config",
    description: c"Global OpenDAL reader/writer options.",
    keys: &[
        READ_CONCURRENT,
        READ_CHUNK_SIZE,
        WRITE_CONCURRENT,
        WRITE_CHUNK_SIZE,
        CONCURRENT_LIMIT,
    ],
};

/// Default remote read chunk, and the fixed R2 write part.
const REMOTE_CHUNK: ByteSize = ByteSize::from_bytes(iec(8, Prefix::Mebi));

/// Services served over a network, where per-request latency dominates.
pub(super) fn is_remote(service: &str) -> bool {
    !matches!(service, "fs" | "memory")
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DirectionConfig {
    /// Per-operation request fan-out.
    pub(crate) concurrent: Option<NonZeroUsize>,
    /// Per-request chunk size in bytes.
    pub(crate) chunk_size: Option<ByteSize>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct IoConfig {
    pub(crate) read: DirectionConfig,
    pub(crate) write: DirectionConfig,
    /// Shared operator-wide ceiling across all operations.
    concurrent_limit: Option<NonZeroUsize>,
}

impl IoConfig {
    pub(crate) fn parse(values: BTreeMap<String, String>) -> Result<Self, String> {
        let section = SECTION.key();
        let mut config = Self::default();
        for (key, value) in values {
            match key.as_str() {
                READ_CONCURRENT => {
                    config.read.concurrent = Some(positive_usize(section, &key, &value)?)
                }
                READ_CHUNK_SIZE => {
                    let size = ByteSize::parse(section, &key, &value)?;
                    if size.get() == 0 {
                        return Err(invalid(section, &key, &value, "expected a positive size"));
                    }
                    config.read.chunk_size = Some(size);
                }
                WRITE_CONCURRENT => {
                    config.write.concurrent = Some(positive_usize(section, &key, &value)?)
                }
                WRITE_CHUNK_SIZE => {
                    let size = ByteSize::parse(section, &key, &value)?;
                    if size.get() == 0 {
                        return Err(invalid(section, &key, &value, "expected a positive size"));
                    }
                    config.write.chunk_size = Some(size);
                }
                CONCURRENT_LIMIT => {
                    config.concurrent_limit = Some(positive_usize(section, &key, &value)?)
                }
                _ => return Err(unknown(SECTION, &key)),
            }
        }
        Ok(config)
    }

    /// Fill unset fields with defaults suited to the service. Remote object
    /// stores pay a round trip per request, so reads prefetch in larger
    /// concurrent chunks and writes upload parts concurrently; local and
    /// in-memory services keep OpenDAL's own defaults. Explicit user settings
    /// always win.
    pub(crate) fn with_service_defaults(mut self, service: &str) -> Self {
        const REMOTE_CONCURRENT: usize = 4;
        if !is_remote(service) {
            return self;
        }
        // R2 rejects multipart uploads whose non-trailing parts differ in size,
        // and OpenDAL only cuts equal parts when a chunk size is set.
        if service == "r2" && self.write.chunk_size.is_none() {
            self.write.chunk_size = Some(REMOTE_CHUNK);
        }
        let concurrent = NonZeroUsize::new(REMOTE_CONCURRENT);
        if self.read.concurrent.is_none() {
            self.read.concurrent = concurrent;
        }
        if self.read.chunk_size.is_none() {
            self.read.chunk_size = Some(REMOTE_CHUNK);
        }
        if self.write.concurrent.is_none() {
            self.write.concurrent = concurrent;
        }
        self
    }

    pub(crate) fn apply(&self, op: Operator, options: &mut Options) -> Operator {
        options.set_some(READ_CONCURRENT, self.read.concurrent);
        options.set_some(READ_CHUNK_SIZE, self.read.chunk_size);
        options.set_some(WRITE_CONCURRENT, self.write.concurrent);
        options.set_some(WRITE_CHUNK_SIZE, self.write.chunk_size);
        match self.concurrent_limit {
            Some(limit) => {
                options.set(CONCURRENT_LIMIT, limit);
                op.layer(ConcurrentLimitLayer::new(limit.get()))
            }
            None => op,
        }
    }

    pub(crate) fn read_chunk(&self) -> Option<usize> {
        self.read.chunk_size.map(ByteSize::get)
    }

    pub(crate) fn write_chunk(&self) -> Option<usize> {
        self.write.chunk_size.map(ByteSize::get)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(values: &[(&str, &str)]) -> IoConfig {
        IoConfig::parse(
            values
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
        .unwrap()
    }

    #[test]
    fn remote_services_get_prefetch_defaults() {
        let io = parsed(&[]).with_service_defaults("s3");
        assert_eq!(io.read.concurrent.map(|v| v.get()), Some(4));
        assert_eq!(io.read_chunk(), Some(iec(8, Prefix::Mebi)));
        assert_eq!(io.write.concurrent.map(|v| v.get()), Some(4));
        assert!(io.write_chunk().is_none());
    }

    #[test]
    fn r2_writes_equal_parts_by_default() {
        let io = parsed(&[]).with_service_defaults("r2");
        assert_eq!(io.write_chunk(), Some(iec(8, Prefix::Mebi)));
        let io = parsed(&[("write.chunk_size", "16 MiB")]).with_service_defaults("r2");
        assert_eq!(io.write_chunk(), Some(iec(16, Prefix::Mebi)));
    }

    #[test]
    fn local_services_keep_opendal_defaults() {
        for service in ["fs", "memory"] {
            let io = parsed(&[]).with_service_defaults(service);
            assert!(io.read.concurrent.is_none(), "{service}");
            assert!(io.read_chunk().is_none(), "{service}");
            assert!(io.write.concurrent.is_none(), "{service}");
        }
    }

    #[test]
    fn explicit_settings_win_over_defaults() {
        let io = parsed(&[("read.concurrent", "1"), ("read.chunk_size", "1 MiB")])
            .with_service_defaults("s3");
        assert_eq!(io.read.concurrent.map(|v| v.get()), Some(1));
        assert_eq!(io.read_chunk(), Some(iec(1, Prefix::Mebi)));
        assert_eq!(io.write.concurrent.map(|v| v.get()), Some(4));
    }
}

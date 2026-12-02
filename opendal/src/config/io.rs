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

/// `ConcurrentLimitLayer` also limits operations, and an open writer or lister
/// keeps its operation permit. Operations never wait for one of this many.
const UNLIMITED_OPERATIONS: usize = usize::MAX;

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
    /// Maximum number of HTTP requests in flight at one time on the operator.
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
                op.layer(
                    ConcurrentLimitLayer::new(UNLIMITED_OPERATIONS)
                        .with_http_concurrent_limit(limit.get()),
                )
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
    use std::future::Future;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::sync::Arc;
    use std::time::Duration;

    use opendal::services::{Http, Memory};
    use opendal::{Buffer, HttpBody, HttpTransport, HttpTransporter, OperationContext};

    use super::*;
    use crate::runtime::runtime;

    fn parsed(values: &[(&str, &str)]) -> IoConfig {
        IoConfig::parse(
            values
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
        .unwrap()
    }

    fn limited_to_one(op: Operator) -> Operator {
        parsed(&[(CONCURRENT_LIMIT, "1")]).apply(op, &mut Options::default())
    }

    /// Run `future` on the shared runtime. Fail, not hang, when it waits for a slot.
    fn finishes<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> T {
        let (sender, receiver) = mpsc::channel();
        runtime().spawn(async move {
            let _ = sender.send(future.await);
        });
        match receiver.recv_timeout(Duration::from_secs(10)) {
            Ok(output) => output,
            Err(RecvTimeoutError::Timeout) => panic!("waited for a concurrent_limit slot"),
            Err(RecvTimeoutError::Disconnected) => panic!("the future panicked"),
        }
    }

    /// Answers every request with an empty 200 and keeps the maximum number of requests in flight.
    #[derive(Clone, Default)]
    struct InFlight {
        now: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    }

    impl HttpTransport for InFlight {
        async fn fetch(
            &self,
            _: http::Request<Buffer>,
        ) -> opendal::Result<http::Response<HttpBody>> {
            let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            tokio::task::yield_now().await;
            self.now.fetch_sub(1, Ordering::SeqCst);
            let body = HttpBody::new(futures::stream::empty(), Some(0));
            Ok(http::Response::builder()
                .header(http::header::CONTENT_LENGTH, 0)
                .body(body)
                .unwrap())
        }
    }

    #[test]
    fn concurrent_limit_caps_http_requests_in_flight() {
        let transport = InFlight::default();
        let context =
            OperationContext::new().with_http_transport(HttpTransporter::new(transport.clone()));
        let op = Operator::new(Http::default().endpoint("http://in-flight.invalid"))
            .unwrap()
            .with_context(context);
        let op = limited_to_one(op);
        finishes(async move {
            let paths: Vec<String> = (0..4).map(|index| format!("file-{index}")).collect();
            let stats = paths.iter().map(|path| op.stat(path));
            for stat in futures::future::join_all(stats).await {
                stat.unwrap();
            }
        });
        assert_eq!(transport.peak.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn open_writers_do_not_count_toward_concurrent_limit() {
        let op = limited_to_one(Operator::new(Memory::default()).unwrap());
        finishes(async move {
            let mut open = op.writer("open").await.unwrap();
            open.write("a").await.unwrap();
            op.write("other", "b").await.unwrap();
            op.stat("other").await.unwrap();
            open.close().await.unwrap();
        });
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

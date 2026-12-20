use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use opendal::services::{Http, Memory};
use opendal::{Buffer, HttpBody, HttpTransport, HttpTransporter, OperationContext};

use super::*;
use crate::config::tests::ok;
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
    async fn fetch(&self, _: http::Request<Buffer>) -> opendal::Result<http::Response<HttpBody>> {
        let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        tokio::task::yield_now().await;
        self.now.fetch_sub(1, Ordering::SeqCst);
        Ok(ok(Buffer::new()))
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

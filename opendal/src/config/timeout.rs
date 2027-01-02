use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use http::{Request, Response};
use opendal::layers::{TimeoutLayer, TimeoutOperation};
use opendal::raw::{Layer, Operation, Servicer};
use opendal::{
    Buffer, Error, ErrorKind, HttpBody, HttpBodyStream, HttpTransport, HttpTransporter,
    OperationContext, Operator,
};

use super::value::{unknown, HumanDuration};
use super::{Options, Section, ENABLED};

const OPERATION_TIMEOUT: &str = "operation_timeout";
const DEFAULT_OPERATION_TIMEOUT: HumanDuration = HumanDuration::new(Duration::from_secs(30));
const IO_TIMEOUT: &str = "io_timeout";
const DEFAULT_IO_TIMEOUT: HumanDuration = HumanDuration::new(Duration::from_secs(120));
const LIST_TIMEOUT: &str = "list_timeout";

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
    /// Timeout for each attempt to get the next entry of a listing.
    list_timeout: HumanDuration,
}

impl TimeoutConfig {
    pub(crate) fn parse(values: BTreeMap<String, String>) -> Result<Self, String> {
        let section = SECTION.key();
        let mut operation_timeout = DEFAULT_OPERATION_TIMEOUT;
        let mut io_timeout = DEFAULT_IO_TIMEOUT;
        let mut list_timeout = None;
        for (key, value) in values {
            let parse = || HumanDuration::parse_positive(section, &key, &value);
            match key.as_str() {
                OPERATION_TIMEOUT => operation_timeout = parse()?,
                IO_TIMEOUT => io_timeout = parse()?,
                LIST_TIMEOUT => list_timeout = Some(parse()?),
                _ => return Err(unknown(SECTION, &key)),
            }
        }
        Ok(Self {
            operation_timeout,
            io_timeout,
            list_timeout: list_timeout.unwrap_or(io_timeout),
        })
    }

    pub(crate) fn apply(&self, op: Operator, options: &mut Options) -> Operator {
        options.set(OPERATION_TIMEOUT, self.operation_timeout);
        options.set(IO_TIMEOUT, self.io_timeout);
        options.set(LIST_TIMEOUT, self.list_timeout);
        op.layer(RequestDeadline(self.io_timeout.get())).layer(
            TimeoutLayer::new()
                .with_timeout(self.operation_timeout.get())
                .with_io_timeout(self.io_timeout.get())
                .with_operation_timeout(TimeoutOperation::List, self.list_timeout.get()),
        )
    }
}

// `TimeoutLayer` does not bound individual background write or copy requests;
// enforce `io_timeout` on those HTTP exchanges so a stalled part can retry.
#[derive(Debug)]
struct RequestDeadline(Duration);

impl Layer for RequestDeadline {
    fn apply_context(&self, _: Servicer, inner: OperationContext) -> OperationContext {
        let transport = HttpTransporter::new(DeadlineTransport {
            inner: inner.http_transport().clone(),
            limit: self.0,
        });
        inner.with_http_transport(transport)
    }
}

#[derive(Debug)]
struct DeadlineTransport {
    inner: HttpTransporter,
    limit: Duration,
}

impl HttpTransport for DeadlineTransport {
    async fn fetch(&self, request: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        let operation = match request.extensions().get::<Operation>().copied() {
            Some(op @ (Operation::Write | Operation::Copy)) => op,
            _ => return self.inner.fetch(request).await,
        };
        let Some(deadline) = tokio::time::Instant::now().checked_add(self.limit) else {
            return self.inner.fetch(request).await;
        };
        match tokio::time::timeout_at(deadline, self.inner.fetch(request)).await {
            Ok(Ok(response)) => {
                let (parts, body) = response.into_parts();
                let limit = self.limit;
                let body = body.map_inner(|stream| {
                    Box::new(DeadlineBody {
                        stream,
                        sleep: Box::pin(tokio::time::sleep_until(deadline)),
                        operation,
                        limit,
                    })
                });
                Ok(Response::from_parts(parts, body))
            }
            Ok(Err(error)) => Err(error),
            Err(_) => Err(request_timeout(operation, self.limit)),
        }
    }
}

struct DeadlineBody {
    stream: Box<dyn HttpBodyStream>,
    sleep: Pin<Box<tokio::time::Sleep>>,
    operation: Operation,
    limit: Duration,
}

impl HttpBodyStream for DeadlineBody {
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<opendal::Result<Buffer>>> {
        if let Poll::Ready(item) = self.stream.poll_next(cx) {
            return Poll::Ready(item);
        }
        match self.sleep.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Some(Err(request_timeout(self.operation, self.limit)))),
            Poll::Pending => Poll::Pending,
        }
    }
}

fn request_timeout(operation: Operation, limit: Duration) -> Error {
    Error::new(ErrorKind::Unexpected, "HTTP request timeout reached")
        .with_operation(operation)
        .with_context("timeout", limit.as_secs_f64().to_string())
        .set_temporary()
}

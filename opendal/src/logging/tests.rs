use super::*;

fn uri(value: &str) -> Uri {
    value.parse().unwrap()
}

#[test]
fn urls_redact_secrets() {
    assert_eq!(
        redacted_url(
            &uri("https://bucket.s3.amazonaws.com:8443/a/b.parquet"),
            "redacted"
        ),
        "https://bucket.s3.amazonaws.com:8443/a/b.parquet"
    );
    assert_eq!(
        redacted_url(&uri("https://user:secret@example.com/a"), "redacted"),
        "https://redacted@example.com/a"
    );
    assert_eq!(
        redacted_url(
            &uri("https://acct.blob.core.windows.net/c/a?sv=2022-11-02&sig=c2VjcmV0"),
            "redacted"
        ),
        "https://acct.blob.core.windows.net/c/a?redacted"
    );
}

#[test]
fn headers_go_to_duckdb_as_name_and_value_lines() {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "AWS4-HMAC-SHA256 secret".parse().unwrap());
    headers.insert("range", "bytes=0-9".parse().unwrap());
    assert_eq!(
        header_lines(&headers),
        "authorization\nAWS4-HMAC-SHA256 secret\nrange\nbytes=0-9\n"
    );
}

struct Chunks(std::vec::IntoIter<opendal::Result<Buffer>>);

impl HttpBodyStream for Chunks {
    fn poll_next(&mut self, _: &mut Context<'_>) -> Poll<Option<opendal::Result<Buffer>>> {
        Poll::Ready(self.0.next())
    }
}

struct Fixed {
    status: u16,
    chunks: Vec<opendal::Result<Buffer>>,
}

impl HttpTransport for Fixed {
    async fn fetch(&self, _: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        if self.status == 0 {
            return Err(opendal::Error::new(
                opendal::ErrorKind::Unexpected,
                "failed to connect to https://user:secret@example.com/a?sig=c2VjcmV0",
            ));
        }
        let chunks: Vec<_> = self
            .chunks
            .iter()
            .map(|chunk| match chunk {
                Ok(buffer) => Ok(buffer.clone()),
                Err(error) => Err(opendal::Error::new(error.kind(), error.to_string())),
            })
            .collect();
        Ok(Response::builder()
            .status(self.status)
            .body(HttpBody::new(Chunks(chunks.into_iter()), None))
            .unwrap())
    }
}

fn reason_after(fixed: Fixed, reads: usize) -> &'static str {
    let transport = HttpLog(HttpTransporter::new(fixed));
    let (_, records) = run_with_sink(true, false, async move {
        let request = Request::get("http://mock.invalid/a")
            .body(Buffer::new())
            .unwrap();
        if let Ok(response) = transport.fetch(request).await {
            let mut body = response.into_body();
            for _ in 0..reads {
                let _ = opendal::raw::oio::ReadStream::read(&mut body).await;
            }
        }
    });
    assert_eq!(records.len(), 1);
    match &records[0] {
        Record::Http(entry) => entry.reason,
        Record::Retry { .. } => panic!("expected http entry"),
    }
}

#[test]
fn body_outcomes_match_stream_completion_error_and_drop() {
    let complete = Fixed {
        status: 200,
        chunks: vec![Ok(Buffer::from("hello"))],
    };
    assert_eq!(reason_after(complete, 2), "OK");

    let dropped = Fixed {
        status: 200,
        chunks: vec![Ok(Buffer::from("hello"))],
    };
    assert_eq!(reason_after(dropped, 1), CANCELLED);

    let no_phrase = Fixed {
        status: 520,
        chunks: vec![Ok(Buffer::from("hello"))],
    };
    assert_eq!(reason_after(no_phrase, 2), "");

    let not_modified = Fixed {
        status: 304,
        chunks: vec![],
    };
    assert_eq!(reason_after(not_modified, 1), "Not Modified");

    let trailing_error = Fixed {
        status: 200,
        chunks: vec![
            Ok(Buffer::from("hello")),
            Err(opendal::Error::new(
                opendal::ErrorKind::Unexpected,
                "reset by https://user:secret@example.com",
            )),
        ],
    };
    assert_eq!(reason_after(trailing_error, 2), "Unexpected");

    let connect_error = Fixed {
        status: 0,
        chunks: vec![],
    };
    assert_eq!(reason_after(connect_error, 0), "Unexpected");
}

#[test]
fn a_spawned_task_inherits_the_active_sink() {
    let executor = opendal::Executor::with(SinkExecutor(
        opendal_executor_tokio::TokioExecutor::default(),
    ));
    let sink = Sink::new(true, true, false, "redacted".into());
    let (sent, received) = std::sync::mpsc::channel();
    let spawned = executor.clone();
    run_in_sink(&sink, async move {
        spawned.inner().execute(Box::pin(async move {
            let _ = sent.send(Sink::current().is_some());
        }));
    });
    assert!(received.recv().unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while sink.ref_count() > 1 && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(sink.ref_count(), 1, "the task kept the sink");

    let (sent, received) = std::sync::mpsc::channel();
    block_on(async move {
        executor.inner().execute(Box::pin(async move {
            let _ = sent.send(Sink::current().is_some());
        }));
    });
    assert!(!received.recv().unwrap());
}

fn retry_record() -> Record {
    Record::Retry {
        scheme: "s3".into(),
        operation: "stat",
        attempt: 1,
        retry_after_ms: 0,
        error_kind: "Unexpected",
    }
}

unsafe extern "C" fn ignore_http(_: *mut c_void, _: *const OdHttpLogEntry) {}

unsafe extern "C" fn ignore_profile(_: *mut c_void, _: *const OdProfileStats) {}

unsafe extern "C" fn write_with_nested_call(context: *mut c_void, _: *const OdLogEvent) {
    let count = &*context.cast::<std::sync::atomic::AtomicUsize>();
    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let nested = od_log_scope_new(0, 1, 0, "redacted".into());
    let prev = od_log_scope_enter(nested);
    block_on(async {
        if let Some(sink) = Sink::current() {
            sink.push(retry_record());
        }
    });
    od_log_scope_leave(
        prev,
        nested,
        context,
        ignore_http,
        count_event,
        ignore_profile,
    );
    od_log_scope_free(nested);
}

unsafe extern "C" fn count_event(context: *mut c_void, _: *const OdLogEvent) {
    let count = &*context.cast::<std::sync::atomic::AtomicUsize>();
    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[test]
fn a_call_inside_a_log_write_runs_without_blocking_or_panicking() {
    let count = std::sync::atomic::AtomicUsize::new(0);
    let outer = unsafe { od_log_scope_new(0, 1, 0, "redacted".into()) };
    let prev = unsafe { od_log_scope_enter(outer) };
    let disabled = unsafe { od_log_scope_enter(std::ptr::null()) };
    block_on(async { assert!(Sink::current().is_none()) });
    unsafe {
        od_log_scope_leave(
            disabled,
            std::ptr::null(),
            std::ptr::null_mut(),
            ignore_http,
            count_event,
            ignore_profile,
        );
    }
    block_on(async {
        if let Some(sink) = Sink::current() {
            sink.push(retry_record());
        }
    });
    unsafe {
        od_log_scope_leave(
            prev,
            outer,
            (&raw const count).cast_mut().cast(),
            ignore_http,
            write_with_nested_call,
            ignore_profile,
        );
        od_log_scope_free(outer);
    }
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
}

use std::time::Duration;

use http::StatusCode;

use super::*;

fn labels(operation: &'static str) -> MetricLabels {
    MetricLabels {
        scheme: "memory",
        operation,
        ..MetricLabels::default()
    }
}

fn rows(store: &OdMetricsStore) -> Vec<(&'static str, &'static str, RowValue)> {
    store
        .rows()
        .into_iter()
        .map(|row| (row.key.metric, row.key.operation, row.value))
        .collect()
}

#[test]
fn each_label_set_has_one_series() {
    let store = OdMetricsStore::default();
    let metrics = store.metrics(&Labels::default());
    let failed = |error| MetricLabels {
        error: Some(error),
        ..labels("stat")
    };
    for error in [
        ErrorKind::NotFound,
        ErrorKind::NotFound,
        ErrorKind::RateLimited,
    ] {
        metrics.observe(failed(error), MetricValue::OperationErrorsTotal);
    }
    let status = |http_method| MetricLabels {
        status_code: Some(StatusCode::SERVICE_UNAVAILABLE),
        service_operation: Some("HeadObject"),
        http_method: Some(http_method),
        ..labels("stat")
    };
    for http_method in ["HEAD", "GET"] {
        metrics.observe(status(http_method), MetricValue::HttpStatusErrorsTotal);
    }
    let other = store.metrics(&Labels {
        secret_name: Some("other".to_string()),
        ..Labels::default()
    });
    other.observe(
        failed(ErrorKind::NotFound),
        MetricValue::OperationErrorsTotal,
    );

    let series: Vec<_> = store
        .rows()
        .into_iter()
        .map(|row| {
            (
                row.labels.secret_name,
                row.key.metric,
                row.key.service_operation,
                row.key.http_method,
                row.key.error,
                row.key.status_code,
                row.value,
            )
        })
        .collect();
    assert_eq!(
        series,
        [
            (
                None,
                "http_status_errors_total",
                Some("HeadObject"),
                Some("GET"),
                None,
                Some(503),
                RowValue::Counter(1)
            ),
            (
                None,
                "http_status_errors_total",
                Some("HeadObject"),
                Some("HEAD"),
                None,
                Some(503),
                RowValue::Counter(1)
            ),
            (
                None,
                "operation_errors_total",
                None,
                None,
                Some("NotFound"),
                None,
                RowValue::Counter(2)
            ),
            (
                None,
                "operation_errors_total",
                None,
                None,
                Some("RateLimited"),
                None,
                RowValue::Counter(1)
            ),
            (
                Some("other".to_string()),
                "operation_errors_total",
                None,
                None,
                Some("NotFound"),
                None,
                RowValue::Counter(1)
            ),
        ]
    );
}

#[test]
fn histogram_buckets_are_cumulative_and_end_at_inf() {
    let store = OdMetricsStore::default();
    let metrics = store.metrics(&Labels::default());
    for bytes in [4096, 4097, 6 << 30] {
        metrics.observe(labels("read"), MetricValue::OperationBytes(bytes));
    }
    let [(_, _, RowValue::Histogram { sum, buckets })] = &rows(&store)[..] else {
        panic!("one histogram expected");
    };
    assert_eq!(*sum, (4096 + 4097 + (6u64 << 30)) as f64);
    let bounds: Vec<f64> = buckets.iter().map(|bucket| bucket.0).collect();
    let expected: Vec<f64> = DEFAULT_BYTES_BUCKETS
        .iter()
        .copied()
        .chain([f64::INFINITY])
        .collect();
    assert_eq!(bounds, expected);
    let counts: Vec<u64> = buckets.iter().map(|bucket| bucket.1).collect();
    assert_eq!(counts, [1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3]);
}

#[test]
fn a_reset_removes_counters_and_histograms_and_keeps_gauges() {
    let store = OdMetricsStore::default();
    let metrics = store.metrics(&Labels::default());
    metrics.observe(labels("read"), MetricValue::OperationExecuting(1));
    metrics.observe(labels("read"), MetricValue::OperationExecuting(1));
    metrics.observe(labels("read"), MetricValue::OperationErrorsTotal);
    metrics.observe(
        labels("read"),
        MetricValue::OperationDurationSeconds(Duration::from_millis(5)),
    );
    store.reset();
    assert_eq!(
        rows(&store),
        [("operation_executing", "read", RowValue::Gauge(2))]
    );
    metrics.observe(labels("read"), MetricValue::OperationExecuting(-1));
    metrics.observe(labels("read"), MetricValue::OperationExecuting(-1));
    metrics.observe(labels("read"), MetricValue::OperationErrorsTotal);
    assert_eq!(
        rows(&store),
        [
            ("operation_errors_total", "read", RowValue::Counter(1)),
            ("operation_executing", "read", RowValue::Gauge(0)),
        ]
    );
}

#[test]
fn every_known_value_has_a_kind() {
    let duration = Duration::from_millis(1);
    for value in [
        MetricValue::OperationBytes(1),
        MetricValue::OperationBytesRate(1.0),
        MetricValue::OperationEntries(1),
        MetricValue::OperationEntriesRate(1.0),
        MetricValue::OperationDurationSeconds(duration),
        MetricValue::OperationErrorsTotal,
        MetricValue::OperationExecuting(1),
        MetricValue::OperationTtfbSeconds(duration),
        MetricValue::HttpExecuting(1),
        MetricValue::HttpRequestBytes(1),
        MetricValue::HttpRequestBytesRate(1.0),
        MetricValue::HttpRequestDurationSeconds(duration),
        MetricValue::HttpResponseBytes(1),
        MetricValue::HttpResponseBytesRate(1.0),
        MetricValue::HttpResponseDurationSeconds(duration),
        MetricValue::HttpConnectionErrorsTotal,
        MetricValue::HttpStatusErrorsTotal,
    ] {
        assert!(Sample::of(value).is_some(), "{value:?}");
    }
}

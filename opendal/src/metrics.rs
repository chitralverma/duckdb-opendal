//! Operation and HTTP metrics for `opendal_metrics()`. A value adds no
//! allocation once its series exists.

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::fmt::{self, Debug, Formatter};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use opendal::layers::{RetryEvent, RetryInterceptor, RetryOperation};
use opendal::raw::Operation;
use opendal::ErrorKind;
use opendal_layer_observe_metrics_common::{
    MetricLabels, MetricValue, MetricsIntercept, DEFAULT_BYTES_BUCKETS, DEFAULT_BYTES_RATE_BUCKETS,
    DEFAULT_DURATION_SECONDS_BUCKETS, DEFAULT_ENTRIES_BUCKETS, DEFAULT_ENTRIES_RATE_BUCKETS,
    DEFAULT_TTFB_BUCKETS,
};

pub(crate) use opendal_layer_observe_metrics_common::MetricsLayer;

use crate::error::{set_error, set_ok, OdError, OdErrorCode};
use crate::ffi::{c_string, ffi_guard, free_handle};
use crate::logging::Sink;

const NAME_PREFIX: &str = "opendal_";
const RETRIES: &str = "operation_retries_total";
const UNKNOWN_OPERATION: &str = "unknown";

const COUNTER: &CStr = c"counter";
const GAUGE: &CStr = c"gauge";
const HISTOGRAM: &CStr = c"histogram";

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Labels {
    pub(crate) scheme: String,
    pub(crate) authority: String,
    pub(crate) secret_name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct SeriesKey {
    metric: &'static str,
    operation: &'static str,
    service_operation: Option<&'static str>,
    http_method: Option<&'static str>,
    error: Option<&'static str>,
    status_code: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sample {
    Counter(u64),
    Gauge(i64),
    Histogram(f64, &'static [f64]),
}

impl Sample {
    /// `None` for a value that a later OpenDAL adds: the sink skips it.
    fn of(value: MetricValue) -> Option<Self> {
        use MetricValue::*;
        let seconds = |duration: std::time::Duration| duration.as_secs_f64();
        Some(match value {
            OperationBytes(bytes) | HttpRequestBytes(bytes) | HttpResponseBytes(bytes) => {
                Sample::Histogram(bytes as f64, DEFAULT_BYTES_BUCKETS)
            }
            OperationBytesRate(rate) | HttpRequestBytesRate(rate) | HttpResponseBytesRate(rate) => {
                Sample::Histogram(rate, DEFAULT_BYTES_RATE_BUCKETS)
            }
            OperationEntries(entries) => Sample::Histogram(entries as f64, DEFAULT_ENTRIES_BUCKETS),
            OperationEntriesRate(rate) => Sample::Histogram(rate, DEFAULT_ENTRIES_RATE_BUCKETS),
            OperationDurationSeconds(duration)
            | HttpRequestDurationSeconds(duration)
            | HttpResponseDurationSeconds(duration) => {
                Sample::Histogram(seconds(duration), DEFAULT_DURATION_SECONDS_BUCKETS)
            }
            OperationTtfbSeconds(duration) => {
                Sample::Histogram(seconds(duration), DEFAULT_TTFB_BUCKETS)
            }
            OperationErrorsTotal | HttpConnectionErrorsTotal | HttpStatusErrorsTotal => {
                Sample::Counter(1)
            }
            OperationExecuting(delta) | HttpExecuting(delta) => Sample::Gauge(delta as i64),
            _ => return None,
        })
    }
}

enum Series {
    Counter(AtomicU64),
    Gauge(AtomicI64),
    Histogram(Histogram),
}

struct Histogram {
    bounds: &'static [f64],
    /// The count of each bound, then the count above the last bound.
    counts: Box<[AtomicU64]>,
    /// The bits of an `f64`.
    sum: AtomicU64,
}

impl Series {
    fn new(sample: Sample) -> Self {
        match sample {
            Sample::Counter(_) => Series::Counter(AtomicU64::new(0)),
            Sample::Gauge(_) => Series::Gauge(AtomicI64::new(0)),
            Sample::Histogram(_, bounds) => Series::Histogram(Histogram {
                bounds,
                counts: (0..=bounds.len()).map(|_| AtomicU64::new(0)).collect(),
                sum: AtomicU64::new(0f64.to_bits()),
            }),
        }
    }

    fn add(&self, sample: Sample) {
        match (self, sample) {
            (Series::Counter(count), Sample::Counter(increment)) => {
                count.fetch_add(increment, Relaxed);
            }
            (Series::Gauge(value), Sample::Gauge(delta)) => {
                value.fetch_add(delta, Relaxed);
            }
            (Series::Histogram(histogram), Sample::Histogram(value, _)) => histogram.add(value),
            _ => {}
        }
    }

    fn is_gauge(&self) -> bool {
        matches!(self, Series::Gauge(_))
    }
}

impl Histogram {
    fn add(&self, value: f64) {
        let bucket = self.bounds.partition_point(|bound| *bound < value);
        self.counts[bucket].fetch_add(1, Relaxed);
        self.sum.update(Relaxed, Relaxed, |sum| {
            (f64::from_bits(sum) + value).to_bits()
        });
    }

    /// Cumulative counts, one for each bound and a last one for `+inf`.
    fn buckets(&self) -> Vec<(f64, u64)> {
        let bounds = self.bounds.iter().copied().chain([f64::INFINITY]);
        let mut cumulative = 0;
        bounds
            .zip(self.counts.iter())
            .map(|(bound, count)| {
                cumulative += count.load(Relaxed);
                (bound, cumulative)
            })
            .collect()
    }
}

struct Source {
    labels: Labels,
    series: RwLock<HashMap<SeriesKey, Series>>,
}

impl Source {
    fn add(&self, key: SeriesKey, sample: Sample) {
        if let Some(series) = self
            .series
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            series.add(sample);
            return;
        }
        self.series
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key)
            .or_insert_with(|| Series::new(sample))
            .add(sample);
    }
}

/// A clone shares the series.
#[derive(Clone)]
pub(crate) struct Metrics(Arc<Source>);

impl Debug for Metrics {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Metrics").field(&self.0.labels).finish()
    }
}

impl MetricsIntercept for Metrics {
    fn observe(&self, labels: MetricLabels, value: MetricValue) {
        let Some(sample) = Sample::of(value) else {
            return;
        };
        let name = value.name();
        let key = SeriesKey {
            metric: name.strip_prefix(NAME_PREFIX).unwrap_or(name),
            operation: labels.operation,
            service_operation: labels.service_operation,
            http_method: labels.http_method,
            error: labels.error.map(ErrorKind::into_static),
            status_code: labels.status_code.map(|code| code.as_u16()),
        };
        self.0.add(key, sample);
    }
}

impl Metrics {
    fn retried(&self, op: RetryOperation, error: ErrorKind) {
        let key = SeriesKey {
            metric: RETRIES,
            operation: retry_operation(op),
            service_operation: None,
            http_method: None,
            error: Some(error.into_static()),
            status_code: None,
        };
        self.0.add(key, Sample::Counter(1));
    }
}

fn retry_operation(op: RetryOperation) -> &'static str {
    let operation = match op {
        RetryOperation::CreateDir => Operation::CreateDir,
        RetryOperation::Read => Operation::Read,
        RetryOperation::Write => Operation::Write,
        RetryOperation::Copy => Operation::Copy,
        RetryOperation::Rename => Operation::Rename,
        RetryOperation::Restore => Operation::Restore,
        RetryOperation::Stat => Operation::Stat,
        RetryOperation::Delete => Operation::Delete,
        RetryOperation::List => Operation::List,
        RetryOperation::Presign => Operation::Presign,
        _ => return UNKNOWN_OPERATION,
    };
    operation.into_static()
}

/// A retry section takes one interceptor. This one replaces OpenDAL's default,
/// which logs each retry at warn level. It counts each retry and writes it to
/// the DuckDB log, each independently of the other.
pub(crate) struct RetryEvents {
    pub(crate) metrics: Option<Metrics>,
    pub(crate) scheme: &'static str,
}

impl RetryInterceptor for RetryEvents {
    fn intercept(&self, event: RetryEvent<'_>) {
        if let Some(metrics) = &self.metrics {
            metrics.retried(event.op, event.err.kind());
        }
        Sink::retry(&event, self.scheme, retry_operation(event.op));
    }
}

/// The series of the operators of one DuckDB database.
#[derive(Default)]
pub struct OdMetricsStore {
    sources: Mutex<Vec<Arc<Source>>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    labels: Labels,
    key: SeriesKey,
    value: RowValue,
}

#[derive(Clone, Debug, PartialEq)]
enum RowValue {
    Counter(u64),
    Gauge(i64),
    Histogram { sum: f64, buckets: Vec<(f64, u64)> },
}

impl OdMetricsStore {
    fn sources(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Source>>> {
        self.sources.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Operators with the same labels share their series.
    pub(crate) fn metrics(&self, labels: &Labels) -> Metrics {
        let mut sources = self.sources();
        if let Some(source) = sources.iter().find(|source| &source.labels == labels) {
            return Metrics(source.clone());
        }
        let source = Arc::new(Source {
            labels: labels.clone(),
            series: RwLock::new(HashMap::new()),
        });
        sources.push(source.clone());
        Metrics(source)
    }

    /// Remove the counters and histograms. Gauges count the work that runs
    /// now, so a reset keeps them and they cannot go below zero.
    pub(crate) fn reset(&self) {
        for source in self.sources().iter() {
            source
                .series
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|_, series| series.is_gauge());
        }
    }

    pub(crate) fn rows(&self) -> Vec<Row> {
        let sources: Vec<Arc<Source>> = self.sources().clone();
        let mut rows = Vec::new();
        for source in sources {
            let series = source.series.read().unwrap_or_else(PoisonError::into_inner);
            rows.extend(series.iter().map(|(key, series)| Row {
                labels: source.labels.clone(),
                key: *key,
                value: match series {
                    Series::Counter(count) => RowValue::Counter(count.load(Relaxed)),
                    Series::Gauge(value) => RowValue::Gauge(value.load(Relaxed)),
                    Series::Histogram(histogram) => RowValue::Histogram {
                        sum: f64::from_bits(histogram.sum.load(Relaxed)),
                        buckets: histogram.buckets(),
                    },
                },
            }));
        }
        rows.sort_by(|a, b| (&a.labels, a.key).cmp(&(&b.labels, b.key)));
        rows
    }
}

/// One row of `opendal_metrics()`. The strings and buckets are borrowed from
/// the [`OdMetrics`] list.
#[repr(C)]
pub struct OdMetricRow {
    pub scheme: *const c_char,
    pub authority: *const c_char,
    /// Null without a secret.
    pub secret_name: *const c_char,
    pub metric: *const c_char,
    /// `counter`, `gauge` or `histogram`.
    pub kind: *const c_char,
    pub operation: *const c_char,
    /// Null when the request has no service operation.
    pub service_operation: *const c_char,
    /// Null on an operation metric.
    pub http_method: *const c_char,
    /// Null without an error.
    pub error: *const c_char,
    /// 0 without a status code.
    pub status_code: u16,
    /// The value of a counter or gauge.
    pub value: i64,
    /// The number of values of a histogram.
    pub count: u64,
    /// The sum of the values of a histogram.
    pub sum: f64,
    /// The buckets of a histogram, 0 for a counter or gauge.
    pub buckets_len: usize,
    /// Upper bounds, ending with `+inf`.
    pub bucket_bounds: *const f64,
    /// Cumulative counts: the values at or below each bound.
    pub bucket_counts: *const u64,
}

struct OwnedRow {
    scheme: CString,
    authority: CString,
    secret_name: Option<CString>,
    metric: CString,
    kind: &'static CStr,
    operation: CString,
    service_operation: Option<CString>,
    http_method: Option<CString>,
    error: Option<CString>,
    status_code: u16,
    value: i64,
    sum: f64,
    bounds: Vec<f64>,
    counts: Vec<u64>,
}

impl From<Row> for OwnedRow {
    fn from(row: Row) -> Self {
        let (kind, value, sum, buckets) = match row.value {
            RowValue::Counter(count) => (
                COUNTER,
                i64::try_from(count).unwrap_or(i64::MAX),
                0.0,
                vec![],
            ),
            RowValue::Gauge(value) => (GAUGE, value, 0.0, vec![]),
            RowValue::Histogram { sum, buckets } => (HISTOGRAM, 0, sum, buckets),
        };
        let (bounds, counts) = buckets.into_iter().unzip();
        Self {
            scheme: c_string(&row.labels.scheme),
            authority: c_string(&row.labels.authority),
            secret_name: row.labels.secret_name.as_deref().map(c_string),
            metric: c_string(row.key.metric),
            kind,
            operation: c_string(row.key.operation),
            service_operation: row.key.service_operation.map(c_string),
            http_method: row.key.http_method.map(c_string),
            error: row.key.error.map(c_string),
            status_code: row.key.status_code.unwrap_or(0),
            value,
            sum,
            bounds,
            counts,
        }
    }
}

/// A snapshot of every series, sorted by its labels.
pub struct OdMetrics {
    rows: Vec<OwnedRow>,
}

/// Create the store of one database. Free it with `od_metrics_store_free`.
#[no_mangle]
pub extern "C" fn od_metrics_store_new() -> *mut OdMetricsStore {
    Box::into_raw(Box::default())
}

/// Free a store. Operators built with it keep their series. Null is a no-op.
///
/// # Safety
/// `store` must be null or a handle from `od_metrics_store_new`, not already
/// freed.
#[no_mangle]
pub unsafe extern "C" fn od_metrics_store_free(store: *mut OdMetricsStore) {
    free_handle(store);
}

/// Take a snapshot of every series in `store`. Free it with `od_metrics_free`.
///
/// # Safety
/// `store` must be a live handle from `od_metrics_store_new`. `err` must be
/// null or valid for writes.
#[no_mangle]
pub unsafe extern "C" fn od_metrics(
    store: *const OdMetricsStore,
    err: *mut OdError,
) -> *mut OdMetrics {
    ffi_guard!(err, std::ptr::null_mut(), "od_metrics", {
        if store.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null metrics store");
            return std::ptr::null_mut();
        }
        let rows = (*store).rows().into_iter().map(OwnedRow::from).collect();
        set_ok(err);
        Box::into_raw(Box::new(OdMetrics { rows }))
    })
}

/// Number of rows in `list`. 0 for null.
///
/// # Safety
/// `list` must be null or a live handle from `od_metrics`.
#[no_mangle]
pub unsafe extern "C" fn od_metrics_len(list: *const OdMetrics) -> usize {
    if list.is_null() {
        return 0;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (*list).rows.len())).unwrap_or(0)
}

/// Read row `index` of `list` into `out`. Returns 1 on success, 0 when out of
/// range or a pointer is null.
///
/// # Safety
/// `list` must be null or a live handle from `od_metrics`, alive while `out` is
/// used. `out` must be null or valid for writes. `err` must be null or valid.
#[no_mangle]
pub unsafe extern "C" fn od_metrics_entry(
    list: *const OdMetrics,
    index: usize,
    out: *mut OdMetricRow,
    err: *mut OdError,
) -> u8 {
    ffi_guard!(err, 0, "od_metrics_entry", {
        if list.is_null() || out.is_null() {
            set_error(err, OdErrorCode::InvalidInput, "null list or out parameter");
            return 0;
        }
        let rows = &(*list).rows;
        let Some(row) = rows.get(index) else {
            set_error(err, OdErrorCode::InvalidInput, "index out of bounds");
            return 0;
        };
        let optional =
            |value: &Option<CString>| value.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
        *out = OdMetricRow {
            scheme: row.scheme.as_ptr(),
            authority: row.authority.as_ptr(),
            secret_name: optional(&row.secret_name),
            metric: row.metric.as_ptr(),
            kind: row.kind.as_ptr(),
            operation: row.operation.as_ptr(),
            service_operation: optional(&row.service_operation),
            http_method: optional(&row.http_method),
            error: optional(&row.error),
            status_code: row.status_code,
            value: row.value,
            count: row.counts.last().copied().unwrap_or(0),
            sum: row.sum,
            buckets_len: row.bounds.len(),
            bucket_bounds: row.bounds.as_ptr(),
            bucket_counts: row.counts.as_ptr(),
        };
        set_ok(err);
        1
    })
}

/// Free a snapshot. Null is a no-op.
///
/// # Safety
/// `list` must be null or a handle from `od_metrics`, not already freed.
#[no_mangle]
pub unsafe extern "C" fn od_metrics_free(list: *mut OdMetrics) {
    free_handle(list);
}

/// Remove the counters and histograms in `store`. Gauges stay.
///
/// # Safety
/// `store` must be null or a live handle from `od_metrics_store_new`.
#[no_mangle]
pub unsafe extern "C" fn od_metrics_reset(store: *const OdMetricsStore) {
    if store.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (*store).reset()));
}

#[cfg(test)]
impl OdMetricsStore {
    /// The value of the counters, or the count and sum of the histograms, of
    /// `metric` and `operation`, over all their series.
    pub(crate) fn total(&self, metric: &str, operation: &str) -> (u64, f64) {
        self.rows()
            .into_iter()
            .filter(|row| row.key.metric == metric && row.key.operation == operation)
            .map(|row| match row.value {
                RowValue::Counter(count) => (count, 0.0),
                RowValue::Gauge(value) => (value as u64, 0.0),
                RowValue::Histogram { sum, buckets } => (buckets.last().map_or(0, |b| b.1), sum),
            })
            .fold((0, 0.0), |total, row| (total.0 + row.0, total.1 + row.1))
    }

    pub(crate) fn metric_names(&self) -> Vec<&'static str> {
        self.rows().into_iter().map(|row| row.key.metric).collect()
    }
}

#[cfg(test)]
mod tests {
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
}

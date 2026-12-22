use std::collections::BTreeMap;
use std::ffi::c_void;

use opendal_layer_observe_metrics_common::{MetricLabels, MetricValue};

use crate::logging::OdStr;
use crate::metrics::UNKNOWN_OPERATION;

#[repr(C)]
pub struct OdServiceOpCount {
    pub service_operation: OdStr,
    pub count: u64,
}

#[repr(C)]
pub struct OdProfileStats {
    pub http_requests: u64,
    pub http_errors: u64,
    pub http_bytes_sent: u64,
    pub http_bytes_received: u64,
    pub retries: u64,
    pub service_operations: *const OdServiceOpCount,
    pub service_operations_len: usize,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct ProfileStats {
    pub(crate) http_requests: u64,
    pub(crate) http_errors: u64,
    pub(crate) http_bytes_sent: u64,
    pub(crate) http_bytes_received: u64,
    pub(crate) retries: u64,
    pub(crate) service_operations: BTreeMap<&'static str, u64>,
}

impl ProfileStats {
    pub(crate) fn is_empty(&self) -> bool {
        self.http_requests == 0
            && self.http_errors == 0
            && self.http_bytes_sent == 0
            && self.http_bytes_received == 0
            && self.retries == 0
    }

    pub(crate) fn tracks(value: MetricValue) -> bool {
        matches!(
            value,
            MetricValue::HttpRequestDurationSeconds(_)
                | MetricValue::HttpStatusErrorsTotal
                | MetricValue::HttpConnectionErrorsTotal
                | MetricValue::HttpRequestBytes(_)
                | MetricValue::HttpResponseBytes(_)
        )
    }

    pub(crate) fn observe(&mut self, labels: &MetricLabels, value: MetricValue) {
        match value {
            MetricValue::HttpRequestDurationSeconds(_) => {
                self.http_requests += 1;
                *self
                    .service_operations
                    .entry(labels.service_operation.unwrap_or(UNKNOWN_OPERATION))
                    .or_insert(0) += 1;
            }
            MetricValue::HttpStatusErrorsTotal | MetricValue::HttpConnectionErrorsTotal => {
                self.http_errors += 1;
            }
            MetricValue::HttpRequestBytes(bytes) => {
                self.http_bytes_sent += bytes;
            }
            MetricValue::HttpResponseBytes(bytes) => {
                self.http_bytes_received += bytes;
            }
            _ => {}
        }
    }

    pub(crate) fn record_retry(&mut self) {
        self.retries += 1;
    }

    pub(crate) unsafe fn write(
        &self,
        context: *mut c_void,
        write_profile: unsafe extern "C" fn(*mut c_void, *const OdProfileStats),
    ) {
        if self.is_empty() {
            return;
        }
        let service_operations: Vec<OdServiceOpCount> = self
            .service_operations
            .iter()
            .map(|(&name, &count)| OdServiceOpCount {
                service_operation: name.into(),
                count,
            })
            .collect();
        let raw = OdProfileStats {
            http_requests: self.http_requests,
            http_errors: self.http_errors,
            http_bytes_sent: self.http_bytes_sent,
            http_bytes_received: self.http_bytes_received,
            retries: self.retries,
            service_operations: service_operations.as_ptr(),
            service_operations_len: service_operations.len(),
        };
        write_profile(context, &raw);
    }
}

#[cfg(test)]
mod tests;

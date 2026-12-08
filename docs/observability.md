# Observability

The extension counts what it does on each storage service: the operations that
DuckDB asks for, the HTTP requests that it sends, and its retries. Read these
counts with `opendal_metrics()`.

| Level                                                           | Question it answers                   | Where to look                                                    |
| --------------------------------------------------------------- | ------------------------------------- | ---------------------------------------------------------------- |
| Service: `scheme`, `authority`, `secret_name`                   | What did this database send to it?    | `opendal_metrics()`                                              |
| Operation (`read`, `stat`, …) and request type (`GetObject`, …) | Where do time, bytes and errors go?   | `opendal_metrics()`, columns `operation` and `service_operation` |
| File                                                            | Which files did DuckDB read or write? | DuckDB's `FileSystem` log: `CALL enable_logging('FileSystem')`   |

[Examples](#examples) shows common queries.

## Turn metrics on or off

To turn metrics off, set the key `enabled` of
[`metrics_config`](configuration.md#metrics_config) to `false`, globally or in
a secret:

```sql
SET GLOBAL opendal_metrics_config = MAP{'enabled': 'false'};
```

Metrics add a little time to each operation. A query that stats and reads
2,000 small files takes a few percent longer on `memory`. On `fs` the change is
smaller than the noise, and on remote services the network takes much longer.

## `opendal_metrics`

```sql
FROM opendal_metrics();
```

One row for each series. A series is one combination of the label columns
`scheme` to `status_code`. A row appears when its series gets its first value.

| Column              | Type                                 | Meaning                                                                               |
| ------------------- | ------------------------------------ | ------------------------------------------------------------------------------------- |
| `scheme`            | `VARCHAR`                            | The URL's scheme, as in [`opendal_info`](table-functions.md#opendal_info)             |
| `authority`         | `VARCHAR`                            | The URL's authority, such as an `s3` bucket or an `http` host; empty for `fs://`      |
| `secret_name`       | `VARCHAR`                            | The secret that matched the URL, or `NULL`                                            |
| `metric`            | `VARCHAR`                            | An [operation metric](#operation-metrics) or an [HTTP metric](#http-metrics)          |
| `kind`              | `VARCHAR`                            | The [kind](#metric-kinds) of the metric: `counter`, `gauge` or `histogram`            |
| `operation`         | `VARCHAR`                            | The operation, such as `read`, `write`, `stat`, `list` or `delete`                    |
| `service_operation` | `VARCHAR`                            | The request type of the service, such as `GetObject`, or `NULL`                       |
| `error`             | `VARCHAR`                            | The error kind of an error or a retry, such as `NotFound` or `RateLimited`, or `NULL` |
| `status_code`       | `USMALLINT`                          | The HTTP status of `http_status_errors_total`, or `NULL`                              |
| `value`             | `BIGINT`                             | The value of a [counter](#counters) or a [gauge](#gauges)                             |
| `count`             | `UBIGINT`                            | The number of values in a [histogram](#histograms)                                    |
| `sum`               | `DOUBLE`                             | The sum of the values in a histogram                                                  |
| `buckets`           | `STRUCT(le DOUBLE, count UBIGINT)[]` | The [buckets](#histograms) of a histogram                                             |

Each database has its own series. The connections and attached databases of
one database share them. A second database in the same process, for example a
second `duckdb.connect()` in Python, starts with no series. The series last
until the database closes.

## Metric kinds

The kind of a metric tells which columns hold its values:

| Kind                     | Columns                   | Example                                                   |
| ------------------------ | ------------------------- | --------------------------------------------------------- |
| [Counter](#counters)     | `value`                   | `operation_errors_total`: the operations that failed      |
| [Gauge](#gauges)         | `value`                   | `http_executing`: the requests that run now               |
| [Histogram](#histograms) | `count`, `sum`, `buckets` | `http_request_duration_seconds`: the time of each request |

### Counters

A counter counts events, such as failed operations or retries. It only goes up,
from its first event or from the last [reset](#reset). The label columns tell
the events apart. For example, `operation_errors_total` has one row for each
operation and error kind:

```sql
SELECT scheme, authority, operation, error, value AS failures
FROM opendal_metrics()
WHERE metric = 'operation_errors_total'
ORDER BY failures DESC;
```

### Gauges

A gauge counts the operations or requests that run now. It goes up when one
starts and down when it ends, so it is `0` when nothing runs. Read it while a
query runs, for example from a second connection:

```sql
SELECT scheme, authority, metric, operation, value AS running
FROM opendal_metrics()
WHERE kind = 'gauge' AND value > 0;
```

### Histograms

A histogram gets one value for each operation or request, such as its duration
or its bytes. It does not keep the values. It keeps:

- `count`: the number of values. So the `count` of
  `http_request_duration_seconds` is the number of requests.
- `sum`: the sum of the values. So `sum / count` is the average.
- `buckets`: a list of `{le, count}` entries. `count` is the number of values
  less than or equal to `le`, so the counts grow along the list. The last
  entry has `le = inf`, and its count equals the `count` column.

The bounds of the buckets depend on the metric:

| Metrics                  | Unit               | Bounds                                                                               |
| ------------------------ | ------------------ | ------------------------------------------------------------------------------------ |
| `*_duration_seconds`     | seconds            | 0.001, 0.01, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10, 30, 60                             |
| `operation_ttfb_seconds` | seconds            | 0.001, 0.01, 0.025, 0.05, 0.1, 0.2, 0.4, 0.8, 1.6, 3.2                               |
| `*_bytes`                | bytes              | 4 KiB, 64 KiB, 256 KiB, 1 MiB, 4 MiB, 16 MiB, 64 MiB, 256 MiB, 1 GiB, 5 GiB          |
| `*_bytes_rate`           | bytes per second   | 8 KiB, 32 KiB, 128 KiB, 1 MiB, 8 MiB, 32 MiB, 128 MiB, 512 MiB, 2 GiB, 8 GiB, 32 GiB |
| `operation_entries`      | entries            | 1, 5, 10, 50, 100, 500, 1000, 5000, 10000                                            |
| `operation_entries_rate` | entries per second | 1, 10, 50, 100, 500, 1000, 5000, 10000                                               |

For example, the share of stats that took more than 100 ms:

```sql
SELECT scheme, authority,
       1 - list_filter(buckets, lambda b: b.le = 0.1)[1].count / count AS slow_share
FROM opendal_metrics()
WHERE metric = 'operation_duration_seconds' AND operation = 'stat';
```

## Operation metrics

Operation metrics show what DuckDB asked for, including reads that the
[data cache](caching.md) serves. Every service has them.

| Metric                       | Kind      | Measures                                                                   |
| ---------------------------- | --------- | -------------------------------------------------------------------------- |
| `operation_executing`        | gauge     | Operations that run now                                                    |
| `operation_duration_seconds` | histogram | The time of each operation                                                 |
| `operation_ttfb_seconds`     | histogram | The time until the answer to a streamed read starts                        |
| `operation_bytes`            | histogram | The bytes of each read, write or copy                                      |
| `operation_bytes_rate`       | histogram | The bytes per second of each read, write or copy                           |
| `operation_entries`          | histogram | The entries of each listing or batch delete                                |
| `operation_entries_rate`     | histogram | The entries per second of each listing or batch delete                     |
| `operation_errors_total`     | counter   | Failed operations, by `error`                                              |
| `operation_retries_total`    | counter   | [Retries](configuration.md#retry_config), by the `error` before each retry |

A write, a listing and a batch delete last from their start until DuckDB
closes them. So their `operation_duration_seconds` includes the time that
DuckDB spends between its calls, and `operation_executing` counts them while
they are open.

Some errors are normal. DuckDB checks whether files exist, so `stat` with
`NotFound` is common. A listing that DuckDB stops early, for example at a
`LIMIT`, counts as `list` with `Unexpected`.

`operation_ttfb_seconds` has values only for reads that stream: on `fs` and
`memory`, and on remote services without
[`read.chunk_size`](configuration.md#io_config). With `read.chunk_size`, each
chunk is one request, and its `http_request_duration_seconds` is the time until
its response starts.

## HTTP metrics

HTTP metrics show each request that the extension sends to the service, with
retries, [hedges](configuration.md#hedge_config), cache fills and the parts of
a multipart write. `fs` and `memory` send no HTTP requests, so they have no
HTTP metrics.

| Metric                           | Kind      | Measures                                                                 |
| -------------------------------- | --------- | ------------------------------------------------------------------------ |
| `http_executing`                 | gauge     | Requests that run now                                                    |
| `http_request_duration_seconds`  | histogram | The time from the start of a request until its response starts to arrive |
| `http_response_duration_seconds` | histogram | The time from the start of a response until its last byte                |
| `http_request_bytes`             | histogram | The body bytes of each request                                           |
| `http_request_bytes_rate`        | histogram | The body bytes per second of each request                                |
| `http_response_bytes`            | histogram | The body bytes of each response                                          |
| `http_response_bytes_rate`       | histogram | The body bytes per second of each response                               |
| `http_status_errors_total`       | counter   | Responses with a 4xx or 5xx status, by `status_code`                     |
| `http_connection_errors_total`   | counter   | Requests without a complete response, also when the extension stops one  |

With [`concurrent_limit`](configuration.md#io_config), a request can wait for
a free slot. This wait is part of `http_request_duration_seconds`, and a
waiting request counts in `http_executing`.

The extension stops a request at a [timeout](configuration.md#timeout_config),
and stops the other requests when a hedge wins. Each stopped request counts in
`http_connection_errors_total`.

A request without an operation, such as a request for credentials, has the
operation `unknown`.

## Examples

### Time and requests for each service and operation

```sql
SELECT scheme, authority, metric, operation, service_operation, count,
       round(sum, 3) AS seconds
FROM opendal_metrics()
WHERE metric IN ('operation_duration_seconds', 'http_request_duration_seconds')
ORDER BY seconds DESC;
```

### Errors, retries and HTTP error statuses

```sql
SELECT scheme, authority, metric, operation, error, status_code, value
FROM opendal_metrics()
WHERE kind = 'counter';
```

### Number and average time of each request type

```sql
SELECT scheme, authority, service_operation, count AS requests,
       round(sum / count * 1000, 1) AS average_ms
FROM opendal_metrics()
WHERE metric = 'http_request_duration_seconds'
ORDER BY requests DESC;
```

### Slowest operations

The buckets give an upper bound for a percentile. For example, 95 % of the
operations took at most `p95_seconds`:

```sql
SELECT scheme, authority, operation, count,
       list_filter(buckets, lambda b: b.count >= 0.95 * count)[1].le AS p95_seconds
FROM opendal_metrics()
WHERE metric = 'operation_duration_seconds'
ORDER BY p95_seconds DESC;
```

### Requests and bytes of one query

Reset the metrics, run the query, then read them. Other queries that run at the
same time also add to the metrics.

```sql
PRAGMA opendal_reset_metrics;

SELECT count(*) FROM read_parquet('s3://warehouse/events/*.parquet');

SELECT service_operation,
       sum(count) FILTER (metric = 'http_request_duration_seconds') AS requests,
       format_bytes(sum(sum) FILTER (metric = 'http_response_bytes')::BIGINT) AS downloaded
FROM opendal_metrics()
WHERE scheme = 's3' AND authority = 'warehouse'
  AND metric IN ('http_request_duration_seconds', 'http_response_bytes')
GROUP BY ALL;
```

## Cache effect

Reads that the [data cache](caching.md) serves count in `operation_bytes`, but
send no request. So compare the bytes of the reads with the bytes that the
service sent:

```sql
SELECT scheme, authority,
       sum(sum) FILTER (metric = 'operation_bytes') AS read_bytes,
       sum(sum) FILTER (metric = 'http_response_bytes') AS downloaded_bytes
FROM opendal_metrics()
WHERE operation = 'read'
GROUP BY ALL;
```

There is no exact count of cache hits and misses.

URLs with different secrets [share a cache](caching.md#which-reads-share-a-cache)
when their other settings are the same. The read that starts a download counts
its requests. A read that waits for that download, or finds its data in the
cache, counts only its operation.

## Reset

`PRAGMA opendal_reset_metrics` sets the counters and histograms of this
database back to zero, also while queries run. They appear again with their
next value. `operation_executing` and `http_executing` keep their values,
because they count the work that runs now.

`PRAGMA opendal_reset_operators` keeps the series. The next operations add to
them.

## Limits

The series stay in the database. There is no export, for example to
Prometheus.

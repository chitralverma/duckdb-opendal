# Observability

The extension counts what it does on each storage service: the operations that
DuckDB asks for, the HTTP requests that it sends, and its retries. Read these
counts with `opendal_metrics()`. DuckDB's [query profiler](#query-profiling)
shows the HTTP requests, bytes, errors and retries of a single query. Each
request and each retry can also go to DuckDB's [log](#logs), with the query
that caused it.

| Level                                                           | Question it answers                   | Where to look                                                                   |
| --------------------------------------------------------------- | ------------------------------------- | ------------------------------------------------------------------------------- |
| Service: `scheme`, `authority`, `secret_name`                   | What did this database send to it?    | `opendal_metrics()`                                                             |
| Operation (`read`, `stat`, …) and request type (`GetObject`, …) | Where do time, bytes and errors go?   | `opendal_metrics()`, columns `operation`, `service_operation` and `http_method` |
| Query                                                           | What did this query send?             | `EXPLAIN ANALYZE` or [`enable_profiling`](#query-profiling)                     |
| File                                                            | Which files did DuckDB read or write? | `FileSystem` log: `CALL enable_logging('FileSystem', storage = 'memory')`       |
| Request and retry of a query                                    | Why does this query wait?             | DuckDB's [`HTTP` and `OpenDAL` logs](#logs)                                     |

[Examples](#examples) shows common queries.

## Turn metrics on or off

To turn metrics off, set the key `enabled` of
[`metrics_config`](configuration.md#metrics_config) to `false`, globally or in
a secret:

```sql
SET GLOBAL opendal_metrics_config = MAP{'enabled': 'false'};
```

Turning metrics off also stops [query profiling](#query-profiling) from
counting requests for that scope.

Metrics add a little time to each operation. A query that stats and reads
2,000 small files takes a few percent longer on `memory`. On `fs` the change is
smaller than the noise. On remote services, each request takes much longer
than this added time.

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
| `http_method`       | `VARCHAR`                            | The method of an [HTTP request](#http-metrics), such as `GET`, or `NULL`              |
| `error`             | `VARCHAR`                            | The error kind of an error or a retry, such as `NotFound` or `RateLimited`, or `NULL` |
| `status_code`       | `USMALLINT`                          | The HTTP status of `http_status_errors_total`, or `NULL`                              |
| `value`             | `BIGINT`                             | The value of a [counter](#counters) or a [gauge](#gauges)                             |
| `count`             | `UBIGINT`                            | The number of values in a [histogram](#histograms)                                    |
| `sum`               | `DOUBLE`                             | The sum of the values in a histogram                                                  |
| `buckets`           | `STRUCT(le DOUBLE, count UBIGINT)[]` | The [buckets](#histograms) of a histogram                                             |

Each database has its own series. The DuckDB connections and attached databases
of one database share them. A second database in the same process, for example a
second `duckdb.connect()` in Python, starts with no series. The series last
until the database closes.

## Metric kinds

The kind of a metric tells which columns hold its values:

| Kind                     | Columns                   | Example                                                  |
| ------------------------ | ------------------------- | -------------------------------------------------------- |
| [Counter](#counters)     | `value`                   | `operation_errors_total`: the operations that failed     |
| [Gauge](#gauges)         | `value`                   | `http_executing`: the requests that run now              |
| [Histogram](#histograms) | `count`, `sum`, `buckets` | `operation_duration_seconds`: the time of each operation |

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

The bounds of the buckets depend on the metric. This query shows them for the
metrics that have values:

```sql
SELECT DISTINCT metric, list_transform(buckets, lambda b: b.le) AS bounds
FROM opendal_metrics()
WHERE kind = 'histogram'
ORDER BY metric;
```

For example, the share of stats that took more than 100 ms:

```sql
SELECT scheme, authority,
       1 - list_filter(buckets, lambda b: b.le = 0.1)[1].count / count AS slow_share
FROM opendal_metrics()
WHERE metric = 'operation_duration_seconds' AND operation = 'stat';
```

## Operation metrics

Operation metrics show what DuckDB asked for, including reads that the
[data cache](caching.md) serves. Every service has them. A read of more than
[`read.chunk_size`](configuration.md#io_config) counts once for each chunk.

| Metric                       | Kind      | Measures                                                                   |
| ---------------------------- | --------- | -------------------------------------------------------------------------- |
| `operation_executing`        | gauge     | Operations that run now                                                    |
| `operation_duration_seconds` | histogram | The time of each operation                                                 |
| `operation_ttfb_seconds`     | histogram | The time until the answer to a streamed read starts                        |
| `operation_bytes`            | histogram | The bytes of each read, write or copy                                      |
| `operation_bytes_rate`       | histogram | The bytes per second of each read, write or copy                           |
| `operation_entries`          | histogram | The entries of each listing or delete                                      |
| `operation_entries_rate`     | histogram | The entries per second of each listing or delete                           |
| `operation_errors_total`     | counter   | Failed operations, by `error`                                              |
| `operation_retries_total`    | counter   | [Retries](configuration.md#retry_config), by the `error` before each retry |

A write, a copy, a listing, a delete and a streamed read last from their start
until they close. So their `operation_duration_seconds` includes the time that
DuckDB spends between its calls, and `operation_executing` counts them while
they are open.

Some errors are normal. DuckDB checks whether files exist, so `stat` with
`NotFound` is common. A listing that DuckDB stops early, for example at a
`LIMIT`, counts as `list` with `Unexpected`.

`operation_ttfb_seconds` has values only for reads that stream: on `fs` and
`memory` without [`read.chunk_size`](configuration.md#io_config), and in
[`opendal_copy`](table-functions.md#opendal_copy) without `chunk_size`. Other
reads get each chunk in one request. On a remote service, the
`http_request_duration_seconds` of a read is the time until its response
starts.

## HTTP metrics

HTTP metrics show each request that the extension sends to the service, with
retries, [hedges](configuration.md#hedge_config), cache fills and the parts of
a multipart write. `fs`, `memory`, `sftp` and `hdfs` (`hdfs://`,
`hdfs-native://`) send no HTTP requests, so they have no HTTP metrics.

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

## Query profiling

`EXPLAIN ANALYZE` and DuckDB's query profiler show the HTTP requests, bytes,
errors and retries of a single query. DuckDB's own `io.*` metrics show only
what DuckDB asked of the filesystem. The `opendal` stats show every HTTP
request that the extension sent for the query, including stats, listings,
retries, [hedges](configuration.md#hedge_config), multipart upload parts and
cache fills that finish during the query.

### `EXPLAIN ANALYZE`

Run `EXPLAIN ANALYZE` on a query to print the `OpenDAL` box above DuckDB's
`Summary` box:

```sql
EXPLAIN ANALYZE
SELECT count(*), sum(id) FROM read_parquet('s3://warehouse/events/*.parquet');
```

| Row              | Meaning                                                                             |
| ---------------- | ----------------------------------------------------------------------------------- |
| `HTTP Requests`  | Total HTTP requests, followed by the count for each `service_operation`             |
| `Bytes Received` | Total HTTP response body bytes                                                      |
| `Bytes Sent`     | Total HTTP request body bytes                                                       |
| `HTTP Errors`    | Total 4xx and 5xx responses and connection or timeout errors                        |
| `Retries`        | Total operation retries                                                             |

Subject to [Profiling limits](#profiling-limits), the counts equal the change
in `opendal_metrics()` for that query. The box rounds byte totals for display;
JSON output contains the exact byte counts.

### Profiler metrics

The extension registers five `uint64` metrics with DuckDB's query profiler:

| Metric                        | Unit       | Measures                                                            |
| ----------------------------- | ---------- | ------------------------------------------------------------------- |
| `opendal.http_requests`       | `requests` | HTTP requests sent for the query                                    |
| `opendal.http_errors`         | `errors`   | 4xx and 5xx responses and connection or timeout errors for the query |
| `opendal.http_bytes_sent`     | `bytes`    | HTTP request body bytes sent for the query                          |
| `opendal.http_bytes_received` | `bytes`    | HTTP response body bytes received for the query                     |
| `opendal.retries`             | `retries`  | Operation retries performed for the query                           |

List these metrics with `duckdb_available_metrics()`:

```sql
SELECT metric_name, metric_type, unit, description
FROM duckdb_available_metrics()
WHERE metric_name LIKE 'opendal.%'
ORDER BY metric_name;
```

Turn on JSON profiling to write the `opendal.*` metrics for a query:

```sql
SET enable_profiling = 'json';
SET profiling_output = 'profile.json';

SELECT count(*), sum(id) FROM read_parquet('s3://warehouse/events/*.parquet');

PRAGMA disable_profiling;
```

In JSON output, DuckDB groups these metrics under the `opendal` key. Filter
which metrics DuckDB collects with `tracked_metrics`:

```sql
SET tracked_metrics = ['opendal.http_requests', 'opendal.http_bytes_received'];
```

### Profiling limits

- A query with no HTTP requests and no retries omits the `OpenDAL` box and the
  `opendal.*` metrics. This includes `fs`, `memory`, `sftp` and `hdfs` queries
  without retries, cache hits and queries that do not touch an `opendal` URL.
- A query that fails before DuckDB builds a plan, for example when a file is
  missing during bind, writes no profile metrics even if the extension sent
  requests while binding.
- Setting [`metrics_config`](configuration.md#metrics_config) `enabled` to
  `false` turns off both `opendal_metrics()` and per-query OpenDAL stats for
  that scope.
- A file handle keeps the connection that opened it. Operations on that handle
  count toward the active query on that connection, not toward another
  connection that shares the handle, for example an attached remote database
  queried from a second connection. If the opening connection is idle or
  closed, those operations are not counted.
- Work that continues after the query ends, for example a shared cache fill,
  is not counted.

## Logs

The extension writes each HTTP request and each retry to DuckDB's log, with the
`query_id` of the query that caused it. Load the extension before you enable
the `OpenDAL` log type: before that, DuckDB rejects it as an unknown log type.
Set `storage = 'memory'` to query the entries. Without it, the DuckDB CLI
prints each entry, and `duckdb_logs_parsed` fails.

```sql
CALL enable_logging(['HTTP', 'OpenDAL'], storage = 'memory');
SELECT count(*) FROM read_parquet('s3://bucket/data/*.parquet');

SELECT query_id, request.type, request.url, request.duration_ms, response.status, response.reason
FROM duckdb_logs_parsed('HTTP');

SELECT query_id, path, operation, attempt, retry_after_ms, error_kind
FROM duckdb_logs_parsed('OpenDAL') WHERE event = 'retry';
```

| Log type  | Level   | One entry for                    | Fields                                                                                                                                               |
| --------- | ------- | -------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `HTTP`    | `DEBUG` | Each HTTP request                | `request` and `response`, the structs of the `HTTP` entries of `httpfs`, with the [differences](coexistence.md#differences-from-duckdbs-filesystems) |
| `OpenDAL` | `INFO`  | Each event. The event is `retry` | `event`, `path`, `scheme`, `operation`, `attempt`, `retry_after_ms`, `error_kind`                                                                    |

Each retry, each [hedge](configuration.md#hedge_config) and each request that a
[timeout](configuration.md#timeout_config) stops writes its own `HTTP` entry.
The requests of a query include the work that it starts in the background. That
work includes the parts of a multipart write, concurrent reads and deletes, and
cache fills. A cache fill can end after the
read that started it returns, for example when a query stops early. Such a
fill writes no entry.

An `HTTP` entry has these values:

| Field                                        | Value                                                                                                                                                                                                   |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `request.type`                               | The HTTP method, such as `GET` or `PUT`                                                                                                                                                                 |
| `request.url`                                | The URL that the extension sent. With redaction, user information becomes `redacted@`, and a query string becomes `?redacted`                                                                           |
| `request.headers`, `response.headers`        | The headers. With redaction, a value stays only when DuckDB's own `HTTP` log keeps it, such as `range`, `content-length` and `content-range`. Every other value, such as `authorization`, is `redacted` |
| `request.duration_ms`, `request.duration_us` | From the start of the request until the last byte of its response, or until it fails or stops                                                                                                           |
| `response.status`                            | The name of the status, as DuckDB writes it, such as `OK_200` or `PartialContent_206`. The code as text for a status without a name. `INVALID` when no response arrived                                 |
| `response.reason`                            | The status phrase, such as `OK`, or `NULL` for a status without one; `cancelled` when the extension stops the request before its response ends; else the kind of the error, such as `Unexpected`        |

The duration of an entry does not include the wait for a
[`concurrent_limit`](configuration.md#io_config) slot. It ends with the last
byte of the response. `http_request_duration_seconds` includes the wait and
ends when the response starts.

Entries follow the `redact_http_logs` setting, as the `HTTP` entries of
`httpfs` do. Redaction is on by default. With `SET redact_http_logs = false`, an
entry has the full URL and every header value, so it contains credentials such
as signatures and session tokens. The extension reads the setting when it writes
each entry.
`response.reason` never contains the text of an error, because that text can
contain a URL or a header.

An `OpenDAL` event has these values:

| Field            | Value                                                                                                                                                       |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `event`          | `retry`                                                                                                                                                     |
| `path`           | The URL of the DuckDB call: the source of an `opendal_copy`, and `NULL` for a delete of several files in one request                                        |
| `scheme`         | The scheme of the URL that the retried operation used, as in `opendal_metrics()`. It can differ from `path`, for example on a write retry of `opendal_copy` |
| `operation`      | The operation that failed, as in `opendal_metrics()`, such as `read` or `stat`                                                                              |
| `attempt`        | The number of the retry: `1` for the first retry                                                                                                            |
| `retry_after_ms` | The wait in milliseconds before the next attempt                                                                                                            |
| `error_kind`     | The kind of the error that caused the retry, such as `Unexpected` or `RateLimited`                                                                          |

Each read and write of an open file uses the query that opened the file, as
DuckDB's `FileSystem` log does. Work outside a statement, such as the binding of
a relation in a client API, writes entries without a `query_id`. DuckDB writes
its own log file without logging, so the writes of a log file on an `opendal`
URL write no entries.

The extension writes the entries of a call when the call returns. So the
`timestamp` of an entry in `duckdb_logs` is when it was written. Use
`request.start_time` for when the request started.

## Examples

### Time and requests for each service and operation

```sql
SELECT scheme, authority, metric, operation, service_operation, http_method,
       count, round(sum, 3) AS seconds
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

### Requests and their average time to a response, for each request type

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

For a single query without resetting metrics, use
[query profiling](#query-profiling). To break bytes down by
`service_operation`, reset the metrics, run the query, then read them. Other
queries that run at the same time also add to the metrics.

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

Reads can [share a cache](caching.md#which-reads-share-a-cache), also across
secrets and across the databases of one process. The read that starts a
download counts its requests, in its own database. A read that waits for that
download, or finds its data in the cache, counts only its operation.

## Reset

`PRAGMA opendal_reset_metrics` removes the counters and histograms of this
database, also while queries run. Each series appears again with its next value
and counts from zero. `operation_executing` and `http_executing` keep their values,
because they count the work that runs now.

`PRAGMA opendal_reset_operators` keeps the series. The next operations add to
them.

## Limits

The series stay in the database. There is no export, for example to
Prometheus.

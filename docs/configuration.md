# Configuration

Credentials, endpoints and the handling of each request are configured in one
of two places:

- a **secret**, which applies to the URLs its `SCOPE` matches;
- a **global setting**, which applies to every service and path.

Queries themselves stay plain SQL.

## Secrets

Create one secret per service and scope. `TYPE` is the URL scheme; `SCOPE` is a
URL prefix (optional, but recommended — without it the secret matches every URL
of that type). Put single quotes around a hyphenated scheme in `TYPE`, such as
`TYPE 'ibm-cos'` and `TYPE 'idrive-e2'`.

```sql
CREATE SECRET warehouse (
    TYPE s3,
    SCOPE 's3://warehouse',
    config MAP{
        'access_key_id': '...',
        'secret_access_key': '...',
        'region': 'us-east-1'
    }
);
```

A secret has these sections. `config` holds the settings of the service (see
the [service guides](services/README.md)). The other sections are the same for
every service, and the [option reference](#option-reference) gives their keys.
`duckdb_secrets()` shows each `config` value as `redacted`, except `root`.

| Section                             | Controls                               |
| ----------------------------------- | -------------------------------------- |
| `config`                            | Service credentials and options        |
| [`io_config`](#io_config)           | Read/write concurrency and chunk sizes |
| [`retry_config`](#retry_config)     | Retry attempts and backoff             |
| [`timeout_config`](#timeout_config) | Operation and per-chunk timeouts       |
| [`hedge_config`](#hedge_config)     | Sending a slow stat or read again      |
| [`cache_config`](#cache_config)     | Data caching                           |
| [`metrics_config`](#metrics_config) | Counts of operations and requests      |

```sql
CREATE SECRET warehouse_tuned (
    TYPE s3,
    SCOPE 's3://warehouse',
    config MAP{'access_key_id': '...', 'secret_access_key': '...', 'region': 'us-east-1'},
    io_config MAP{
        'read.concurrent': '4',
        'read.chunk_size': '8 MiB',
        'write.concurrent': '4',
        'write.chunk_size': '8 MiB',
        'concurrent_limit': '16'
    },
    retry_config MAP{'max_times': '5', 'max_delay': '30s'},
    timeout_config MAP{'operation_timeout': '1m', 'io_timeout': '5m'}
);
```

All values are strings. A section with the key `enabled` in the
[option reference](#option-reference) can be turned on or off, with `true`,
`false`, `1` or `0`. The reference also gives its default. These rules apply to
a section after the secret merges over the [global setting](#global-defaults):

- Without `enabled`, any key turns the section on. For example,
  `cache_config MAP{'memory_size': '1 GiB'}` turns the cache on.
- `enabled = true` alone turns the section on with its defaults.
- `enabled = false` turns the section off. Its other keys are still checked, so
  a bad value is still an error.

### Which secret wins

DuckDB matches the **most specific** scope. So a broad secret can set the
account-level defaults while a narrower one overrides a single prefix:

```sql
CREATE SECRET all_buckets (TYPE s3, SCOPE 's3://', config MAP{...});
CREATE SECRET hot_prefix  (TYPE s3, SCOPE 's3://warehouse/hot', config MAP{...});
```

Use `opendal_info` to see which secret a URL actually resolves to:

```sql
SELECT scheme, secret_name, usable, message FROM opendal_info('s3://warehouse/hot/a.parquet');
```

## Global defaults

Each section except `config` has a global setting with the prefix `opendal_`.
`config` has none, because its keys mean different things on each service. For
example:

```sql
SET GLOBAL opendal_io_config    = MAP{'read.concurrent':'4','read.chunk_size':'8 MiB'};
SET GLOBAL opendal_retry_config = MAP{'max_times':'5','max_delay':'30s'};
SET GLOBAL opendal_cache_config = MAP{'memory_size':'256 MiB','ttl':'5m'};
```

These settings are global only: `SET SESSION` rejects them. Clear a global with
`RESET`, for example `RESET opendal_cache_config`.

Secrets merge **over** the globals key by key, so a secret only has to state
what it changes. This includes `enabled`, so a secret can turn off a global
section for its scope. For example, this secret turns off the global cache for
one prefix:

```sql
SET GLOBAL opendal_cache_config = MAP{'memory_size': '256 MiB'};
CREATE SECRET raw_uncached (
    TYPE s3, SCOPE 's3://warehouse/raw',
    config MAP{...},
    cache_config MAP{'enabled': 'false'}
);
```

The `sections` column of [`opendal_info`](table-functions.md#opendal_info) shows
the result for a URL.

Changing a setting or secret affects operations started afterwards; files
already open keep the configuration they were opened with. The extension keeps
one connection to the service for each URL authority, such as an `s3` bucket or
an `http` host, each secret and each distinct configuration.

The `memory` service keeps separate data for each database, secret and
configuration. After you change a setting or the matching secret, `memory://`
URLs do not show the data written before the change. Change it back, and that
data is there again.

`PRAGMA opendal_reset_operators` closes the kept connections of the database
that runs it, so the next use opens them again. Use it, for example, after
credentials change outside DuckDB. After it, the `memory://` URLs of that
database show no data. The old data stays in memory until the database closes.
The [data cache](caching.md) keeps its data.

The extension runs OpenDAL on its own thread pool. Its size follows DuckDB's
`async_threads` setting when that is set in the configuration the database was
opened with; otherwise it is one thread per CPU. The pool is created when the
extension loads and is not resized afterwards.

## URLs

Every service uses the same URL shape:

```text
scheme://authority/path/to/object
scheme:///path/to/object          # services with no authority (fs, memory)
```

The path is only ever an object path — it is never re-read as configuration.
What the authority means is per service; see the
[service guides](services/README.md).

So that one URL always means one object, the extension rejects URLs it cannot
read unambiguously: query strings, fragments, `user@host`, invalid UTF-8, NUL
bytes, and `%2F` (an escaped separator would be indistinguishable from a real
one). Any other percent-encoding is decoded once, so `%20` and friends work:

```sql
FROM opendal_stat('memory:///reports/q1 2026.parquet');     -- fine
FROM opendal_stat('memory:///reports/q1%202026.parquet');   -- same object
FROM opendal_stat('memory:///reports/q1%2F2026.parquet');   -- rejected
```

[Glob patterns](table-functions.md#glob-patterns) describes percent-encoding in
a glob. URLs that the extension returns, such as `glob()` results, encode each
character that the URL would otherwise read as syntax, so they read back as the
same object. DuckDB's own filesystems do not decode paths; see
[the differences](coexistence.md#differences-from-duckdbs-filesystems).

## Units

Sizes accept plain byte counts or a unit suffix (case matters):

- bytes, powers of 1000: `KB`, `MB`, `GB`, `TB`
- bytes, powers of 1024: `KiB`, `MiB`, `GiB`, `TiB`
- bits: `kb`, `Mb`, `Gb`, `Tb` and `Kib`, `Mib`, `Gib`, `Tib` — must come out to
  a whole number of bytes

Durations accept plain seconds or `ns`, `μs`, `ms`, `s`, `m`, `h`, `d`.

## Option reference

Some defaults apply only to remote services. The local services are `fs`, its
alias `file`, and `memory`. All other services are remote.

### `io_config`

| Key                | Meaning                                               | Notes                                                                         |
| ------------------ | ----------------------------------------------------- | ----------------------------------------------------------------------------- |
| `read.concurrent`  | Parallel ranged reads per file                        | Default `4` on remote services, `1` on local ones                             |
| `read.chunk_size`  | Size of each read request                             | Default `8 MiB` on remote services; local ones read each range in one request |
| `write.concurrent` | Parallel parts per multipart write                    | Default `4` on remote services, `1` on local ones                             |
| `write.chunk_size` | Size of each uploaded part                            | Services impose their own minimums                                            |
| `concurrent_limit` | Maximum number of HTTP requests in flight at one time | No effect on services that send no HTTP requests                              |

Remote services default to concurrent, prefetching reads and concurrent
multipart uploads, since each request costs a network round trip. Any value you
set wins over these defaults.

`read.concurrent` and `write.concurrent` control fan-out *within* a single read
or write. Bigger chunks favour throughput on large scans; smaller chunks favour
latency on selective reads.

`concurrent_limit` applies to each connection that the extension keeps (see
[Global defaults](#global-defaults)), so each URL authority, secret and
configuration has its own limit. A request is in
flight from when it is sent until its response is read. Requests for
credentials, for example to a cloud metadata service, also count. Open files and
running listings do not count, so a low limit does not make a query wait
forever.

Requests above the limit wait in a queue, in the order they arrive. The wait is
part of the attempt, so it counts toward the [limit for each
attempt](#timeout_config). An attempt that waits past its limit fails. A
[retry](#retry_config) sends it again at the end of the queue, but a
[write](#timeout_config) can fail without a retry. On a slow link, a
stat can wait behind large reads until all its attempts fail. To prevent this,
raise `operation_timeout` or `concurrent_limit`.

A file can have at most 10,000 parts on `s3`, `minio`, `r2` and `gcs`, and
50,000 blocks on `azblob`. Each other
[S3-compatible service](services/s3-like.md#s3-compatible-services) follows its
provider's part limit. Without `write.chunk_size`, each part holds
one DuckDB write of about 8 to 10 MB, so a file on `s3` can reach about 80 GiB.
For a larger file, raise `write.chunk_size`, and raise
[`io_timeout`](#timeout_config) so that each part still uploads in time.

### `retry_config`

| Key         | Default                | Meaning                                          |
| ----------- | ---------------------- | ------------------------------------------------ |
| `enabled`   | On for remote services | Turn retries on or off (see [Secrets](#secrets)) |
| `max_times` | `3`                    | Maximum attempts after a failure                 |
| `factor`    | `4`                    | Backoff multiplier                               |
| `jitter`    | `true`                 | Add a random extra wait, up to the backoff       |
| `min_delay` | `100ms`                | Shortest backoff                                 |
| `max_delay` | `10s`                  | Longest backoff, before `jitter`                 |

Retries cover transient failures: throttling, connection resets and timeouts.
A [write that times out](#timeout_config) can fail without a retry.
Permanent errors such as "not found" or "access denied" fail immediately.

A file write uploads up to [`write.concurrent`](#io_config) parts at the same
time. If several of these parts fail, each failure uses one retry from the same
`max_times` count. So with the defaults, a write fails when 4 parts fail
together. If a service throttles your writes, raise `max_times` or lower
`write.concurrent`.

`min_delay` and `max_delay` must be positive. `min_delay` must not exceed
`max_delay`. If you set only one of them, the default of the other moves to
your value when it would conflict.

### `timeout_config`

| Key                 | Default                | Meaning                                                                         |
| ------------------- | ---------------------- | ------------------------------------------------------------------------------- |
| `enabled`           | On for remote services | Turn timeouts on or off (see [Secrets](#secrets))                               |
| `operation_timeout` | `30s`                  | Limit for each attempt of a stat, directory check, rename or directory creation |
| `io_timeout`        | `2m`                   | Limit for each attempt of one read chunk, uploaded part, delete or copy         |
| `list_timeout`      | `io_timeout`           | Limit for each attempt to get the next entry of a listing                       |

The timeouts must be positive. To turn them off, set `enabled` to `false`.

`io_timeout` limits a whole call, not each wait for data, and parallel reads
and writes share the link. On a slow link, raise `io_timeout`, or set smaller
`chunk_size` and `concurrent` values in `io_config`.

A write that reaches `io_timeout` can fail without a retry, because the service
may already hold part of the data. This can happen at any `write.concurrent`
value. A file smaller than one part uploads when the file closes, and a timeout
of that upload always fails the write. On a slow link, raise `io_timeout`.

A timed-out copy that [runs on the server](table-functions.md#opendal_copy) is
retried. Any other copy is a write. A copy that runs on the server can be one
call for the whole object. For a large
copy, raise `io_timeout`, or set `chunk_size` in
[`opendal_copy`](table-functions.md#opendal_copy). A `COPY` that replaces a
file on `azblob` or any
[S3-compatible service](services/s3-like.md#s3-compatible-services) except `r2`
also makes such a copy, and it has no `chunk_size` option. See the
[differences from DuckDB](coexistence.md#differences-from-duckdbs-filesystems).

`list_timeout` applies to every listing, such as `opendal_ls`, `glob()` and a
`read_*` function with a [glob](table-functions.md#glob-patterns). To get its
next entry, a glob can send many list requests, so a glob with few matches among
many objects can time out although each request is fast. A retry continues the
listing where the attempt stopped. If such a glob still fails with a timeout,
raise `list_timeout`. A stalled list request then also waits longer before a
retry.

### `hedge_config`

Hedging cuts the wait for a slow answer. If a stat or a read has no answer
after a delay, the extension sends the same request again. This extra request
is a hedge. The first answer wins, and the extension cancels the other
requests. A temporary error, such as throttling, stops new hedges, and does not
win while another request is still in flight. Hedging is off by default.

| Key          | Default     | Meaning                                              |
| ------------ | ----------- | ---------------------------------------------------- |
| `enabled`    | Off         | Turn hedging on or off (see [Secrets](#secrets))     |
| `delay`      | `5s`        | Wait before each hedge                               |
| `stat_delay` | `delay`     | `delay` for a stat                                   |
| `read_delay` | `delay`     | `delay` for a read                                   |
| `max_hedges` | `1`         | Maximum hedges for one request, `1` to `3`           |
| `operations` | `stat,read` | The requests that get hedges: `stat`, `read` or both |

The delays must be positive. Each hedge waits one more delay after the request
before it. Write `operations` as a comma-separated list. Spaces around an entry
are ignored. An unknown, empty or repeated entry is an error.

Hedging has costs and limits:

- Each hedge is one more request to the service, and services such as `s3` bill
  each request. A hedge of a read downloads the same bytes again. Each
  [retry](#retry_config) gets its own hedges.
- A read from DuckDB on a remote service gets a hedge if all its data has not
  arrived within the delay. So on a slow link, a read can download once more
  for each hedge. Each read request is at most
  [`read.chunk_size`](#io_config), and by default DuckDB reads at most 2 MiB at
  a time. Set `read_delay` above the time that such a read takes on your link,
  or set `operations` to `stat`.
- An [`opendal_copy`](table-functions.md#opendal_copy) that streams data
  through reads the same way when you set its `chunk_size`: a chunk gets a
  hedge if all its data has not arrived within the delay. Without `chunk_size`,
  a copy read gets a hedge only if the service does not start to answer within
  the delay.
- A read that fills the [cache](#cache_config) gets a hedge only if the service
  does not start to answer within the delay.
- Each hedge is one more HTTP request for [`concurrent_limit`](#io_config), and
  waits for a free slot. The delay includes the wait of the request for a slot.
  So a request that waits in the queue for longer than the delay gets a hedge,
  even if the service answers fast. With a limit of `1`, a hedge cannot start
  while the first request holds the slot.
- The [timeout](#timeout_config) of an attempt covers the request and its
  hedges: `operation_timeout` for a stat and `io_timeout` for a read. At the
  timeout, the extension stops all of them. So set each delay below its
  timeout, or the hedge cannot help.

### `cache_config`

See [caching](caching.md) for the full guide.

| Key           | Default   | Meaning                                                        |
| ------------- | --------- | -------------------------------------------------------------- |
| `enabled`     | Off       | Turn the cache on or off (see [Secrets](#secrets))             |
| `memory_size` | `256 MiB` | In-memory cache size                                           |
| `disk_path`   | unset     | Local directory that enables the persistent on-disk tier       |
| `disk_size`   | `1 GiB`   | On-disk cache size, at least `128 MiB`                         |
| `chunk_size`  | `256 KiB` | Size of the cached ranges of each object, `64 KiB` to `4 MiB`  |
| `ttl`         | `1m`      | How long object metadata is trusted before it is checked again |
| `shards`      | `4`       | In-memory shards; `memory_size` must hold one chunk per shard  |

Smaller chunks waste less on scattered reads; larger ones mean fewer cache
entries for long scans. Disk blocks and admission by object size are managed
for you, so `block_size`, `min_file_size` and `max_file_size` are rejected.

### `metrics_config`

See [observability](observability.md) for the metrics and how to read them.

| Key       | Default | Meaning                                          |
| --------- | ------- | ------------------------------------------------ |
| `enabled` | On      | Turn metrics on or off (see [Secrets](#secrets)) |

## Errors and validation

The cross-service sections are strict: unknown keys, malformed values and
impossible combinations (a `retry.factor` below 1, a `cache.chunk_size` larger
than a memory shard) are reported when the operator is built — that is, on your
first query against a matching URL, not at `CREATE SECRET` time.

Service `config` is a passthrough. OpenDAL validates the keys it knows and may
accept unknown ones, so a typo there usually surfaces as a connection or
permission error rather than a config error — `opendal_info` (above) reports
what the URL actually resolved to.

## Secret types shared with other extensions

`httpfs` and DuckDB core also register some of these secret types. See
[coexistence](coexistence.md#secrets).

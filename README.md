# duckdb-opendal

[![CI](https://github.com/chitralverma/duckdb-opendal/actions/workflows/MainDistributionPipeline.yml/badge.svg?branch=main&event=push)](https://github.com/chitralverma/duckdb-opendal/actions/workflows/MainDistributionPipeline.yml)
[![DuckDB community extension](https://img.shields.io/badge/DuckDB-community_extension-FFF000?logo=duckdb&logoColor=black)](https://duckdb.org/community_extensions/extensions/opendal)
[![Release](https://img.shields.io/github/v/release/chitralverma/duckdb-opendal)](https://github.com/chitralverma/duckdb-opendal/releases)

Query and write 20+ local and remote storage services with DuckDB SQL through
one [Apache OpenDAL](https://opendal.apache.org/) extension. Caching, tuning and
observability are built in.

Access [supported services](docs/services/README.md) with plain SQL alongside
DuckDB's [core extensions](docs/coexistence.md), and add a scoped secret when
needed. Use
[observability](docs/observability.md) to inspect operations, requests, errors
and retries in `opendal_metrics()`, the query profiler and DuckDB logs. Tune
concurrency, chunk sizes, retries, timeouts, hedged requests and
[caching](docs/caching.md) globally or per secret with the
[configuration guide](docs/configuration.md).

## Quick start

```sql
INSTALL opendal FROM community;
LOAD opendal;
```

Requires DuckDB 2.0 or newer for the latest release. See
[Compatibility](#compatibility) for older versions and unsigned release
binaries.

Try it with no account:

```sql
-- Query a public file over HTTPS. No secret needed.
SELECT count(*) AS trips, avg(trip_distance) AS avg_miles
FROM 'https://blobs.duckdb.org/data/taxi_2019_04.parquet';

-- Write a partitioned dataset to in-process memory storage.
COPY (SELECT range AS id, range % 3 AS region FROM range(100000))
TO 'memory:///sales' (FORMAT parquet, PARTITION_BY region);

-- Glob and query it.
SELECT region, count(*) AS orders
FROM read_parquet('memory:///sales/**/*.parquet')
GROUP BY region;

-- List, measure and copy files from SQL.
FROM opendal_ls('memory:///sales/', recursive := true);
FROM opendal_du('memory:///sales/');
FROM opendal_copy('memory:///sales/', 'memory:///backup/sales/');

-- Show the services in this build.
FROM opendal_schemes();
```

## Use your own storage

Create a scoped secret for each bucket, container or prefix, then query or copy
across services with plain SQL. Each secret can also tune concurrency, retries,
timeouts, hedging and caching:

```sql
CREATE SECRET lake (
    TYPE s3,
    SCOPE 's3://my-bucket',
    config MAP{'region': 'us-east-1', 'access_key_id': '...', 'secret_access_key': '...'},
    io_config MAP{'read.concurrent': '8', 'read.chunk_size': '16 MiB'},
    retry_config MAP{'max_times': '5'},
    cache_config MAP{'memory_size': '1 GiB', 'disk_path': '/tmp/duckdb-opendal-cache', 'disk_size': '20 GiB'}
);

CREATE SECRET archive (
    TYPE azblob,
    SCOPE 'azblob://archive',
    config MAP{
        'endpoint': 'https://myaccount.blob.core.windows.net',
        'account_name': 'myaccount',
        'account_key': '...'
    }
);

-- Filter Parquet files on S3 and write the result to Azure Blob Storage.
COPY (FROM read_parquet('s3://my-bucket/events/**/*.parquet') WHERE year = 2026)
TO 'azblob://archive/events_2026.parquet';

-- Copy files between clouds without scanning them into SQL.
FROM opendal_copy('s3://my-bucket/events/', 'azblob://archive/events/');
```

Check which secret and options apply to a URL with `opendal_info`, or inspect
HTTP request counts and durations with `opendal_metrics()`:

```sql
SELECT usable, secret_name, sections, message
FROM opendal_info('s3://my-bucket/events/');

SELECT scheme, authority, service_operation, http_method, count, round(sum, 3) AS seconds
FROM opendal_metrics()
WHERE metric = 'http_request_duration_seconds'
ORDER BY seconds DESC;
```

## Services

See the [service guides](docs/services/README.md) for the supported services,
URL formats and working `CREATE SECRET` examples. Run `FROM opendal_schemes();`
to list the schemes compiled into your build.

## Features

- **One interface across services.** Use `scheme://authority/path` URLs with
  DuckDB readers, writers, globs, Hive partitioning and `COPY` wherever the
  service supports them.
- **Table functions for storage.** List (`opendal_ls`), inspect metadata
  (`opendal_stat`), measure size (`opendal_du`) and copy files across services
  (`opendal_copy`) with one Linux-like path rule. See
  [table functions](docs/table-functions.md).
- **Scoped secrets.** Set credentials and options per bucket, container or
  prefix. The most specific `SCOPE` wins, and `duckdb_secrets()` hides `config`
  values as `redacted`, except `root`.
- **Parallel remote I/O and caching.** Run remote reads and multipart writes in
  parallel chunks (`io_config`), and cache byte ranges in memory and on local
  disk tied to the file's version, ETag, or modification time and size
  (`cache_config`). See [caching](docs/caching.md).
- **Retries, timeouts and hedged requests.** Remote calls retry transient
  failures with backoff and enforce timeouts by default. Turn on `hedge_config`
  to send a slow `stat` or `read` again and take the first answer. See
  [configuration](docs/configuration.md).
- **Observability.** Query request counts and durations with `opendal_metrics()`,
  read per-query HTTP totals in `EXPLAIN ANALYZE` and DuckDB's query profiler,
  log each request and retry in DuckDB's `HTTP` and `OpenDAL` logs, and check
  URL resolution with `opendal_info`. See [observability](docs/observability.md).
- **Coexistence with `httpfs` and `azure`.** Load `httpfs` and `azure` before
  `opendal`, and control shared schemes such as `s3://` with
  `opendal_override_schemes`. See [coexistence](docs/coexistence.md).

## Documentation

User guides live in [docs/](docs/README.md):

- [Services](docs/services/README.md): supported schemes, URL formats and
  `CREATE SECRET` examples.
- [Configuration](docs/configuration.md): secrets, scopes, global defaults,
  concurrency, retries, timeouts and hedging.
- [Caching](docs/caching.md): in-memory and on-disk read caching.
- [Table functions](docs/table-functions.md): `opendal_ls`, `opendal_stat`,
  `opendal_du`, `opendal_copy`, `opendal_info`, `opendal_schemes`,
  `opendal_metrics` and `opendal_version()`.
- [Coexistence](docs/coexistence.md): using `opendal` alongside `httpfs`,
  `azure` and DuckDB core.
- [Observability](docs/observability.md): `opendal_metrics()`, per-query
  profiler stats, and `HTTP` and `OpenDAL` logs.

## Compatibility

Community binaries are built for each DuckDB version. DuckDB installs the
release built for its version, so use the latest DuckDB release to get the
latest services. If no release was built for your DuckDB version,
`INSTALL opendal FROM community` fails with HTTP 404. Upgrade DuckDB, or
[build from source](CONTRIBUTING.md#building) against your DuckDB version and
load the extension with `allow_unsigned_extensions`. Run
`SELECT opendal_version();` to check the installed version.

Each release pins a DuckDB version and an Apache OpenDAL release or revision:

| Extension           | DuckDB | OpenDAL   | Services                                                                                                                                                                                                                                   |
| ------------------- | ------ | --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 0.3.1 (unreleased)  | v2.0.x | `bb5000b` | `akamai`, `azblob`, `azdls`, `azfile`, `exoscale`, `fs`, `gcs`, `hetzner`, `http`, `ibm-cos`, `idrive-e2`, `ionos`, `memory`, `minio`, `neon`, `oci`, `ovhcloud`, `qingstor`, `r2`, `s3`, `scaleway`, `sftp`, `spaces`, `tigris`, `wasabi` |
| 0.3.0               | v2.0.x | `1491b7e` | `azblob`, `azdls`, `azfile`, `fs`, `gcs`, `http`, `memory`, `minio`, `r2`, `s3`, `sftp`                                                                                                                                                    |
| 0.2.0               | v2.0.x | `fce9cde` | `azblob`, `azdls`, `azfile`, `fs`, `gcs`, `http`, `memory`, `s3`                                                                                                                                                                           |
| 0.1.0               | v1.5.x | `3180510` | `fs`, `memory`, `s3`                                                                                                                                                                                                                       |

`v2.0.x` = any patch on the DuckDB v2.0 line. The row lists what that release
shipped; for the services in *your* build run `FROM opendal_schemes();`.

See [GitHub Releases](https://github.com/chitralverma/duckdb-opendal/releases)
for per-version notes and unsigned per-platform binaries, and
[MAINTAINING.md](MAINTAINING.md) for how these versions are upgraded.

To install a downloaded release asset, start `duckdb -unsigned` and run:

```sql
INSTALL 'opendal.<duckdb_version>.<arch>.duckdb_extension';
LOAD opendal;
```

Match `<duckdb_version>` to `SELECT version();` and `<arch>` to
`PRAGMA platform;`. Start later sessions that load `opendal` with
`duckdb -unsigned`. Use `FORCE INSTALL` to replace an existing `opendal`
install.

## Contributing

Bug reports, feature requests and pull requests are welcome. See
[CONTRIBUTING.md](CONTRIBUTING.md) for how to build, test and contribute.

## License

This project is licensed under the MIT License. See [LICENSE](LICENSE). Each
[GitHub release](https://github.com/chitralverma/duckdb-opendal/releases)
ships `THIRD_PARTY_NOTICES.txt` with the licences and copyright notices of
every statically linked third-party component.

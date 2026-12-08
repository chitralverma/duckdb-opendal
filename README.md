# duckdb-opendal

[![CI](https://github.com/chitralverma/duckdb-opendal/actions/workflows/MainDistributionPipeline.yml/badge.svg?branch=main)](https://github.com/chitralverma/duckdb-opendal/actions/workflows/MainDistributionPipeline.yml)
[![DuckDB community extension](https://img.shields.io/badge/DuckDB-community_extension-FFF000?logo=duckdb&logoColor=black)](https://duckdb.org/community_extensions/extensions/opendal)
[![Release](https://img.shields.io/github/v/release/chitralverma/duckdb-opendal)](https://github.com/chitralverma/duckdb-opendal/releases)

Query and write S3, GCS, Azure Blob/Data Lake/Files, MinIO, Cloudflare R2,
HTTP(S) and local files with one DuckDB extension built on
[Apache OpenDAL](https://opendal.apache.org/). Every service gets the same
secrets, table functions, caching, retries and tests.

The extension is called `opendal`. It adds one DuckDB filesystem that serves
every service. `read_parquet`, `read_csv`, `read_json`, `COPY ... TO` and globs
work on each service with plain SQL. To change the service, change the URL and
the secret.

## Quick start

```sql
INSTALL opendal FROM community;
LOAD opendal;
```

These queries need no account:

```sql
-- Query a public file over HTTPS. No secret needed.
SELECT count(*) AS trips, avg(trip_distance) AS avg_miles
FROM 'https://blobs.duckdb.org/data/taxi_2019_04.parquet';

-- Write a partitioned dataset to in-process memory storage.
COPY (SELECT range AS id, range % 3 AS region FROM range(100000))
TO 'memory:///sales' (FORMAT parquet, PARTITION_BY region);

-- Glob it and query it.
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

Create a secret for each bucket, container or prefix. The queries do not
change, and one query can use several services:

```sql
CREATE SECRET lake (
    TYPE s3,
    SCOPE 's3://my-bucket',
    config MAP{'region': 'us-east-1', 'access_key_id': '...', 'secret_access_key': '...'}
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

-- Read from S3 and write to Azure in one statement.
COPY (FROM read_parquet('s3://my-bucket/events/**/*.parquet') WHERE year = 2026)
TO 'azblob://archive/events_2026.parquet';

-- Copy files between clouds without a query.
FROM opendal_copy('s3://my-bucket/events/', 'azblob://archive/events/');
```

Each [service guide](docs/services/README.md) has a working `CREATE SECRET`.

Tune concurrency, retries and caching for each secret, or globally:

```sql
CREATE SECRET lake_hot (
    TYPE s3,
    SCOPE 's3://my-bucket/hot',
    config MAP{'region': 'us-east-1', 'access_key_id': '...', 'secret_access_key': '...'},
    io_config MAP{'read.concurrent': '8', 'read.chunk_size': '16 MiB'},
    retry_config MAP{'max_times': '5'},
    cache_config MAP{'memory_size': '1 GiB', 'disk_path': '/var/cache/duckdb-opendal', 'disk_size': '20 GiB'}
);

SET GLOBAL opendal_cache_config = MAP{'memory_size': '512 MiB'};
```

If a URL does not work, ask `opendal_info`. It shows if the URL is usable,
which secret it matched, and the options in effect:

```sql
SELECT usable, secret_name, sections, message
FROM opendal_info('s3://my-bucket/hot/events/');
```

## Services

| Service                            | Scheme                | Test backend       | Guide                                   |
| ---------------------------------- | --------------------- | ------------------ | --------------------------------------- |
| Local filesystem                   | `fs://`, `file://`    | local disk         | [fs](docs/services/fs.md)               |
| In-process memory                  | `memory://`           | in-process         | [memory](docs/services/memory.md)       |
| Amazon S3 and S3-compatible stores | `s3://`               | MinIO              | [s3-like](docs/services/s3-like.md)     |
| MinIO                              | `minio://`            | MinIO              | [minio-r2](docs/services/minio-r2.md)   |
| Cloudflare R2                      | `r2://`               | Miniflare          | [minio-r2](docs/services/minio-r2.md)   |
| Google Cloud Storage               | `gcs://`              | fake-gcs-server    | [gcs](docs/services/gcs.md)             |
| Azure Blob Storage                 | `azblob://`           | Azurite            | [azure](docs/services/azure.md)         |
| Azure Data Lake Storage Gen2       | `azdls://`            | real Azure account | [azure](docs/services/azure.md)         |
| Azure Files                        | `azfile://`           | real Azure account | [azure](docs/services/azure.md)         |
| HTTP servers (read-only)           | `http://`, `https://` | nginx              | [http](docs/services/http.md)           |

More services are on the [roadmap](#roadmap).

## Features

- **One interface for every service.** URLs have one shape,
  `scheme://authority/path`. Secrets, options and table functions are the same
  for every service.
- **Plain SQL.** DuckDB's readers and writers, globs, Hive partitioning and
  `COPY` work unchanged.
- **Table functions for storage.** List and glob with `opendal_ls`, get
  metadata with `opendal_stat`, sum sizes with `opendal_du`, and copy files
  within or across services with `opendal_copy`. See
  [table functions](docs/table-functions.md).
- **Scoped secrets.** Each bucket, container or prefix can have its own
  credentials and options. The most specific `SCOPE` wins.
- **Retries and timeouts by default.** Remote services retry transient
  failures with backoff, and stop requests that take too long.
- **Parallel remote I/O.** Remote reads and multipart writes run as parallel
  chunks. `io_config` sets the chunk size and concurrency.
- **Caching.** Cache the byte ranges that queries read, in memory and on a
  persistent local disk. Cached data is tied to the object's version, ETag or
  modification time. See [caching](docs/caching.md).
- **Strict URLs and options.** One URL always means one object, so a URL that
  can be read in more than one way, such as one with `%2F`, is an error. So is
  an unknown key or a bad value in an option section.
- **Easy to debug.** `opendal_info` explains how a URL resolves. Reads and
  writes appear in DuckDB's `FileSystem` log.
- **Works next to `httpfs` and `azure`.** You choose which extension serves a
  shared scheme such as `s3://`. See [coexistence](docs/coexistence.md).

## Testing

- Every service runs one shared SQL test suite (`test/sql/common`), plus tests
  for its own rules (`test/sql/services`).
- CI runs the suite on every pull request and on `main`: `fs` and `memory`
  locally, and the other services against the test backends in the
  [services table](#services). `azdls` and `azfile` have no emulator, so they
  run only when real Azure credentials are set.
- The extension builds for Linux (x86_64, arm64), macOS (arm64, x86_64) and
  Windows (x86_64). It does not build for WebAssembly.
- [Coexistence](docs/coexistence.md#differences-from-duckdbs-filesystems) lists
  where the behaviour differs from DuckDB's own filesystems.

## Good to know

- **Load `httpfs` before `opendal`.** Both register the `s3`, `gcs` and `r2`
  secret types, so after `LOAD opendal`, `LOAD httpfs` fails. So does every
  autoload of `httpfs`, for example on a `gs://` or `hf://` URL.
- **Shared schemes.** For `s3://`, `gcs://`, `r2://`, `http://` and
  `https://`, the filesystem loaded last serves the URL.
  `SET opendal_override_schemes = 's3,gcs'` gives `opendal` priority for the
  schemes it lists.
- **Secret syntax.** After `LOAD opendal`, `CREATE SECRET` for the `s3`, `gcs`,
  `r2` and `http` types takes the `opendal` sections (`config`, `io_config` and
  so on). `httpfs` parameters such as `KEY_ID` fail.
- **`file://` needs a secret.** After `LOAD opendal`, a `file://` URL needs a
  `TYPE file` secret with a `root`. Paths without a scheme stay with DuckDB.
- **`http://` and `https://` are read-only**, with no listing or globs. A URL
  with a query string, such as a presigned URL, goes to `httpfs`.

[Coexistence](docs/coexistence.md) has the exact rules.

## Compatibility

Community binaries are built for each DuckDB version. DuckDB installs the
release that was built for its version, so use the latest DuckDB release to get
the latest services. If no release was built for your DuckDB version,
`INSTALL opendal FROM community` fails with HTTP 404. Then upgrade DuckDB, or
[build from source](CONTRIBUTING.md#building) and load the extension with
`allow_unsigned_extensions`. `SELECT opendal_version();` shows the installed
version.

Each release pins a DuckDB version and an Apache OpenDAL release or revision:

| Extension           | DuckDB | OpenDAL   | Services                                                                        |
| ------------------- | ------ | --------- | ------------------------------------------------------------------------------- |
| unreleased (`main`) | v2.0.x | `940b10c` | `azblob`, `azdls`, `azfile`, `fs`, `gcs`, `http`, `memory`, `minio`, `r2`, `s3` |
| 0.2.0               | v2.0.x | `fce9cde` | `azblob`, `azdls`, `azfile`, `fs`, `gcs`, `http`, `memory`, `s3`                |
| 0.1.0               | v1.5.x | `3180510` | `fs`, `memory`, `s3`                                                            |

`v2.0.x` = any patch on the DuckDB v2.0 line. The row lists what that release
shipped; for the services in *your* build run `FROM opendal_schemes();`.

See the [releases](https://github.com/chitralverma/duckdb-opendal/releases) for
per-version notes, and [MAINTAINING.md](MAINTAINING.md) for how these versions
are upgraded.

## Roadmap

Planned work, tracked in issues:

- **More services** ([#6](https://github.com/chitralverma/duckdb-opendal/issues/6)):
  HDFS ([#21](https://github.com/chitralverma/duckdb-opendal/pull/21)), SFTP
  ([#19](https://github.com/chitralverma/duckdb-opendal/pull/19)), WebDAV, FTP,
  SMB, Alibaba Cloud OSS, Tencent COS, Huawei OBS, Backblaze B2, OpenStack
  Swift, Hugging Face, Google Drive, OneDrive, Dropbox and more.
- **Presigned URLs** ([#66](https://github.com/chitralverma/duckdb-opendal/pull/66))
  and object versions ([#60](https://github.com/chitralverma/duckdb-opendal/issues/60)).
- **Request metrics and logs in SQL**
  ([#5](https://github.com/chitralverma/duckdb-opendal/issues/5),
  [#76](https://github.com/chitralverma/duckdb-opendal/issues/76),
  [#77](https://github.com/chitralverma/duckdb-opendal/issues/77)).
- **Data integrity checks**
  ([#74](https://github.com/chitralverma/duckdb-opendal/issues/74)), adaptive
  concurrency ([#73](https://github.com/chitralverma/duckdb-opendal/issues/73))
  and hedged requests
  ([#72](https://github.com/chitralverma/duckdb-opendal/issues/72)).
- **DuckDB's scheme aliases**, such as `gs://`, `s3a://`, `az://` and
  `abfss://` ([#63](https://github.com/chitralverma/duckdb-opendal/issues/63)).

## Documentation

User guides live in [docs/](docs/README.md):

- [Services](docs/services/README.md): one guide per service, each with a
  working `CREATE SECRET`.
- [Configuration](docs/configuration.md): secrets and scopes, global defaults,
  concurrency, retries, timeouts.
- [Caching](docs/caching.md): in-memory and on-disk read caching.
- [Table functions](docs/table-functions.md): `opendal_ls`, `opendal_du`,
  `opendal_copy`, and the other functions.
- [Coexistence](docs/coexistence.md): schemes that DuckDB core and its core
  extensions also serve.

## Contributing

Bug reports, feature requests and pull requests are welcome. See
[CONTRIBUTING.md](CONTRIBUTING.md) for the developer guide (build, test and
architecture).

## License

This project is licensed under the MIT License. See [LICENSE](LICENSE).

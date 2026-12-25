# duckdb-opendal (`opendal`)

A DuckDB extension that integrates [Apache OpenDAL](https://opendal.apache.org/) as a virtual filesystem, enabling transparent read and write access to multiple storage services through a unified SQL interface.

Query, glob, and write files (Parquet, CSV, JSON, etc.) directly on remote and local storage using standard SQL.

---

## Installation

Install the signed extension from the DuckDB community repository:

```sql
INSTALL opendal FROM community;
LOAD opendal;
```

> **Requires DuckDB ≥ 2.0.0.** Community binaries are per DuckDB version; older
> DuckDB returns HTTP 404 on `INSTALL`. See [Compatibility](#compatibility).

---

## Key Features

- **Unified Virtual Filesystem**: Serve files from multiple storage services directly within DuckDB queries — see [the service guides](docs/services/README.md) for the ones supported today, with more services coming soon.
- **Table Functions**: Inspect and manage storage from SQL — list, stat, measure and copy objects, and check what a URL resolves to. See [the table-function reference](docs/table-functions.md).
- **Scoped Secrets**: Configure credentials, custom endpoints, and regions with bucket/path specificity using DuckDB's native secret manager.
- **Tuning**: Retry behavior, timeout ceilings, concurrent request limits, and data caching per secret or globally.
- **Built-in Data Caching**: In-memory and on-disk caching of the byte ranges queries actually read, without any query changes. See [Caching](docs/caching.md).
- **Observability**: Counts of the operations, HTTP requests, errors and retries for each service, per-query stats in `EXPLAIN ANALYZE` and DuckDB's query profiler, and a DuckDB log entry for each HTTP request and retry of a query. See [Observability](docs/observability.md).
- **Coexistence**: Use `opendal` next to `httpfs`, `azure` and DuckDB core. See [Coexistence](docs/coexistence.md).

---

## SQL Usage Examples

### 1. Simple Local Read & Write

Ensure the local filesystem root is configured via secrets:

```sql
-- Register a secret for local filesystem access
CREATE SECRET local_root (
    TYPE fs,
    SCOPE 'fs://',
    config MAP{'root': '.'}
);

-- Write a Parquet file to a relative path
COPY (SELECT range AS id, range * 2 AS doubled FROM range(1000))
TO 'fs:///output_data.parquet' (FORMAT parquet);

-- Read the Parquet file back
SELECT count(*), sum(doubled)
FROM read_parquet('fs:///output_data.parquet');
```

### 2. S3 / Object Storage Configuration

Configure S3 options under a scoped secret:

```sql
CREATE SECRET warehouse (
    TYPE s3,
    SCOPE 's3://warehouse-bucket',
    config MAP{
        'access_key_id': 'your-access-key',
        'secret_access_key': 'your-secret-key',
        'region': 'us-east-1',
        'endpoint': 'http://127.0.0.1:9000'
    },
    io_config MAP{
        'read.concurrent': '4',
        'read.chunk_size': '8 MiB',
        'write.concurrent': '4',
        'write.chunk_size': '8 MiB'
    },
    retry_config MAP{
        'max_times': '5',
        'max_delay': '30s'
    }
);

-- Read from the S3 bucket
SELECT * FROM read_parquet('s3://warehouse-bucket/data/**/*.parquet');
```

### 3. Storage Utilities & Table Functions

```sql
-- Stat a file
SELECT * FROM opendal_stat('s3://warehouse-bucket/data/file.parquet');

-- List directory contents recursively
SELECT name, metadata.content_length
FROM opendal_ls('s3://warehouse-bucket/data/', recursive := true);

-- Calculate disk usage rollup
SELECT directory, file_count, total_size
FROM opendal_du('s3://warehouse-bucket/data/');

-- Copy files across services
SELECT * FROM opendal_copy(
    's3://warehouse-bucket/data/input.csv',
    'fs:///local_backups/backup.csv'
);
```

---

## Compatibility

**Use the latest DuckDB release to get the latest services.** Community binaries
are published per DuckDB version and the extension is built for the current
stable release, so available services and fixes track the build for *your*
DuckDB. On older DuckDB, `INSTALL opendal FROM community` returns HTTP 404 —
upgrade to the latest patch, or [build from source](CONTRIBUTING.md#building)
against your version and load with `allow_unsigned_extensions`. Check your
installed version with `SELECT opendal_version();`.

Each release pins a DuckDB version and an Apache OpenDAL release or revision:

| Extension           | DuckDB | OpenDAL   | Services                                                                                |
| ------------------- | ------ | --------- | --------------------------------------------------------------------------------------- |
| 0.3.1 (unreleased)  | v2.0.x | `1491b7e` | `azblob`, `azdls`, `azfile`, `fs`, `gcs`, `http`, `memory`, `minio`, `r2`, `s3`, `sftp` |
| 0.3.0               | v2.0.x | `1491b7e` | `azblob`, `azdls`, `azfile`, `fs`, `gcs`, `http`, `memory`, `minio`, `r2`, `s3`, `sftp` |
| 0.2.0               | v2.0.x | `fce9cde` | `azblob`, `azdls`, `azfile`, `fs`, `gcs`, `http`, `memory`, `s3`                        |
| 0.1.0               | v1.5.x | `3180510` | `fs`, `memory`, `s3`                                                                    |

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

---

User guides live in [docs/](docs/README.md):

- [Services](docs/services/README.md) — one guide per service, each with a
  working `CREATE SECRET`.
- [Configuration](docs/configuration.md) — secrets and scopes, global defaults,
  concurrency, retries, timeouts.
- [Caching](docs/caching.md) — in-memory and on-disk read caching.
- [Table functions](docs/table-functions.md) — `opendal_ls`, `opendal_du`,
  `opendal_copy`, and friends.
- [Coexistence](docs/coexistence.md) — schemes that DuckDB core and its core
  extensions also serve.
- [Observability](docs/observability.md) — `opendal_metrics()`, per-query
  profiler stats, and DuckDB `HTTP` and `OpenDAL` logs.

---

## Contributing

Bug reports, feature requests, and pull requests are welcome. See
[CONTRIBUTING.md](CONTRIBUTING.md) for the developer guide (build, test, and
architecture).

---

## License

This project is licensed under the MIT License. See [LICENSE](LICENSE) for details.
Each [GitHub release](https://github.com/chitralverma/duckdb-opendal/releases) ships `THIRD_PARTY_NOTICES.txt` with the licenses and copyright notices of every statically linked third-party component.

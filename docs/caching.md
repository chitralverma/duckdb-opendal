# Caching

You can cache repeated reads in three ways, with no change to your queries.
Pick one: caching the same bytes twice wastes memory.

|                  | DuckDB external file cache  | OpenDAL data cache              | `cache_httpfs`          |
| ---------------- | --------------------------- | ------------------------------- | ----------------------- |
| Setup            | none, on by default         | `cache_config`                  | `LOAD` and wrap         |
| Stores data in   | memory (buffer pool)        | memory, and disk if you want    | disk (default)          |
| Survives restart | no                          | with `disk_path`                | yes                     |
| Applies to       | `s3`, `gcs`, `http(s)` URLs | `opendal` schemes, not `memory` | any filesystem, by name |

Use DuckDB's cache for data on S3, GCS or HTTP. Use the OpenDAL data cache for
the Azure services and `fs`, or for a disk cache without another extension. Use
`cache_httpfs` for large remote data that you scan often, or for its metadata
caching and profiling.

## 1. DuckDB's external file cache (default)

DuckDB keeps byte ranges of remote files in its buffer pool. It decides from
the URL alone whether a file is remote: the
[claimed schemes](coexistence.md#claimed-schemes) of `httpfs` and `azure` are
remote, except `abfs://`. So DuckDB does not cache `azblob`, `azdls`, `azfile`,
`minio` and `fs` URLs. `SET cache_local_files = true` caches them too, but also
every local file.

```sql
SELECT current_setting('enable_external_file_cache');   -- true

SELECT * FROM read_parquet('s3://warehouse/data.parquet');

-- What's cached right now:
SELECT path, count(*) AS ranges, sum(nr_bytes) AS bytes
FROM duckdb_external_file_cache()
GROUP BY path;
```

- The cache is in memory only, within DuckDB's memory limit. When memory is
  low, DuckDB drops cached ranges and reads them again when needed.
- Before it uses a cached range, DuckDB checks the size and modification time
  of the file, and its ETag if the service gives one.
- To turn it off, run `SET enable_external_file_cache = false;`.

## 2. The OpenDAL data cache

The extension can cache object data itself, in memory and optionally on disk.
Set `cache_config` globally, or in a secret for one scope. The
[configuration reference](configuration.md#cache_config) lists all keys.

```sql
-- Everything, in memory:
SET GLOBAL opendal_cache_config = MAP{'memory_size': '256 MiB'};

-- One container, with a persistent disk tier:
CREATE SECRET azblob_cached (
    TYPE azblob, SCOPE 'azblob://warehouse',
    config MAP{'account_name': '...', 'account_key': '...'},
    cache_config MAP{
        'memory_size': '256 MiB',
        'disk_path': '/var/cache/duckdb-opendal',
        'disk_size': '8 GiB'
    }
);

SELECT * FROM read_parquet('azblob://warehouse/data.parquet');   -- served via the cache
```

### How it works

- The cache stores objects in chunks of `chunk_size`, and fetches only the
  chunks that a query reads. A Parquet footer costs a few chunks, not the whole
  file. On a miss, one request fetches up to 4 MiB of adjacent chunks.
- It caches object data only, not metadata or listings.
- It identifies an object by its version, its strong ETag, or its modification
  time and size. It caches an object only if it has one of these. A `null`
  version does not count, and `memory://` objects have none.
- Writes, renames and deletes through `opendal` show at once. Changes by other
  tools show within `ttl`, when the cache checks the object again. If only the
  modification time and size identify an object, an overwrite with the same
  size and modification time keeps the old data.
- DuckDB's external file cache skips the files that this cache reads, so the
  bytes are not kept twice.
- If the cache cannot start, for example because `disk_path` is not writable,
  the query runs without the cache and DuckDB logs a warning.

### Which reads share a cache

- Reads share a cache when they have the same scheme, the same bucket,
  container or host, the same secret `config` and the same `cache_config`. So
  the same path in two buckets, or with two sets of credentials, gets separate
  cached data.
- The request settings `io_config`, `retry_config`, `timeout_config` and
  `hedge_config` do not count. A change to them keeps the cache and its data.
- The databases in one DuckDB process share these caches and their size
  limits. Reads that share a cache also share the downloads in progress. So a
  read can wait for a download that started with other request settings, and
  fails if that download fails.
- An endpoint or credentials from environment variables (such as
  `AWS_ENDPOINT_URL`) or a profile do not count either. If they change while
  DuckDB runs, old data can show for up to `ttl`. Give processes that use
  different ones different `disk_path` values.

### The disk tier

- With `disk_path`, the cache also stores up to `disk_size` of data on disk.
  This data stays after a restart.
- `disk_path` is a local directory. DuckDB resolves a relative path from the
  working directory, and `~` to the home directory. With
  `enable_external_access = false`, `disk_path` must be inside
  `allowed_directories`, or the query fails.
- The data on disk is not encrypted. Only the owner can open the directory, but
  anyone with access to that account can read the data. So do not cache an
  encrypted or restricted bucket in a shared or long-lived directory.
- Each cache has its own subdirectory of `disk_path`. In
  [`opendal_info`](table-functions.md#opendal_info), the `disk_path` of the
  `cache` section shows it.
- Only one process at a time can use a subdirectory. Another DuckDB process
  that needs it runs without the cache, with a warning. That process starts to
  use the cache when it restarts, or when it runs
  `PRAGMA opendal_reset_operators` after the first process stops.

## 3. The `cache_httpfs` extension

[`cache_httpfs`](https://github.com/dentiny/duck-read-cache-fs) wraps any DuckDB
filesystem by name, including this one. Its cache is on disk by default. It can
also cache in memory, cache file metadata and profile reads. It removes data
that is least recently used or older than a set age.

```sql
LOAD cache_httpfs;   -- INSTALL cache_httpfs FROM community; first, if needed
SELECT cache_httpfs_wrap_cache_filesystem('OpenDalFileSystem');

SELECT * FROM read_parquet('fs:///data/big.parquet');   -- now cached by cache_httpfs
```

- By default it turns off DuckDB's external file cache. To use both, run
  `SET enable_external_file_cache = true;`.
- `cache_httpfs` loads `httpfs`, so load it before `opendal`. The filesystems it
  wraps win over `opendal` on [shared schemes](coexistence.md#terms), even with
  `opendal_override_schemes`. See
  [which filesystem serves a URL](coexistence.md#which-filesystem-serves-a-url).

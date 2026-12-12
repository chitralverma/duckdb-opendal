# Table functions

Inspect and manage storage from SQL. Every function takes URLs in the usual
`scheme://authority/path` form and uses the same secrets as reads and writes.

| Function                                              | Use it to                                          |
| ----------------------------------------------------- | -------------------------------------------------- |
| [`opendal_ls`](#opendal_ls)                           | List a directory, or match a glob                  |
| [`opendal_stat`](#opendal_stat)                       | Get metadata for one object                        |
| [`opendal_du`](#opendal_du)                           | Total up sizes per directory                       |
| [`opendal_copy`](#opendal_copy)                       | Copy files within or across services               |
| [`opendal_info`](#opendal_info)                       | Check whether a URL is usable                      |
| [`opendal_schemes`](#opendal_schemes)                 | See which services this build supports             |
| [`opendal_metrics`](observability.md#opendal_metrics) | Count operations, requests and retries             |
| `opendal_version()`                                   | Extension and OpenDAL versions (a scalar function) |

## `opendal_ls`

```sql
-- A directory
SELECT path, metadata.content_length FROM opendal_ls('s3://warehouse/data/');

-- Recursively
SELECT * FROM opendal_ls('s3://warehouse/data/', recursive := true);

-- A glob
SELECT * FROM opendal_ls('s3://warehouse/data/**/part-[0-9].parquet');
```

A path without a trailing `/` lists the file at that path and the entries of the
directory at that path. It does not return other paths that start with it, such
as `a.parquet.bak` for `a.parquet`.

A case-insensitive file system, such as on macOS or Windows, finds `B.parquet`
for a stored `b.parquet`, but its listing does not return that name. Then the
file is listed with the path as given. With `start_after`, the call fails: give
the name as it is stored. A directory name in another case needs a trailing `/`.

A path that contains a wildcard switches to glob mode: see
[Glob patterns](#glob-patterns). In glob mode, the pattern sets the depth and
`recursive` has no effect.

Options: `recursive`, `start_after`, `versions`, `deleted`.

Entries stream in whatever order the service returns them — add `ORDER BY` if
you need a stable order.

## `opendal_stat`

```sql
SELECT * FROM opendal_stat('s3://warehouse/data/file.parquet');
```

Optional arguments, all passed to the service: `version`, `if_match`,
`if_none_match`, `if_modified_since`, `if_unmodified_since`.

```sql
SELECT * FROM opendal_stat(
    's3://warehouse/data/file.parquet',
    if_modified_since := TIMESTAMP '2026-01-01'
);
```

## `opendal_du`

```sql
SELECT directory, file_count, total_size FROM opendal_du('s3://warehouse/data/');
```

Rolls sizes up per parent directory. Accepts a file, a directory with or
without a trailing `/`, or a [glob](#glob-patterns); files and glob matches are
grouped by their parent. If a file and a directory have the same path, a path
without a trailing `/` names the file.
Also takes `start_after`, `versions` and `deleted`. They apply to a file too,
so a file with one of these options needs a service that can list. A file name
in another case follows the [`opendal_ls`](#opendal_ls) rule. With
`versions`, each version counts as a file. With `deleted`, each deleted entry
counts as a file too. Both also count a file that has no current version. If
the service does not support an option, the query fails.

## `opendal_copy`

```sql
-- One file, across services
SELECT * FROM opendal_copy(
    's3://warehouse/input.parquet',
    'azblob://backup/output.parquet'
);

-- A whole tree (destination is a prefix)
SELECT * FROM opendal_copy('s3://warehouse/data/', 'azblob://backup/data/');

-- Everything matching a glob
SELECT * FROM opendal_copy('s3://warehouse/data/**/*.parquet', 'azblob://backup/');
```

Returns one row per copied object — `source`, `destination`, `bytes_copied`,
`metadata` — as each copy commits. For a directory or [glob](#glob-patterns)
source, each file keeps its path relative to the fixed part of the source. A
directory source works with or without a trailing `/`, as for
[`opendal_du`](#opendal_du). A directory or glob source needs a service that can
list.

Options: `if_not_exists`, `if_match`, `if_none_match`, `if_version_match`,
`if_version_not_match` (conditions on the destination), `concurrent`,
`chunk_size`, and (single file only) `source_version` and
`source_content_length_hint`. A condition the service does not support fails
before anything is copied; `opendal_info` lists what each service advertises.

Good to know:

- Both URLs use their own matching secret, so cross-service and cross-account
  copies work.
- When both URLs have the same authority and secret, the copy runs on the
  server if the service can copy. Otherwise the data streams through the
  extension in bounded chunks.
- A copy is a side effect, not part of the transaction: rolling back the query
  does not undo it. Nothing is copied until the function is actually scanned, so
  `LIMIT 0` copies nothing.

## `opendal_info`

```sql
SELECT * FROM opendal_info('s3://warehouse/data/');
```

The first thing to run when a URL misbehaves:

| Column         | Meaning                                                                                           |
| -------------- | ------------------------------------------------------------------------------------------------- |
| `scheme`       | The URL's scheme                                                                                  |
| `supported`    | Whether this build includes that service                                                          |
| `secret_name`  | Which secret matched, or `NULL`                                                                   |
| `usable`       | Whether the URL can actually be served                                                            |
| `root`         | The resolved root, when usable                                                                    |
| `capabilities` | What the service supports (read, write, copy, versioning, …)                                      |
| `message`      | Why it is not usable — including a hint about the missing secret — or why the cache did not start |
| `sections`     | The option sections in effect, when usable (see below)                                            |

`sections` shows the options in effect for the URL, after the secret merges
over the global settings. It maps each section name, such as `retry` or `cache`,
to that section's keys and values. `io` is always in the map. A section that is
off is not. `metrics` has no keys besides `enabled`, so it shows as
`metrics={}`. A key that is not in the map keeps its default from the
[option reference](configuration.md#option-reference), if it has one.

The sections are in a fixed order, the same for every service. From the service
outwards, each section wraps the sections before it. So `timeout`, which comes
after `hedge`, covers a request and its
[hedges](configuration.md#hedge_config). And `retry`, which comes after
`timeout`, retries an attempt that timed out. The keys of `io` are
outside this order. The `read.*` and `write.*` keys split each file read or
write into requests, and each request then passes through all sections. The
parts of one write share one retry count, as
[`retry_config`](configuration.md#retry_config) explains. `concurrent_limit`
applies to each HTTP request inside all sections except `metrics` (see
[`io_config`](configuration.md#io_config) and
[HTTP metrics](observability.md#http-metrics)).

For example, on an `s3` URL with `opendal_retry_config` set to
`MAP{'max_times': '5'}`:

```sql
SELECT sections FROM opendal_info('s3://warehouse/data/');
-- {timeout={operation_timeout=30s, io_timeout=2m, list_timeout=2m}, io={read.concurrent=4, read.chunk_size=8 MiB, write.concurrent=4}, retry={max_times=5, factor=4, jitter=true, min_delay=100ms, max_delay=10s}, metrics={}}
```

## `opendal_schemes`

```sql
FROM opendal_schemes();
```

One row per service compiled into your build, including aliases such as `file`
for `fs`. Needs no secret.

## Glob patterns

DuckDB's `read_*` functions, `glob()`, `opendal_ls`, `opendal_du` and
`opendal_copy` expand a path that contains `*`, `[` or `{`. The fixed part of
the path ends at the last `/` before the first wildcard. The extension lists
from there. Without `start_after`, `versions` or `deleted`, a pattern such as
`year=*/month=11/*.parquet` lists only the directories that can match. On an
object store, each of these directories costs one list request for each page of
entries in it. On `s3`, `minio` and `r2`, such a pattern first reads one page
of the listing of everything below the fixed part. If that page holds the whole
listing, the glob costs one request. Otherwise the glob lists the directories
after that page arrives, so it costs one request more, and on a large prefix it
waits for that page. On services that list recursively, such as `s3`, `gcs` and
`azblob`, a `**` component lists everything below it in one listing. This costs
fewer requests on a tree of many small directories.

| Pattern            | Matches                                                                                                         |
| ------------------ | --------------------------------------------------------------------------------------------------------------- |
| `*`                | Zero or more characters in one path component                                                                   |
| `**`               | Zero or more path components                                                                                    |
| `[ab]`, `[a-z]`    | One character in the set or range                                                                               |
| `[!a-z]`, `[^a-z]` | One character that is not in the set or range                                                                   |
| `{a,b}`            | One of the alternatives, in one path component. Unlike shell brace expansion, it matches only names that exist. |
| A trailing `/`     | Directories only                                                                                                |

- Matching is case-sensitive.
- A percent-encoded character is literal. To match a `*`, `[` or `{` in a name,
  write `%2A`, `%5B` or `%7B`.
- A URL cannot contain `?`: it goes to
  [another filesystem](coexistence.md#which-filesystem-serves-a-url). To match
  a `?` in a name, write `%3F`.
- `opendal_ls` returns each file and directory that matches, as it does for a
  path without a wildcard. `read_*` functions, `glob()`, `opendal_du` and
  `opendal_copy` use the matching files only.

A malformed pattern fails before any listing, with `invalid glob pattern` and
the reason:

| Pattern                | Problem                                | Fix                                                |
| ---------------------- | -------------------------------------- | -------------------------------------------------- |
| `**.parquet`           | `**` is part of a longer component     | Write `**/*.parquet`                               |
| `data/*/../a.parquet`  | `.` or `..` after the first wildcard   | Remove the component                               |
| `part=[1`, `part={1,2` | A `[` or `{` is not closed             | Close it, or write `%5B` or `%7B` for a literal    |
| `[z-a]`                | The range is reversed                  | Write `[a-z]`                                      |

[Differences from DuckDB's filesystems](coexistence.md#differences-from-duckdbs-filesystems)
compares this syntax with DuckDB's.

## Entry metadata

`opendal_ls`, `opendal_du`, `opendal_stat` and `opendal_copy` all return a
nested `metadata` struct:

- `mode` — `file`, `directory` or `unknown`
- `content_length` — size in bytes
- `last_modified` — timestamp, when the service reports one
- `etag`, `version`, `content_type`, `content_md5`, `content_encoding`,
  `content_disposition`, `cache_control` — nullable strings
- `is_current`, `is_deleted` — for version-aware listings
- `user_metadata` — `MAP(VARCHAR, VARCHAR)`

Listings return whatever metadata the service includes in its response; fields
it omits are `NULL`. Use `opendal_stat` when you need a complete picture of one
object.

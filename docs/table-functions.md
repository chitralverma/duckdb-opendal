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

## Paths

`opendal_ls`, `opendal_stat`, `opendal_du` and `opendal_copy` read a path the
same way, as `ls`, `stat`, `du` and `cp` do on Linux:

| Path                       | Names                                                                                                                                                        |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Ends with `/`, or the root | The directory. A missing directory gives no rows: on an object store, a directory exists only while it holds entries. `opendal_stat` fails with `NotFound`.  |
| Contains a wildcard        | The matches of the [glob](#glob-patterns). No match gives no rows. `opendal_stat` takes no glob.                                                             |
| Any other path             | The file at the path, else the directory `path/`. If both exist, the file: add `/` for the directory. If neither exists, the function fails with `NotFound`. |

- A path does not match the paths that start with it: `…/data` does not name
  `data.csv`. Use `…/data*` for a prefix match.
- A file needs `stat` access only. A directory or a glob also needs `list`
  access, which `http` does not have.
- `start_after`, `versions` and `deleted` apply to what the path names. A file
  is listed only if its path sorts after `start_after`. With `versions` or
  `deleted`, a deleted file or directory also counts: a file path lists the
  versions of that file.
- On `fs`, a symbolic link names its target, and a broken link names nothing.
  A fifo is an entry with size 0, which `opendal_copy` does not copy.
- A directory without a trailing `/` costs one or two `stat` requests before
  the listing. With `versions` or `deleted`, one listing of the paths that
  start with the path replaces them. With an option, `opendal_stat` does not
  look for `path/`.

## `opendal_ls`

```sql
-- A directory
SELECT path, metadata.content_length FROM opendal_ls('s3://warehouse/data/');

-- Recursively
SELECT * FROM opendal_ls('s3://warehouse/data/', recursive := true);

-- A glob
SELECT * FROM opendal_ls('s3://warehouse/data/**/part-[0-9].parquet');
```

A file gives one row and a directory gives its entries: see [Paths](#paths). A
path that contains a wildcard switches to glob mode: see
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

Counts the entries that `opendal_ls` lists for the same [path](#paths) with
`recursive`, except directories, and rolls their sizes up per parent directory.
Also takes `start_after`, `versions` and `deleted`.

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

Copies the files that the source [path](#paths) names. Returns one row per
copied object — `source`, `destination`, `bytes_copied`, `metadata` — as each
copy commits. For a directory or [glob](#glob-patterns) source, each file keeps
its path relative to the fixed part of the source.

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

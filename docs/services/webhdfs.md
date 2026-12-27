# `webhdfs://` — WebHDFS

Reads and writes HDFS over the WebHDFS HTTP REST API. Use it when DuckDB cannot
reach NameNode RPC or DataNode data-transfer ports directly. When direct RPC
access is available, [`hdfs://`](hdfs.md) is faster and supports server-side
rename and conditional writes.

## URL

```text
webhdfs://namenode.example.com:9870/path/to/file
```

The authority is the WebHDFS NameNode host and port. The extension turns a
non-empty URL authority into `http://<authority>`, which overrides `endpoint`
in a secret. The rest of the URL is the path.

To use HTTPS or a custom endpoint path, set `endpoint` in the secret and leave
the URL authority empty (`webhdfs:///path/to/file`, three slashes).

## Secret

```sql
CREATE SECRET webhdfs_warehouse (
    TYPE webhdfs,
    SCOPE 'webhdfs://namenode.example.com:9870',
    config MAP{
        'user_name': 'analytics',
        'atomic_write_dir': '/tmp/opendal',
        'disable_list_batch': 'true'
    }
);

SELECT * FROM read_parquet('webhdfs://namenode.example.com:9870/data/events.parquet');
```

For HTTPS, set `endpoint` and use an empty URL authority:

```sql
CREATE SECRET webhdfs_tls (
    TYPE webhdfs,
    SCOPE 'webhdfs://',
    config MAP{
        'endpoint': 'https://namenode.example.com:9871',
        'delegation': '<token>',
        'atomic_write_dir': '/tmp/opendal',
        'disable_list_batch': 'true'
    }
);

SELECT * FROM read_parquet('webhdfs:///data/events.parquet');
```

For all `config` keys, see the OpenDAL
[`webhdfs` configuration reference](https://opendal.apache.org/services/webhdfs/#configuration-reference).

## Emulator

The [`test/services/webhdfs/`](../../test/services/webhdfs/) tier runs the
MiniDFS image and publishes its WebHDFS HTTP proxy on a dynamic host port. The
proxy rewrites DataNode redirect locations back through the proxy address so
clients need only one host port.

## Notes

- **Set `atomic_write_dir` for large writes.** Without `atomic_write_dir`,
  `write_can_multi` is `false` and multi-chunk writes fail with `Unsupported`.
  Set `atomic_write_dir` to a writable staging directory on HDFS (such as
  `'/tmp/opendal'`). The writer uploads each block there, joins them with
  `op=CONCAT`, and renames the file into place.
- **Overwriting an existing file with `COPY ... TO`.** OpenDAL's `webhdfs`
  backend supports neither `rename` nor `copy`. When overwriting an existing
  file on a scheme outside DuckDB's built-in remote list, DuckDB writes to a
  temporary file and moves it onto the target, which fails on `webhdfs://`.
  Pass `USE_TMP_FILE false` to `COPY ... TO` when overwriting an existing file.
- **Directories with more than 1,000 entries.** By default OpenDAL lists
  directories with `LISTSTATUS_BATCH` (requires HDFS 2.8 or newer). In OpenDAL
  `bb5000b`, `LISTSTATUS_BATCH` sends `startAfter` instead of Hadoop's
  lowercase `startafter`, so listings that span more than one batch (default
  1,000 entries) fail on the second page. Set `'disable_list_batch': 'true'` in
  `config` to list with `LISTSTATUS`.
- **Unsupported operations and options.** `webhdfs` does not support
  server-side `rename`, `copy`, recursive listing, or `write_with_if_not_exists`.
  `opendal_copy` streams data through DuckDB and rejects `if_not_exists := true`.
- **Observability and caching.** WebHDFS sends HTTP requests through OpenDAL,
  so HTTP metrics, query profiling, `HTTP` logs, and
  [`concurrent_limit`](../configuration.md#io_config) apply. On a cold
  [data cache](../caching.md) read, WebHDFS `op=OPEN` returns no ETag or
  `Content-Range` header. The cache layer cancels one initial probe request
  (`http_connection_errors_total` increases by 1), calls `GETFILESTATUS`, and
  then caches the chunk. DuckDB's
  [external file cache](../caching.md#duckdbs-external-file-cache) does not
  keep `webhdfs://` data by default.

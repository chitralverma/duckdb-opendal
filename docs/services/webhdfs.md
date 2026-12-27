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
non-empty URL authority into `http://<authority>`. The rest of the URL is the
path.

To use HTTPS or a custom endpoint path, set `endpoint` in the secret, scope it
to `'webhdfs:///'`, and leave the URL authority empty (`webhdfs:///path/to/file`,
three slashes). Combining a non-empty URL authority with a secret that sets
`endpoint` fails with an error so an HTTPS endpoint cannot be downgraded to
HTTP.

## Secret

```sql
CREATE SECRET webhdfs_warehouse (
    TYPE webhdfs,
    SCOPE 'webhdfs://namenode.example.com:9870',
    config MAP{
        'user_name': 'analytics',
        'atomic_write_dir': '/tmp/opendal'
    }
);

SELECT * FROM read_parquet('webhdfs://namenode.example.com:9870/data/events.parquet');
```

For HTTPS, set `endpoint`, scope the secret to `'webhdfs:///'`, and use an
empty URL authority:

```sql
CREATE SECRET webhdfs_tls (
    TYPE webhdfs,
    SCOPE 'webhdfs:///',
    config MAP{
        'endpoint': 'https://namenode.example.com:9871',
        'delegation': '<token>',
        'atomic_write_dir': '/tmp/opendal'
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
  multi-chunk writes fail with `Unsupported` (`capabilities['write_can_multi']`
  is `false` in `opendal_info`). Set `atomic_write_dir` to a writable staging
  directory on HDFS (such as `'/tmp/opendal'`). The writer uploads each block
  there, joins them with `op=CONCAT`, and renames the file into place.
- **Overwriting an existing file with `COPY ... TO`.** `webhdfs://` supports
  neither server-side `rename` nor `copy`. When overwriting an existing file on
  a scheme outside DuckDB's built-in remote list, DuckDB writes to a temporary
  file and moves it onto the target, which fails on `webhdfs://`. Pass
  `USE_TMP_FILE false` to `COPY ... TO` when overwriting an existing file.
- **Directory listing mode.** By default `webhdfs://` sets `disable_list_batch`
  to `'true'` and lists directories with `LISTSTATUS`, because
  `LISTSTATUS_BATCH` fails past the first page on Hadoop WebHDFS. Set
  `'disable_list_batch': 'false'` in `config` only if your server requires
  batched listing and directories fit in one batch.
- **Unsupported operations and options.** `webhdfs://` does not support
  server-side `rename`, `copy`, recursive listing, or atomic conditional create
  (`if_not_exists`). Exclusive file creation (`COPY ... TO` a new path) checks
  existence before writing, so concurrent writers to the same new path can race.
  `opendal_copy` streams data through DuckDB and rejects `if_not_exists := true`.
- **Missing `root` directory.** If a secret sets `root` to a directory that does
  not exist, the first access creates it with `MKDIRS`, even for a read. Create
  `root` ahead of time for read-only accounts.
- **Observability and caching.** WebHDFS uses HTTP, so HTTP metrics, query
  profiling, `HTTP` logs, and
  [`concurrent_limit`](../configuration.md#io_config) apply. On a cold
  [data cache](../caching.md) (`cache_config`) read, WebHDFS `op=OPEN` returns
  no ETag or `Content-Range` header. The data cache cancels one initial read
  probe (`http_connection_errors_total` increases by 1), calls `GETFILESTATUS`,
  and then caches the chunk. DuckDB's
  [external file cache](../caching.md#duckdbs-external-file-cache) does not
  keep `webhdfs://` data by default.

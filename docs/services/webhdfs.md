# `webhdfs://`, `swebhdfs://` — WebHDFS

Reads and writes HDFS over the WebHDFS HTTP REST API. One service serves both
`webhdfs://` (HTTP) and `swebhdfs://` (HTTPS). Use it when DuckDB cannot reach
NameNode RPC or DataNode data-transfer ports, or when access goes through an
HTTP gateway such as Knox or HttpFS. When direct RPC access is available,
[`hdfs://`](hdfs.md) is faster and supports server-side rename and conditional
writes.

## URL

```text
webhdfs://namenode.example.com:9870/path/to/file
swebhdfs://namenode.example.com:9871/path/to/file
```

The authority is the WebHDFS NameNode host and port. `webhdfs://` connects over
HTTP (`http://<authority>`), and `swebhdfs://` connects over HTTPS
(`https://<authority>`). The rest of the URL is the path.

To set a custom endpoint path (such as a Knox or HttpFS gateway path), set
`endpoint` in the secret. A URL authority that matches the `endpoint` host and
port keeps the secret `endpoint` (including its scheme and path prefix), or you
can leave the URL authority empty (`swebhdfs:///path/to/file` or
`webhdfs:///path/to/file`, three slashes) and scope the secret to
`'swebhdfs:///'` or `'webhdfs:///'`. Omitting a port uses the standard HTTP or
HTTPS port (`80` or `443`), so include the port in the URL when `endpoint` uses
a non-default port such as `9870` or `9871`. A mismatched URL authority fails
with an error. `swebhdfs://` rejects non-HTTPS endpoints and requires either a
URL authority or an `https://` `endpoint`.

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

For HTTPS, use `swebhdfs://` with `TYPE swebhdfs`:

```sql
CREATE SECRET swebhdfs_warehouse (
    TYPE swebhdfs,
    SCOPE 'swebhdfs://namenode.example.com:9871',
    config MAP{
        'delegation': '<token>',
        'atomic_write_dir': '/tmp/opendal'
    }
);

SELECT * FROM read_parquet('swebhdfs://namenode.example.com:9871/data/events.parquet');
```

For a gateway with a path prefix, set `endpoint` in the secret:

```sql
CREATE SECRET swebhdfs_gateway (
    TYPE swebhdfs,
    SCOPE 'swebhdfs://knox.example.com:8443',
    config MAP{
        'endpoint': 'https://knox.example.com:8443/gateway/default',
        'delegation': '<token>',
        'atomic_write_dir': '/tmp/opendal'
    }
);

SELECT * FROM read_parquet('swebhdfs://knox.example.com:8443/data/events.parquet');
```

`TYPE webhdfs` and `TYPE swebhdfs` are separate secret types. Use the one
matching the scheme in your URLs.

For all `config` keys, see the OpenDAL
[`webhdfs` configuration reference](https://opendal.apache.org/services/webhdfs/#configuration-reference).

## Emulator

The [`test/services/webhdfs/`](../../test/services/webhdfs/) tier runs the
MiniDFS image and publishes its WebHDFS HTTP proxy on a dynamic host port. The
proxy rewrites DataNode redirect locations back through the proxy address so
clients need only one host port.

## Notes

- **Direct DataNode HTTP redirects.** On each read and write, the NameNode
  redirects the client to a DataNode HTTP port (default `9864`, or `9865` for
  HTTPS) at the host name or address the NameNode returns. DuckDB must reach
  each DataNode HTTP address directly, or connect through a gateway (such as
  Knox or HttpFS) that rewrites redirect locations. Clusters behind NAT fail
  without reachable DataNodes or a gateway.
- **Authentication.** WebHDFS supports simple `user_name` or a pre-issued
  Hadoop `delegation` token (for example from the NameNode `GETDELEGATIONTOKEN`
  operation). Kerberos SPNEGO and HTTP Basic authentication are not supported,
  so a gateway (such as Knox) must accept `user_name` or a `delegation` token.
  When neither `user_name` nor `delegation` is set, Hadoop treats the caller as
  the anonymous default user (`dr.who`).
- **Set `atomic_write_dir` for multi-chunk writes.** Without `atomic_write_dir`,
  any write split across more than one chunk (typically files larger than about
  8 MiB) fails with `Unsupported` (`capabilities['write_can_multi']` is `false`
  in `opendal_info`). Set `atomic_write_dir` to a writable staging directory on
  HDFS (such as `'/tmp/opendal'`). The writer uploads each block there, joins
  them with `op=CONCAT`, and renames the file into place. Hadoop WebHDFS forbids
  `op=CONCAT` in encryption zones, so multi-chunk writes with `atomic_write_dir`
  into an encryption zone fail. To write a larger file without
  `atomic_write_dir` (or into an encryption zone), set
  [`io_config`](../configuration.md#io_config) `'write.chunk_size'` above the
  file size (for example `'256 MiB'`) so the extension buffers and uploads it in
  one request.
- **Overwriting an existing file with `COPY ... TO`.** WebHDFS supports neither
  server-side `rename` nor `copy`. When overwriting an existing file on a scheme
  outside DuckDB's built-in remote list, DuckDB writes to a temporary file and
  moves it onto the target, which fails on `webhdfs://` and `swebhdfs://`. Pass
  `USE_TMP_FILE false` to `COPY ... TO` when overwriting an existing file.
- **Directory listing mode.** By default WebHDFS sets `disable_list_batch` to
  `'true'` and lists directories with `LISTSTATUS`, because `LISTSTATUS_BATCH`
  fails past the first page on Hadoop 3.5.0 WebHDFS. Set
  `'disable_list_batch': 'false'` in `config` only if your server supports
  batched listing or directories fit in one batch.
- **Unsupported operations and options.** WebHDFS does not support server-side
  `rename`, `copy`, recursive listing, or atomic conditional create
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
  keep `webhdfs://` or `swebhdfs://` data by default.

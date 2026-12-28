# `webdav://` — WebDAV servers

Files on a WebDAV server (RFC 4918), such as Nextcloud, ownCloud, Apache
`mod_dav`, or `hacdias/webdav`.

## URL

```text
webdav://host/path/to/file
webdav://host:8443/path/to/file
webdav:///path/to/file
```

Without `endpoint` in the secret, the URL authority is the **server** (host name
or IP address, and port if not 443), and the extension connects to
`https://<authority>`.

When `endpoint` is set in the secret, it replaces the URL authority, including
the host and port. Set `endpoint` to connect over plain HTTP, add a server base
path such as `/remote.php/webdav`, or use an empty authority (`webdav:///...`).
Narrow `SCOPE` to the host the secret targets, and include the port in
`endpoint` when it is not the default. Put credentials in the secret, not in
the URL.

Paths are relative to `root` in the secret. Without `root`, they are relative
to the path of `endpoint`.

## Secret

```sql
CREATE SECRET dav (
    TYPE webdav,
    SCOPE 'webdav://dav.example.com',
    config MAP{
        'endpoint': 'https://dav.example.com/remote.php/webdav',
        'username': 'alice',
        'password': '...'
    }
);

SELECT * FROM read_parquet('webdav://dav.example.com/events/2026.parquet');
```

For all `config` keys, see the OpenDAL
[`webdav` configuration reference](https://opendal.apache.org/services/webdav/#configuration-reference).

### Authentication

- `username` and `password` authenticate with HTTP Basic.
- `token` authenticates with HTTP Bearer and takes precedence over `username`
  and `password`.
- Without credentials, requests are anonymous.

### Server options

- Set `disable_depth_infinity` to `'true'` (default `'false'`) for servers that
  reject `PROPFIND` with `Depth: infinity` (such as `hacdias/webdav`, nginx, or
  ownCloud) or silently ignore it and return only the first level with no error
  (such as stock `sabre/dav`, where `**` globs and recursive listings then miss
  nested files; Nextcloud honours `Depth: infinity`). Recursive listings and
  `**` globs then walk directories one level at a time with `Depth: 1`. Set it
  to `'true'` when you are not sure whether your server honours
  `Depth: infinity`.
- Set `disable_create_dir` to `'true'` (default `'false'`) to skip automatic
  parent directory checks and `MKCOL` calls before writes.

## Emulator

The [`hacdias/webdav`](https://github.com/hacdias/webdav) image runs a local
WebDAV server over HTTP (`test/services/webdav/`). It rejects
`Depth: infinity`, so set `disable_depth_infinity` to `'true'`:

```sql
CREATE SECRET webdav_local (
    TYPE webdav,
    SCOPE 'webdav://127.0.0.1:6065',
    config MAP{
        'endpoint': 'http://127.0.0.1:6065',
        'username': 'odfs',
        'password': 'odfs-test-secret',
        'disable_depth_infinity': 'true'
    }
);
```

## Notes

- WebDAV uploads each file in one `PUT` request. The extension buffers writes
  in memory until the file closes, so `write.concurrent` and `write.chunk_size`
  in [`io_config`](../configuration.md#io_config) do not apply. A write uses
  about twice the file size in memory outside DuckDB's `memory_limit`. Use
  `FILE_SIZE_BYTES` or `PARTITION_BY` on `COPY ... TO` to limit each file's
  size.
- A [copy on the server](../table-functions.md#opendal_copy) uses WebDAV
  `COPY`. `COPY ... TO` an existing file writes a temporary file and renames it
  over the target with WebDAV `MOVE`.
- `webdav://` uses HTTP, so [`opendal_metrics()`](../observability.md#http-metrics),
  [query profiling](../observability.md#query-profiling),
  [`HTTP` logs](../observability.md#logs), and
  [`concurrent_limit`](../configuration.md#io_config) apply.
- DuckDB's [external file cache](../caching.md#duckdbs-external-file-cache)
  does not keep `webdav://` data. The extension's [data cache](../caching.md)
  can keep it.
- On a copy within one server, [`opendal_copy`](../table-functions.md#opendal_copy)
  rejects `if_not_exists`, `if_match`, and `if_none_match`. On a copy from
  another service into `webdav://`, enforcement of those options depends on the
  WebDAV server. Test them against your server before relying on them.

# `ftp://` — FTP and FTPS servers

Files on an FTP or explicit FTPS (`AUTH TLS`) server, such as `vsftpd`.

## URL

```text
ftp://host/path/to/file
ftp://host:2121/path/to/file
ftp:///path/to/file
```

Without `endpoint` in the secret, the URL authority is the **server** (host name
or IP address, and port if not 21), and the extension connects over plain FTP
(`ftp://<authority>`).

When `endpoint` is set in the secret, it replaces the URL authority, including
the host and port. Set `endpoint` to use explicit FTPS (`AUTH TLS`) or an empty
authority (`ftp:///...`). Narrow `SCOPE` to the host the secret targets, and
include the port in `endpoint` when it is not 21. Put the user name and password
in the secret, not in the URL.

Paths are relative to `root` in the secret. Without `root`, they are relative
to `/`.

## Secret

```sql
CREATE SECRET files (
    TYPE ftp,
    SCOPE 'ftp://ftp.example.com',
    config MAP{
        'endpoint': 'ftps://ftp.example.com',
        'user': 'alice',
        'password': '...',
        'root': '/data'
    }
);

SELECT * FROM read_parquet('ftp://ftp.example.com/events/2026.parquet');
```

For all `config` keys, see the OpenDAL
[`ftp` configuration reference](https://opendal.apache.org/services/ftp/#configuration-reference).

For an anonymous FTP server, create a secret with `'user': 'anonymous'` (and
`'password'` if the server asks for one). Without a secret, the extension
skips `USER` and `PASS` login, and anonymous servers reject the request with
`530`.

```sql
CREATE SECRET ftp_anon (
    TYPE ftp,
    SCOPE 'ftp://ftp.example.com',
    config MAP{'user': 'anonymous'}
);
```

### TLS (explicit FTPS)

`endpoint` chooses plain FTP or explicit FTPS:

| `endpoint` value                 | Transport              |
| -------------------------------- | ---------------------- |
| Unset (default, uses URL host)   | Plain FTP              |
| `ftp://host[:port]`              | Plain FTP              |
| `ftps://host[:port]`             | Explicit FTPS (TLS)    |
| `host[:port]` (no scheme)        | Explicit FTPS (TLS)    |

Implicit FTPS (TLS from the first byte, port 990) is not supported. Explicit
FTPS checks the server certificate against the system trust store or the PEM
bundle in `SSL_CERT_FILE`.

Servers that require TLS session reuse on data connections, such as `vsftpd`
with its default `require_ssl_reuse=YES`, can fail with
`522 SSL connection failed: session reuse required` after the first few data
transfers (for example on multi-chunk reads of larger files or parallel
queries). Disable that check on the server (set `require_ssl_reuse=NO` in
`vsftpd.conf`). No client setting avoids this error. Use plain FTP or another
service when you cannot change the server setting.

## Emulator

This project tests `ftp://` against `vsftpd` (`garethflowers/ftp-server`,
`test/services/ftp/`) over plain FTP and explicit FTPS. With default container
settings (`FTP_USER=foo`, `FTP_PASS=bar`), the image listens on port 21 over
plain FTP and uses 10 passive ports (`40000-40009`). That 10-port range works
for single files. For multi-file or parallel reads, widen the passive port
range in `vsftpd.conf` as in `test/services/ftp/vsftpd.conf` (see
[Notes](#notes)):

```sh
docker run --rm -p 21:21 -p 40000-40009:40000-40009 \
    -e PUBLIC_IP=127.0.0.1 garethflowers/ftp-server
```

```sql
CREATE SECRET ftp_local (
    TYPE ftp,
    SCOPE 'ftp://127.0.0.1',
    config MAP{
        'user': 'foo',
        'password': 'bar'
    }
);
```

To test explicit FTPS, enable TLS in `vsftpd.conf` with
`require_ssl_reuse=NO` (as in `test/services/ftp/vsftpd.conf`), set
`'endpoint': 'ftps://127.0.0.1:2121'` matching `listen_port`, and point
`SSL_CERT_FILE` at the server CA certificate.

## Notes

- `ftp://` does not expose rename or server-side copy to DuckDB, so
  `COPY ... TO` an existing file fails by default. Pass `USE_TMP_FILE false` to
  overwrite an existing file:

  ```sql
  COPY (SELECT range AS id FROM range(10))
  TO 'ftp://ftp.example.com/events/2026.parquet' (FORMAT parquet, USE_TMP_FILE false);
  ```

- Each write streams to a temporary file (`<name>.<suffix>`) and renames it
  onto the target on close. The FTP account needs rename permission for writes.
  A failed or cancelled write does not remove that temporary file from the
  server.
- [`opendal_copy`](../table-functions.md#opendal_copy) streams files through
  the extension even when source and destination are on the same FTP server.
- Connections use passive mode (`PASV`). Each file transfer and directory
  listing opens a new passive TCP data connection. Writing or listing thousands
  of small files in a short burst can exhaust the client's ephemeral TCP ports
  while sockets wait in `TIME_WAIT`. A small server passive port range (such as
  the 10-port default in `garethflowers/ftp-server`) can also run out of ports
  during multi-file or parallel reads and fail with `500 OOPS: vsf_sysutil_bind`.
  Widen the server's passive port range (as in `test/services/ftp/vsftpd.conf`).
- Each secret opens up to 64 FTP control connections to the server. An
  operation waits up to 10 seconds for a free connection, then fails.
- The service sends no HTTP requests, so
  [`concurrent_limit`](../configuration.md#io_config),
  [HTTP metrics](../observability.md#http-metrics),
  [query profiling](../observability.md#query-profiling), and
  [`HTTP` logs](../observability.md#logs) do not apply.
- DuckDB's [external file cache](../caching.md#duckdbs-external-file-cache)
  does not keep `ftp://` data. The extension's [data cache](../caching.md) can
  keep it. Because FTP reads modification times from `LIST` output (typically
  whole-minute precision, or day precision for older files), an external
  overwrite with the same size and reported timestamp keeps the old data in the
  cache.

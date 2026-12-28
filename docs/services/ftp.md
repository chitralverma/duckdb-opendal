# `ftp://` — FTP and FTPS servers

Files on an FTP or explicit FTPS (`AUTH TLS`) server, such as `vsftpd`.

## URL

```text
ftp://host/path/to/file
ftp://host:2121/path/to/file
ftp:///path/to/file
```

The authority is the **server**: its host name or IP address, and its port if
the port is not 21. Without `endpoint` in the secret, the extension connects
over plain FTP (`ftp://<authority>`).

To use explicit FTPS (`AUTH TLS`) or an empty authority (`ftp:///...`), set
`endpoint` in the secret. Put the user name and password in the secret, not in
the URL.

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

### TLS (explicit FTPS)

`endpoint` chooses plain FTP or explicit FTPS:

| `endpoint` value                 | Transport              |
| -------------------------------- | ---------------------- |
| Unset (default, uses URL host)   | Plain FTP              |
| `ftp://host[:port]`              | Plain FTP              |
| `ftps://host[:port]`             | Explicit FTPS (TLS)    |
| `host[:port]` (no scheme)        | Explicit FTPS (TLS)    |

Implicit FTPS (TLS from the first byte, port 990) is not supported. Explicit
FTPS checks the server certificate against the system trust store, or the PEM
bundle in `SSL_CERT_FILE`, and reuses the TLS session on data connections.

## Emulator

This project tests `ftp://` against `vsftpd` (`garethflowers/ftp-server`,
`test/services/ftp/`) over plain FTP and explicit FTPS. With default container
settings (`FTP_USER=odfs`, `FTP_PASS=odfs-test-secret`),
`garethflowers/ftp-server` listens on port 21 over plain FTP:

```sql
CREATE SECRET ftp_local (
    TYPE ftp,
    SCOPE 'ftp://127.0.0.1:2121',
    config MAP{
        'user': 'odfs',
        'password': 'odfs-test-secret'
    }
);
```

Enable TLS in `vsftpd.conf` to test explicit FTPS (`'endpoint': 'ftps://127.0.0.1:2121'`),
and point `SSL_CERT_FILE` at the server CA certificate.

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
  while sockets wait in `TIME_WAIT`.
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

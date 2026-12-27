# Services

A *service* is a storage backend, addressed by its own URL scheme. Which ones
your build ships depends on how it was compiled:

```sql
FROM opendal_schemes();
```

| Service                           | Scheme                                                                                                                                                                                                    | Guide                 |
| --------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------- |
| Local filesystem                  | `fs://`, `file://`                                                                                                                                                                                        | [fs](fs.md)           |
| In-process memory                 | `memory://`                                                                                                                                                                                               | [memory](memory.md)   |
| S3 and S3-compatible              | `s3://`                                                                                                                                                                                                   | [s3](s3.md)           |
| S3-compatible services            | `akamai://`, `exoscale://`, `hetzner://`, `ibm-cos://`, `idrive-e2://`, `ionos://`, `minio://`, `neon://`, `oci://`, `ovhcloud://`, `qingstor://`, `r2://`, `scaleway://`, `spaces://`, `tigris://`, `wasabi://` | [s3-like](s3-like.md) |
| Google Cloud Storage              | `gcs://`                                                                                                                                                                                                  | [gcs](gcs.md)         |
| Azure Blob, Data Lake Gen2, Files | `azblob://`, `azdls://`, `azfile://`                                                                                                                                                                      | [azure](azure.md)     |
| HTTP servers (read-only)          | `http://`, `https://`                                                                                                                                                                                     | [http](http.md)       |
| SFTP servers                      | `sftp://`                                                                                                                                                                                                 | [sftp](sftp.md)       |

This project tests `minio://` against `pgsty/silo` and `r2://` against
Miniflare. It tests the other 14 [S3-compatible services](s3-like.md) against
Floci, a generic S3 server, not against each vendor.

## How every service works

URLs always look the same:

```text
scheme://authority/path/to/object
```

The **authority** (right after `://`) is the container the service addresses — a
bucket, a container, an account host, or nothing at all. The rest is the object
path and nothing else: it is never re-read as configuration.

Everything else — credentials, endpoints, any service-specific setting — lives
in a DuckDB secret whose `SCOPE` matches the URLs it should serve:

```sql
CREATE SECRET <name> (
    TYPE <scheme>,
    SCOPE '<scheme>://<authority>',
    config MAP{ ... }
);
```

Put single quotes around a hyphenated scheme in `TYPE`, such as `TYPE 'ibm-cos'`
and `TYPE 'idrive-e2'`.

| Scheme                | Authority    | Usually required in `config`        |
| --------------------- | ------------ | ----------------------------------- |
| `fs://`               | *(empty)*    | `root`                              |
| `memory://`           | *(empty)*    | —                                   |
| `s3://`               | bucket       | credentials, `region`               |
| `akamai://`           | bucket       | `endpoint`, credentials             |
| `exoscale://`         | bucket       | `zone`, credentials                 |
| `hetzner://`          | bucket       | `location`, credentials             |
| `ibm-cos://`          | bucket       | `endpoint`, credentials             |
| `idrive-e2://`        | bucket       | `endpoint`, credentials             |
| `ionos://`            | bucket       | `region`, credentials               |
| `minio://`            | bucket       | `endpoint`, credentials             |
| `neon://`             | bucket       | `endpoint`, credentials             |
| `oci://`              | bucket       | `region`, `namespace`, credentials  |
| `ovhcloud://`         | bucket       | `region`, credentials               |
| `qingstor://`         | bucket       | `zone`, credentials                 |
| `r2://`               | bucket       | `account_id`, credentials           |
| `scaleway://`         | bucket       | `region`, credentials               |
| `spaces://`           | bucket       | `datacenter`, credentials           |
| `tigris://`           | bucket       | credentials                         |
| `wasabi://`           | bucket       | `region`, credentials               |
| `gcs://`              | bucket       | credentials                         |
| `azblob://`           | container    | `endpoint`, credentials             |
| `azdls://`            | account host | `filesystem`, credential            |
| `azfile://`           | account host | `share_name`, credential            |
| `http://`, `https://` | host         | — (credentials only if required)    |
| `sftp://`             | host         | `user`, `password` or `key`         |

Things that hold for all of them:

- **One bucket/container per secret.** Create several, each with its own
  `SCOPE`; the most specific match wins.
- **`config` is passed straight to OpenDAL.** Each guide shows the keys you
  normally need in its example, and links to the OpenDAL configuration
  reference for that service, which lists all keys.
- **Tuning is service-independent.** The sections other than `config` take the
  same keys on every service — see [configuration](../configuration.md#secrets).
- **Not every service does everything.** `http`/`https` are read-only, for
  example. `FROM opendal_info('<url>');` reports a service's capabilities. An
  unsupported operation fails with `service '<x>' does not support <op>`. An
  unsupported option fails with `The service does not support the operation
  <op> with the arguments <option>`. You get these errors, not a confusing
  protocol error.
- **Stuck?** That same function reports whether the URL is usable, which secret
  matched, and what is missing.

## Guide template

Every service guide has the same shape, so they stay comparable and easy to keep
current:

```text
# `<scheme>://` — <service name>      one-line description
## URL                                URL form + what the authority means
## Secret                             a working CREATE SECRET + link to the
                                      OpenDAL configuration reference
## Emulator                           optional: local/emulated setup
## Notes                              gotchas, limits, scheme conflicts
```

Add extra sections where a service earns them (`s3` has one for S3-compatible
services), but keep the order and the names above.

If the service has a [counterpart](../coexistence.md#terms) in DuckDB core or a
core extension, the first bullet in **Notes** is `**Counterpart:**`, linked to
[claimed schemes](../coexistence.md#claimed-schemes). It lists only the
differences from that counterpart that a user can see. Do not list community
extensions there.

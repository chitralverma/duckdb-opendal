# Services

A *service* is a storage backend, addressed by its own URL scheme. Which ones
your build ships depends on how it was compiled:

```sql
FROM opendal_schemes();
```

| Service                           | Scheme                                                                                                     | Guide                 |
| --------------------------------- | ---------------------------------------------------------------------------------------------------------- | --------------------- |
| Local filesystem                  | `fs://`, `file://`                                                                                         | [fs](fs.md)           |
| In-process memory                 | `memory://`                                                                                                | [memory](memory.md)   |
| S3 and 21 S3-compatible services  | `s3://` (18 [providers](s3-like.md#s3-providers-s3-with-provider) + `custom`), `r2://`, `oci://`, `supabase://` | [s3-like](s3-like.md) |
| Google Cloud Storage              | `gcs://`                                                                                                   | [gcs](gcs.md)         |
| Azure Blob, Data Lake Gen2, Files | `azblob://`, `azdls://`, `azfile://`                                                                       | [azure](azure.md)     |
| HTTP servers (read-only)          | `http://`, `https://`                                                                                      | [http](http.md)       |
| SFTP servers                      | `sftp://`                                                                                                  | [sftp](sftp.md)       |

## How every service works

URLs always look the same:

```text
scheme://authority/path/to/object
```

The **authority** (right after `://`) is the container the service addresses — a
bucket, a container, an account host, or nothing at all. The rest is the object
path and nothing else: it is never re-read as configuration. Host names in URLs
and endpoints must be ASCII; encode internationalized host names as Punycode
(`xn--...`).

Everything else — credentials, endpoints, any service-specific setting — lives
in a DuckDB secret whose `SCOPE` matches the URLs it should serve:

```sql
CREATE SECRET <name> (
    TYPE <scheme>,
    SCOPE '<scheme>://<authority>',
    config MAP{ ... }
);
```

| Scheme                                               | Authority    | Usually required in `config`                                        |
| ---------------------------------------------------- | ------------ | ------------------------------------------------------------------- |
| `fs://`                                              | *(empty)*    | `root`                                                              |
| `memory://`                                          | *(empty)*    | —                                                                   |
| `s3://`                                    | bucket       | credentials, `region` (or `provider`; see [s3-like](s3-like.md#s3-providers-s3-with-provider)) |
| `r2://`, `oci://`, `supabase://`           | bucket       | `account_id`, `namespace` or `project_ref` (or `endpoint`), credentials                        |
| `gcs://`                                             | bucket       | credentials                                                         |
| `azblob://`                                          | container    | `endpoint`, credentials                                             |
| `azdls://`                                           | account host | `filesystem`, credential                                            |
| `azfile://`                                          | account host | `share_name`, credential                                            |
| `http://`, `https://`                                | host         | — (credentials only if required)                                    |
| `sftp://`                                            | host         | `user`, `password` or `key`                                         |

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

### Multi-request errors

To avoid leaking upload IDs or listing cursors, multi-request errors on these
services replace the service error body with a generic message:

| Service                   | Redacted operations                                                   | What remains in the error                                                                          |
| ------------------------- | --------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
| `s3://`, `r2://`, `oci://`, `supabase://` | Multipart uploads and chunked copies; paged or `start_after` listings | HTTP status, headers, and known codes (`NoSuchUpload`, `BadDigest`, `XAmzContentChecksumMismatch`) |
| `azblob://`               | Block uploads; paged listings                                         | HTTP status and headers (including `x-ms-error-code`)                                              |
| `gcs://`                  | Conditional write chunks; paged or `start_after` listings             | HTTP status and headers on listings (omitted on upload chunks)                                     |

When the error does not name the cause, look up the request ID header in the
service logs.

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

Add extra sections where a guide earns them (`s3-like` has sections for S3
providers and standalone S3-backed schemes), but keep the order and the names
above.

If the service has a [counterpart](../coexistence.md#terms) in DuckDB core or a
core extension, the first bullet in **Notes** is `**Counterpart:**`, linked to
[claimed schemes](../coexistence.md#claimed-schemes). It lists only the
differences from that counterpart that a user can see. Do not list community
extensions there.

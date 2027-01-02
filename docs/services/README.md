# Services

A *service* is a storage backend, addressed by its own URL scheme. Which ones
your build ships depends on how it was compiled:

```sql
FROM opendal_schemes();
```

| Service                            | Scheme                                                                | Guide                   |
| ---------------------------------- | --------------------------------------------------------------------- | ----------------------- |
| Local filesystem                   | `fs://`, `file://`                                                    | [fs](fs.md)             |
| In-process memory                  | `memory://`                                                           | [memory](memory.md)     |
| S3 and 15+ S3-compatible providers | `s3://` (with [`provider`](s3-like.md#s3-providers-s3-with-provider)) | [s3-like](s3-like.md)   |
| Cloudflare R2                      | `r2://`                                                               | [r2](r2.md)             |
| Oracle Cloud Infrastructure        | `oci://`                                                              | [oci](oci.md)           |
| Supabase Storage                   | `supabase://`                                                         | [supabase](supabase.md) |
| Google Cloud Storage               | `gcs://`                                                              | [gcs](gcs.md)           |
| Azure Blob, Data Lake Gen2, Files  | `azblob://`, `azdls://`, `azfile://`                                  | [azure](azure.md)       |
| HTTP servers (read-only)           | `http://`, `https://`                                                 | [http](http.md)         |
| SFTP servers                       | `sftp://`                                                             | [sftp](sftp.md)         |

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

| Scheme                | Authority    | Usually required in `config`                                                                   |
| --------------------- | ------------ | ---------------------------------------------------------------------------------------------- |
| `fs://`               | *(empty)*    | `root`                                                                                         |
| `memory://`           | *(empty)*    | —                                                                                              |
| `s3://`               | bucket       | credentials, `region` (or `provider`; see [s3-like](s3-like.md#s3-providers-s3-with-provider)) |
| `r2://`               | bucket       | `account_id` (or `endpoint`), credentials                                                      |
| `oci://`              | bucket       | `namespace` (or `endpoint`), `region`, credentials                                             |
| `supabase://`         | bucket       | `project_ref` (or `endpoint`), `region`, credentials                                           |
| `gcs://`              | bucket       | credentials                                                                                    |
| `azblob://`           | container    | `endpoint`, credentials                                                                        |
| `azdls://`            | account host | `filesystem`, credential                                                                       |
| `azfile://`           | account host | `share_name`, credential                                                                       |
| `http://`, `https://` | host         | — (credentials only if required)                                                               |
| `sftp://`             | host         | `user`, `password` or `key`                                                                    |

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

| Service                                   | Redacted operations                                                   | What remains in the error                                                                          |
| ----------------------------------------- | --------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
| `s3://`, `r2://`, `oci://`, `supabase://` | Multipart uploads and chunked copies; paged or `start_after` listings | HTTP status, headers, and known codes (`NoSuchUpload`, `BadDigest`, `XAmzContentChecksumMismatch`) |
| `azblob://`                               | Block uploads; paged listings                                         | HTTP status and headers (including `x-ms-error-code`)                                              |
| `gcs://`                                  | Conditional write chunks; paged or `start_after` listings             | HTTP status and headers on listings (omitted on upload chunks)                                     |

When the error does not name the cause, look up the request ID header in the
service logs.

## Guide template

Every service with its own URL scheme and secret type has a guide in
`docs/services/<svc>.md` (closely related services can share one guide, such as
[azure.md](azure.md)). Services that are supported only as an `s3://`
`provider` preset stay in [s3-like.md](s3-like.md).

Every service guide has the same shape, so they stay comparable and easy to keep
current:

```text
# `<scheme>://` — <service name>      one-line description
## URL                                URL form + what the authority means
## Secret                             a working CREATE SECRET + link to the
                                      OpenDAL configuration reference
## Emulator                           optional: local/emulated setup
## S3-compatible API                  optional: TYPE s3 setup when the service
                                      also exposes an S3-compatible API
## Notes                              gotchas, limits, scheme conflicts
```

Add extra sections where a guide earns them (`http` has one for partitioned
datasets, and `s3-like` and `sftp` group extra options under **Secret**), but
keep the order and the names above.

When a service with its own guide also exposes an S3-compatible API (for
example, [`gcs://`](gcs.md#s3-compatible-api)), add an **S3-compatible API**
section with a working `TYPE s3` secret example (using its `provider` preset or
`'custom'`), explain how it differs from the native scheme, and link to
[s3-like.md](s3-like.md) for shared `s3://` options.

If the service has a [counterpart](../coexistence.md#terms) in DuckDB core or a
core extension, the first bullet in **Notes** is `**Counterpart:**`, linked to
[claimed schemes](../coexistence.md#claimed-schemes). It lists only the
differences from that counterpart that a user can see. Do not list community
extensions there.

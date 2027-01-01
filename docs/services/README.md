# Services

A *service* is a storage backend, addressed by its own URL scheme. Which ones
your build ships depends on how it was compiled:

```sql
FROM opendal_schemes();
```

| Service                           | Scheme                                                                      | Guide                 |
| --------------------------------- | --------------------------------------------------------------------------- | --------------------- |
| Local filesystem                  | `fs://`, `file://`                                                          | [fs](fs.md)           |
| In-process memory                 | `memory://`                                                                 | [memory](memory.md)   |
| S3 and 15+ S3-compatible services | `s3://`, `minio://`, `r2://`, and [more](s3-like.md#s3-compatible-services) | [s3-like](s3-like.md) |
| Google Cloud Storage              | `gcs://`                                                                    | [gcs](gcs.md)         |
| Azure Blob, Data Lake Gen2, Files | `azblob://`, `azdls://`, `azfile://`                                        | [azure](azure.md)     |
| HTTP servers (read-only)          | `http://`, `https://`                                                       | [http](http.md)       |
| SFTP servers                      | `sftp://`                                                                   | [sftp](sftp.md)       |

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

| Scheme                                               | Authority    | Usually required in `config`                                        |
| ---------------------------------------------------- | ------------ | ------------------------------------------------------------------- |
| `fs://`                                              | *(empty)*    | `root`                                                              |
| `memory://`                                          | *(empty)*    | —                                                                   |
| `s3://`                                              | bucket       | credentials, `region`                                               |
| `minio://`, `r2://`, and other S3-compatible schemes | bucket       | varies by service; see [s3-like](s3-like.md#s3-compatible-services) |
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

Errors from multipart or block uploads, listing pages after the first, and
listings with `start_after` show a fixed message without the service error
body:

- **S3-family services.** Multipart errors show `S3 multipart request failed`
  for all codes except `NoSuchUpload`, `BadDigest`, and
  `XAmzContentChecksumMismatch`. Listing errors after page 1, and each page of
  a listing with `start_after`, show `S3 listing failed`. Error URIs redact
  `uploadId` and listing cursor parameters (`continuation-token`,
  `start-after`, `key-marker`, and `version-id-marker`).
- **`azblob://`.** Block-upload errors (`PutBlock`, `PutBlockList`, and
  `GetBlockList`) show `<operation> failed (<status>)`. Listing errors after
  page 1 show `ListBlobs failed with a continuation marker`. Both omit the
  request `uri`.
- **`gcs://`.** Resumable upload chunk errors show
  `GCS resumable upload request failed` and keep only the error kind and
  operation context (no HTTP status, response headers, or request `uri`).
  Listing errors after page 1, and each page of a listing with `start_after`,
  show `ListObjects failed with a continuation cursor` and omit the request
  `uri`.

Except for `gcs://` resumable upload chunk errors, the error kind, HTTP status,
response headers, and operation name remain in the error. On `azblob://`, the
`x-ms-error-code` response header still names the service error code. A small
write shows the full service error only when the same failure also affects a
single request, such as credentials, permissions, or a missing bucket. For an
S3-family error specific to multipart uploads, the service error code is not
available in the DuckDB error. Use the HTTP status and response request-ID
headers with the service logs.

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

Add extra sections where a guide earns them (`s3-like` has a table and
per-service sections for S3-compatible services), but keep the order and the
names above.

If the service has a [counterpart](../coexistence.md#terms) in DuckDB core or a
core extension, the first bullet in **Notes** is `**Counterpart:**`, linked to
[claimed schemes](../coexistence.md#claimed-schemes). It lists only the
differences from that counterpart that a user can see. Do not list community
extensions there.

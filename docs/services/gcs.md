# `gcs://` — Google Cloud Storage

Object storage in a GCS bucket.

## URL

```text
gcs://bucket/path/to/object
```

The authority is the **bucket**.

## Secret

```sql
CREATE SECRET warehouse (
    TYPE gcs,
    SCOPE 'gcs://warehouse',
    config MAP{
        'credential_path': '/path/to/service-account.json'
    }
);

SELECT * FROM read_parquet('gcs://warehouse/events/2026.parquet');
```

For all `config` keys, see the OpenDAL
[`gcs` configuration reference](https://opendal.apache.org/services/gcs/#configuration-reference).

With no credential keys the service falls back to application default
credentials, so on GCE or with `gcloud auth application-default login` an empty
`config MAP{}` is enough.

## Emulator

An emulator, such as Floci GCP or `fake-gcs-server`, needs an explicit endpoint.
`skip_signature` sends unsigned requests, so the service does not look for
credentials:

```sql
CREATE SECRET gcs_emulator (
    TYPE gcs,
    SCOPE 'gcs://warehouse',
    config MAP{
        'endpoint': 'http://127.0.0.1:4588',
        'skip_signature': 'true'
    }
);
```

## S3-compatible API

GCS also exposes an S3-compatible XML API at `https://storage.googleapis.com`
for HMAC keys. To access a GCS bucket with HMAC keys instead of `gcs://`,
create a `TYPE s3` secret with `'provider': 'custom'`:

```sql
CREATE SECRET warehouse_s3 (
    TYPE s3,
    SCOPE 's3://warehouse',
    config MAP{
        'provider': 'custom',
        'endpoint': 'https://storage.googleapis.com',
        'region': 'auto',
        'access_key_id': '<hmac-access-id>',
        'secret_access_key': '<hmac-secret>'
    }
);

SELECT * FROM read_parquet('s3://warehouse/events/2026.parquet');
```

See [S3 and S3-compatible services](s3-like.md) for shared `s3://` options,
addressing, and multipart settings. Prefer `gcs://` when you authenticate with
a service account or application default credentials. Do not rely on
`opendal_copy(..., if_not_exists := true)` over GCS's S3-compatible API:
`s3://` sends `If-None-Match: *`, which GCS documents for retrieval requests
and not for multipart uploads. On `gcs://`, copies from another service or
bucket enforce `if_not_exists`, while copies within the same bucket and secret
reject it upfront.

## Notes

- **Counterpart:** [`httpfs`](../coexistence.md#claimed-schemes). `gcs://` is a
  [shared scheme](../coexistence.md#terms). `httpfs` also serves `gs://`. It
  uses the S3-compatible XML API with HMAC keys or a bearer token. `gcs://`
  uses the JSON API (and the XML API for multipart uploads) with the
  credentials in [Secret](#secret).
- There is no server-side rename. Overwriting an existing object copies and
  deletes. `opendal_copy(..., if_not_exists := true)` works when copying from
  another service or bucket, but is rejected for copies within the same bucket
  and secret because `gcs://` does not support that option for server-side
  copies.
- Large writes upload in parts; tune concurrency and chunk size with
  `io_config` (see [configuration](../configuration.md)). Conditional write
  chunks and paged or `start_after` listings use
  [redacted multi-request errors](README.md#multi-request-errors).

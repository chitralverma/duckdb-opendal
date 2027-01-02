# `oci://` — Oracle Cloud Infrastructure Object Storage

Object storage in an Oracle Cloud Infrastructure (OCI) bucket over OCI's S3
Compatibility API.

## URL

```text
oci://bucket/path/to/object
```

The authority is the **bucket**.

## Secret

```sql
CREATE SECRET oci_lake (
    TYPE oci,
    SCOPE 'oci://warehouse',
    config MAP{
        'namespace': '<namespace>',
        'region': 'us-ashburn-1',
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);

SELECT * FROM read_parquet('oci://warehouse/events/2026.parquet');
```

For all `config` keys, see the OpenDAL
[`oci` configuration reference](https://opendal.apache.org/services/oci/#configuration-reference).

- Requires `region`, plus `namespace` unless `endpoint` is set.
- Derives `https://<namespace>.compat.objectstorage.<region>.oci.customer-oci.com`
  in the commercial OC1 realm. Set `endpoint` for another realm or a legacy
  `oraclecloud.com` URL.
- Set `access_key_id` and `secret_access_key` together using an OCI Customer
  Secret Key. Without them, the service falls back to `AWS_*` environment
  variables and shared AWS credential files.
- `disable_config_load` (`'true'` or `'false'`) disables `AWS_*` environment
  variables and shared credential files. When `'true'`, set both
  `access_key_id` and `secret_access_key`.
- `root` sets a prefix inside the bucket. The default is `/`.

## Notes

- **Counterpart:** [`httpfs`](../coexistence.md#claimed-schemes) serves OCI
  through `s3://`. `oci://` is not claimed by DuckDB core or a core extension.
- **Addressing:** `oci://` always uses path-style addressing and rejects
  `enable_virtual_host_style`.
- **Multipart uploads:** Large writes use multipart uploads. Tune concurrency
  and part size with `io_config` (see
  [configuration](../configuration.md#io_config)). Multipart uploads and paged
  or `start_after` listings use
  [redacted multi-request errors](README.md#multi-request-errors).
- **Using `s3://` directly:** To use S3 options that `TYPE oci` omits, connect
  through [`s3://`](s3-like.md) with `'provider': 'custom'`, an explicit
  `endpoint`, and `region`. For OCI's virtual-hosted endpoint
  (`https://vhcompat.objectstorage.<region>.oci.customer-oci.com`), also set
  `'enable_virtual_host_style': 'true'`.
- **Testing:** This project tests `oci://` against `pgsty/silo`, a maintained
  MinIO fork (`test/services/s3-like/`), not against live OCI.

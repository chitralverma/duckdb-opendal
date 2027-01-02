# `supabase://` — Supabase Storage

Object storage in a Supabase Storage bucket over Supabase's S3 protocol.

## URL

```text
supabase://bucket/path/to/object
```

The authority is the **bucket**.

## Secret

```sql
CREATE SECRET supabase_lake (
    TYPE supabase,
    SCOPE 'supabase://warehouse',
    config MAP{
        'project_ref': '<project-ref>',
        'region': 'us-west-1',
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);

SELECT * FROM read_parquet('supabase://warehouse/events/2026.parquet');
```

For all `config` keys, see the OpenDAL
[`supabase` configuration reference](https://opendal.apache.org/services/supabase/#configuration-reference).

- Requires `region` (from the project's S3 settings), plus `project_ref` unless
  `endpoint` is set.
- Derives `https://<project_ref>.storage.supabase.co/storage/v1/s3`.
- Set `access_key_id` and `secret_access_key` together. Without them, the
  service falls back to `AWS_*` environment variables and shared AWS credential
  files.
- Generated S3 access keys bypass Row Level Security (RLS). To enforce a user's
  RLS policies, set `access_key_id` to the project reference,
  `secret_access_key` to the project's legacy `anon` key, and `session_token`
  to the user's JWT.
- `disable_config_load` (`'true'` or `'false'`) disables `AWS_*` environment
  variables and shared credential files. When `'true'`, set both
  `access_key_id` and `secret_access_key`.
- `root` sets a prefix inside the bucket. The default is `/`.

## Emulator

For local Supabase, point `endpoint` at the local S3 gateway and set `region`
to `'local'`:

```sql
CREATE SECRET supabase_local (
    TYPE supabase,
    SCOPE 'supabase://warehouse',
    config MAP{
        'endpoint': 'http://127.0.0.1:54321/storage/v1/s3',
        'region': 'local',
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);
```

## Notes

- **Counterpart:** [`httpfs`](../coexistence.md#claimed-schemes) serves
  Supabase Storage through `s3://`. `supabase://` is not claimed by DuckDB core
  or a core extension.
- **Addressing:** `supabase://` always uses path-style addressing and rejects
  `enable_virtual_host_style`.
- **Versioning:** Supabase Storage does not support S3 object versioning or
  restoring deleted objects.
- **Multipart uploads:** Large writes use multipart uploads. Tune concurrency
  and part size with `io_config` (see
  [configuration](../configuration.md#io_config)). Multipart uploads and paged
  or `start_after` listings use
  [redacted multi-request errors](README.md#multi-request-errors).
- **Using `s3://` directly:** To use S3 options that `TYPE supabase` omits,
  connect through [`s3://`](s3-like.md) with `'provider': 'custom'`, an explicit
  `endpoint`, and `region`.
- **Testing:** This project tests `supabase://` against `pgsty/silo`, a
  maintained MinIO fork (`test/services/s3-like/`), not against live Supabase
  Storage.

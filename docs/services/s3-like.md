# S3 and S3-compatible services

`s3://` connects to Amazon S3 and any store that speaks the S3 API. Twenty
S3-compatible providers also have their own URL scheme and secret type with
provider defaults and narrower config validation. For another S3-compatible
store, or options a dedicated service omits, use `s3://`.

This project tests `s3://` against Floci (`test/services/s3/`), `garage://`
against Garage (`test/services/garage/`), `r2://` against Miniflare
(`test/services/r2/`), `rustfs://` against RustFS (`test/services/rustfs/`),
`seaweedfs://` against SeaweedFS (`test/services/seaweedfs/`), `supabase://`
against Supabase Storage (`test/services/supabase/`), and `minio://` plus the
14 hosted S3-compatible services against `pgsty/silo`, a maintained MinIO fork
(`test/services/s3-like/`), not against each hosted vendor's live service.

## URL

```text
<scheme>://bucket/path/to/object
```

The authority is the **bucket** (for example `s3://warehouse/events/2026.parquet`
or `r2://warehouse/events/2026.parquet`).

## Common secret options

Put single quotes around a hyphenated scheme in `TYPE` (`TYPE 'ibm-cos'`,
`TYPE 'idrive-e2'`).

These keys work in `config` across `s3` and the S3-compatible services:

- `access_key_id` and `secret_access_key` must be set together. Without them,
  each service falls back to `AWS_*` environment variables and the shared AWS
  credentials file (`s3://` also checks AWS IAM credential providers).
- `disable_config_load` (`'true'` or `'false'`) turns off `AWS_*` environment
  variables and shared credential files. On the 20 S3-compatible services, set
  both `access_key_id` and `secret_access_key` when `'true'` (unless `minio`
  sets `skip_signature`).
- `endpoint` sets an explicit HTTP(S) base URL.
- `root` sets a prefix inside the bucket. The default is `/`.
- `enable_virtual_host_style` (`'true'` or `'false'`) chooses virtual-hosted
  or path-style URLs on services that allow it. Virtual-hosted addressing
  requires a DNS endpoint and a lowercase DNS-label bucket name. When pointing
  a virtual-hosted service at an IP address or local server, set
  `enable_virtual_host_style` to `'false'`.

## Notes

- **Counterpart:** [`httpfs`](../coexistence.md#claimed-schemes) for `s3://`
  and all 20 S3-compatible services. `s3://` and `r2://` are
  [shared schemes](../coexistence.md#terms). `httpfs` serves the other 19
  services through `s3://`, and none of those 19 schemes are claimed by DuckDB
  core or a core extension.
- **Multipart uploads.** Large writes use multipart uploads. Tune concurrency
  and part size with `io_config` (see
  [configuration](../configuration.md#io_config)).
- **Signature errors.** If a service rejects requests with a signature error,
  check `region` and `enable_virtual_host_style`.

## Amazon S3 (`s3://`)

```sql
CREATE SECRET warehouse (
    TYPE s3,
    SCOPE 's3://warehouse',
    config MAP{
        'access_key_id': '...',
        'secret_access_key': '...',
        'region': 'us-east-1'
    }
);

SELECT * FROM read_parquet('s3://warehouse/events/2026.parquet');
```

For all `config` keys, see the OpenDAL
[`s3` configuration reference](https://opendal.apache.org/services/s3/#configuration-reference).

To connect another S3-compatible store through `s3://`, point `endpoint` at the
service. Self-hosted gateways usually need path-style addressing:

```sql
CREATE SECRET generic_s3 (
    TYPE s3,
    SCOPE 's3://warehouse',
    config MAP{
        'access_key_id': 'minioadmin',
        'secret_access_key': 'minioadmin',
        'region': 'us-east-1',
        'endpoint': 'http://127.0.0.1:9000',
        'enable_virtual_host_style': 'false'
    }
);
```

- `httpfs` also serves `s3a://`, `s3n://`, and URLs with query parameters such
  as `versionId` or a pre-signed signature. `s3://` in this extension rejects
  query strings.

## S3-compatible services

| Scheme | Provider | Required in `config` | Default endpoint | Signing region | Default addressing | Reference |
| ------ | -------- | -------------------- | ---------------- | -------------- | ------------------ | --------- |
| `akamai://` | [Akamai Cloud Object Storage](https://techdocs.akamai.com/cloud-computing/docs/endpoint-types#supported-endpoint-types-by-region) | `endpoint` | *(none)* | `us-east-1` (`region` overrides) | virtual-hosted | [`akamai`](https://opendal.apache.org/services/akamai/#configuration-reference) |
| `exoscale://` | [Exoscale Simple Object Storage](https://community.exoscale.com/product/storage/object-storage/quick-start/) | `zone` | `https://sos-<zone>.exo.io` | `zone` | path | [`exoscale`](https://opendal.apache.org/services/exoscale/#configuration-reference) |
| `garage://` | [Garage](https://garagehq.deuxfleurs.fr/documentation/reference-manual/s3-compatibility/) | `endpoint`, `region` | *(none)* | `region` | path | [`garage`](https://opendal.apache.org/services/garage/#configuration-reference) |
| `hetzner://` | [Hetzner Object Storage](https://docs.hetzner.com/storage/object-storage/getting-started/using-s3-api-tools/) | `location` (or `endpoint` and `region`) | `https://<location>.your-objectstorage.com` | `location` (`region` overrides) | virtual-hosted | [`hetzner`](https://opendal.apache.org/services/hetzner/#configuration-reference) |
| `ibm-cos://` | [IBM Cloud Object Storage](https://cloud.ibm.com/docs/cloud-object-storage?topic=cloud-object-storage-endpoints) | `endpoint` | *(none)* | `us-standard` (`region` overrides) | path | [`ibm-cos`](https://opendal.apache.org/services/ibm-cos/#configuration-reference) |
| `idrive-e2://` | [IDrive e2](https://www.idrive.com/s3-storage-e2/region-endpoints) | `endpoint` | *(none)* | `us-east-1` (`region` overrides) | path only | [`idrive-e2`](https://opendal.apache.org/services/idrive-e2/#configuration-reference) |
| `ionos://` | [IONOS Cloud Object Storage](https://docs.ionos.com/cloud/backup-and-storage/ionos-object-storage/endpoints) | `region` | `https://s3.<region>.ionoscloud.com` | `region` | path only | [`ionos`](https://opendal.apache.org/services/ionos/#configuration-reference) |
| `minio://` | MinIO | `endpoint` | *(none)* | `auto` (`region` overrides) | path | [`minio`](https://opendal.apache.org/services/minio/#configuration-reference) |
| `neon://` | [Neon Object Storage](https://neon.com/docs/storage/get-started) | `endpoint` (`region` for custom `endpoint`) | *(none)* | from branch URL (`region` overrides) | path only | [`neon`](https://opendal.apache.org/services/neon/#configuration-reference) |
| `oci://` | [Oracle Cloud Infrastructure Object Storage](https://docs.oracle.com/en-us/iaas/Content/Object/Tasks/s3compatibleapi.htm) | `region`, `namespace` (`namespace` optional with `endpoint`) | `https://<namespace>.compat.objectstorage.<region>.oci.customer-oci.com` | `region` | path only | [`oci`](https://opendal.apache.org/services/oci/#configuration-reference) |
| `ovhcloud://` | [OVHcloud Object Storage](https://docs.ovhcloud.com/en/guides/storage-and-backup/object-storage/s3-location) | `region` | `https://s3.<region>.io.cloud.ovh.net` | `region` | virtual-hosted | [`ovhcloud`](https://opendal.apache.org/services/ovhcloud/#configuration-reference) |
| `qingstor://` | [QingStor Object Storage](https://docsv4.qingcloud.com/user_guide/storage/object_storage/s3/intro/) | `zone` | `https://s3.<zone>.qsstor.com` | `zone` | path | [`qingstor`](https://opendal.apache.org/services/qingstor/#configuration-reference) |
| `r2://` | [Cloudflare R2](https://developers.cloudflare.com/r2/api/s3/api/) | `account_id` (or `endpoint`) | `https://<account_id>.r2.cloudflarestorage.com` | `auto` | path only | [`r2`](https://opendal.apache.org/services/r2/#configuration-reference) |
| `rustfs://` | [RustFS](https://docs.rustfs.com/en/developer/sdk) | `endpoint` | *(none)* | `us-east-1` (`region` overrides) | path | [`rustfs`](https://opendal.apache.org/services/rustfs/#configuration-reference) |
| `scaleway://` | [Scaleway Object Storage](https://github.com/scaleway/docs-content/blob/main/pages/object-storage/api-clients/cli-tools-and-clients.mdx) | `region` | `https://s3.<region>.scw.cloud` | `region` | path | [`scaleway`](https://opendal.apache.org/services/scaleway/#configuration-reference) |
| `seaweedfs://` | [SeaweedFS](https://github.com/seaweedfs/seaweedfs/wiki/Amazon-S3-API) | `endpoint` | *(none)* | `us-east-1` (`region` overrides) | path | [`seaweedfs`](https://opendal.apache.org/services/seaweedfs/#configuration-reference) |
| `spaces://` | [DigitalOcean Spaces](https://docs.digitalocean.com/products/spaces/reference/aws-sdks/) | `datacenter` (optional with `endpoint`) | `https://<datacenter>.digitaloceanspaces.com` | `us-east-1` (`region` overrides) | virtual-hosted | [`spaces`](https://opendal.apache.org/services/spaces/#configuration-reference) |
| `supabase://` | [Supabase Storage](https://supabase.com/docs/guides/storage/s3/compatibility) | `project_ref` (or `endpoint`), `region` | `https://<project_ref>.storage.supabase.co/storage/v1/s3` | `region` | path only | [`supabase`](https://opendal.apache.org/services/supabase/#configuration-reference) |
| `tigris://` | [Tigris](https://www.tigrisdata.com/docs/sdks/s3/) | *(none)* | `https://t3.storage.dev` | `auto` (`region` overrides) | virtual-hosted | [`tigris`](https://opendal.apache.org/services/tigris/#configuration-reference) |
| `wasabi://` | [Wasabi Object Storage](https://docs.wasabi.com/docs/what-are-the-service-urls-for-wasabi-s-different-storage-regions) | `region` | `https://s3.<region>.wasabisys.com` | `region` | path | [`wasabi`](https://opendal.apache.org/services/wasabi/#configuration-reference) |

Services marked `path only` reject `enable_virtual_host_style`.

### Cloudflare R2

Scheme: `r2://`

```sql
CREATE SECRET r2_lake (
    TYPE r2,
    SCOPE 'r2://warehouse',
    config MAP{
        'account_id': '<account-id>',
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);
```

- Set either `account_id` or `endpoint`, not both.
- `jurisdiction` (`eu`, `fedramp`, or `us`) combines with `account_id` to build
  `https://<account_id>.<jurisdiction>.r2.cloudflarestorage.com`.
- Accepts `session_token` for temporary credentials.
- **Multipart uploads.** R2 requires equal-size parts, so `r2://` writes 8 MiB
  parts by default unless `io_config` sets `write.chunk_size`. When connecting
  to R2 through `s3://`, set `write.chunk_size` yourself or large writes fail
  at completion.
- **Local emulator.** Cloudflare's
  [Miniflare](https://developers.cloudflare.com/r2/local-development/) (what
  `wrangler dev` runs) serves a local R2 bucket over the S3 API once the
  binding has S3 credentials. Point `endpoint` at `/cdn-cgi/local/r2/s3`:

  ```sql
  CREATE SECRET r2_local (
      TYPE r2,
      SCOPE 'r2://warehouse',
      config MAP{
          'endpoint': 'http://127.0.0.1:8787/cdn-cgi/local/r2/s3',
          'access_key_id': 'local-access-key-id',
          'secret_access_key': 'local-secret-access-key'
      }
  );
  ```

  Miniflare enforces equal-size multipart parts and only answers requests
  addressed to `localhost` or `127.0.0.1`.

### Garage

Scheme: `garage://`

- Set `region` to `s3_region` from the cluster's `[s3_api]` configuration.
- Garage does not implement S3 object versioning. `opendal_info` reports the
  version capabilities as `true`, but `versions := true` and `deleted := true`
  in `opendal_ls` and `opendal_du` fail with `NotImplemented`.

### IONOS Cloud Object Storage

Scheme: `ionos://`

- Maps `de` to `eu-central-1` and builds endpoints for `eu-central-2`,
  `eu-central-3`, `eu-central-4`, `eu-south-2`, and `us-central-1`. Set
  `endpoint` for any other region or alias.

### MinIO

Scheme: `minio://`

```sql
CREATE SECRET minio_lake (
    TYPE minio,
    SCOPE 'minio://warehouse',
    config MAP{
        'endpoint': 'http://127.0.0.1:9000',
        'access_key_id': 'minioadmin',
        'secret_access_key': 'minioadmin'
    }
);
```

- Accepts `session_token` for temporary credentials.
- Accepts `skip_signature` (`'true'` or `'false'`) for unsigned requests. Do
  not combine it with direct credentials.
- Set `enable_virtual_host_style` to `'true'` when MinIO serves buckets through
  `MINIO_DOMAIN`.

### Neon Object Storage

Scheme: `neon://`

- Reads the signing region from a standard
  `https://<branch>.storage.<cell>.<region>.aws.neon.tech` URL, and requires
  `region` for any other endpoint.

### Oracle Cloud Infrastructure Object Storage

Scheme: `oci://`

- Derives the commercial OC1 path-style endpoint. Set `endpoint` for another
  realm. For OCI's virtual-hosted endpoint, use `s3://`.

### SeaweedFS

Scheme: `seaweedfs://`

- `seaweedfs://` signs every request and rejects `skip_signature`. Against a
  SeaweedFS gateway without authentication, pass any non-empty `access_key_id`
  and `secret_access_key`, or connect through `s3://` with
  `'skip_signature': 'true'`.

### Supabase Storage

Scheme: `supabase://`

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
```

- Set `region` to the region shown in the project's S3 settings. For local
  Supabase, set `endpoint` to `http://127.0.0.1:54321/storage/v1/s3` and
  `region` to `local`.
- Generated S3 access keys bypass Row Level Security (RLS). To enforce a user's
  RLS policies, set `access_key_id` to the project reference,
  `secret_access_key` to the project's legacy `anon` key, and `session_token`
  to the user's JWT.
- Supabase Storage does not implement S3 object versioning. `opendal_stat`
  returns `NULL` for `metadata.version`, `opendal_ls` and `opendal_du` with
  `versions := true` return no rows, and `opendal_stat` with `version` fails
  with HTTP 409.
- Supabase Storage accepts only `A-Z`, `a-z`, `0-9`, spaces, and
  `_/!.*'()&$=@;:+,?-` in object keys. Paths that contain other characters such
  as `[`, `]`, or `%` fail with HTTP 400 (`InvalidKey`).
- Creating a directory writes a 0-byte marker that Supabase Storage stores as
  `.emptyFolderPlaceholder`. Recursive listings return that placeholder as a
  file. Because of that marker, `COPY ... TO` a new directory with
  `PARTITION_BY` or `PER_THREAD_OUTPUT` fails unless you pass
  `OVERWRITE_OR_IGNORE`, and `*` or `**` reads return the placeholder unless
  the pattern ends with a file extension (for example `*.parquet`). DuckDB
  `httpfs` over `s3://` does not create directory markers on Supabase Storage,
  so it does not hit this limit.

### Tigris

Scheme: `tigris://`

```sql
CREATE SECRET tigris_lake (
    TYPE tigris,
    SCOPE 'tigris://warehouse',
    config MAP{
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);
```

- Accepts `session_token` for temporary credentials.

### Wasabi Object Storage

Scheme: `wasabi://`

```sql
CREATE SECRET wasabi_lake (
    TYPE wasabi,
    SCOPE 'wasabi://warehouse',
    config MAP{
        'region': 'eu-west-2',
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);
```

- Builds endpoints for Wasabi's documented regions. Set `endpoint` for any
  other region or alias.
- Accepts `session_token` for temporary credentials.

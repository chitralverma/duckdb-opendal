# S3-compatible services

Sixteen S3-compatible stores have their own URL scheme and secret type. Each
service applies provider defaults and rejects keys that do not apply. For other
S3-compatible stores, or options a service omits, use [`s3://`](s3.md).

This project tests `minio://` against `pgsty/silo` (a maintained MinIO fork) and
`r2://` against Miniflare. It tests the other 14 services against Floci, a
generic S3 server, not against each vendor's live service.

## URL

```text
<scheme>://bucket/path/to/object
```

The authority is the **bucket**.

## Secret

Create one secret per bucket or prefix. Put single quotes around a hyphenated
scheme in `TYPE`, such as `TYPE 'ibm-cos'` and `TYPE 'idrive-e2'`.

```sql
-- MinIO: explicit endpoint
CREATE SECRET minio_lake (
    TYPE minio,
    SCOPE 'minio://warehouse',
    config MAP{
        'endpoint': 'http://127.0.0.1:9000',
        'access_key_id': 'minioadmin',
        'secret_access_key': 'minioadmin'
    }
);

-- Cloudflare R2: endpoint derived from account_id
CREATE SECRET r2_lake (
    TYPE r2,
    SCOPE 'r2://warehouse',
    config MAP{
        'account_id': '<account-id>',
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);

-- Wasabi: endpoint derived from region
CREATE SECRET wasabi_lake (
    TYPE wasabi,
    SCOPE 'wasabi://warehouse',
    config MAP{
        'region': 'eu-west-2',
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);

-- IBM Cloud Object Storage: explicit endpoint and quoted hyphenated TYPE
CREATE SECRET ibm_lake (
    TYPE 'ibm-cos',
    SCOPE 'ibm-cos://warehouse',
    config MAP{
        'endpoint': 'https://s3.us.cloud-object-storage.appdomain.cloud',
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);

-- Tigris: uses https://t3.storage.dev by default
CREATE SECRET tigris_lake (
    TYPE tigris,
    SCOPE 'tigris://warehouse',
    config MAP{
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);

SELECT * FROM read_parquet('wasabi://warehouse/events/2026.parquet');
```

All 16 services accept these keys in `config`:

- `access_key_id` and `secret_access_key` must be set together. Without them,
  the service reads `AWS_*` environment variables and the shared AWS credentials
  file.
- `disable_config_load` (`'true'` or `'false'`) turns off `AWS_*` environment
  variables and shared credential files. When `'true'`, set both
  `access_key_id` and `secret_access_key`.
- `endpoint` sets an explicit HTTP(S) base URL. It is required for `akamai`,
  `ibm-cos`, `idrive-e2`, `minio`, and `neon`, and optional for the other 11
  services. On `r2`, set either `account_id` or `endpoint`, not both.
- `root` sets a prefix inside the bucket. The default is `/`.

Additional service-specific keys:

- `minio`, `r2`, `tigris`, and `wasabi` accept `session_token` for temporary
  credentials, together with `access_key_id` and `secret_access_key`.
- `minio` accepts `skip_signature` (`'true'` or `'false'`) for unsigned
  requests. Do not combine it with direct credentials.
- `r2` accepts `jurisdiction` (`eu`, `fedramp`, or `us`) together with
  `account_id` to build
  `https://<account_id>.<jurisdiction>.r2.cloudflarestorage.com`.

## Services

| Scheme | Provider | Required in `config` | Default endpoint | Signing region | Default addressing | Reference |
| ------ | -------- | -------------------- | ---------------- | -------------- | ------------------ | --------- |
| `akamai://` | [Akamai Cloud Object Storage](https://techdocs.akamai.com/cloud-computing/docs/endpoint-types#supported-endpoint-types-by-region) | `endpoint` | *(none)* | `us-east-1` (`region` overrides) | virtual-hosted | [`akamai`](https://opendal.apache.org/services/akamai/#configuration-reference) |
| `exoscale://` | [Exoscale Simple Object Storage](https://community.exoscale.com/product/storage/object-storage/quick-start/) | `zone` | `https://sos-<zone>.exo.io` | `zone` | path | [`exoscale`](https://opendal.apache.org/services/exoscale/#configuration-reference) |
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
| `scaleway://` | [Scaleway Object Storage](https://github.com/scaleway/docs-content/blob/main/pages/object-storage/api-clients/cli-tools-and-clients.mdx) | `region` | `https://s3.<region>.scw.cloud` | `region` | path | [`scaleway`](https://opendal.apache.org/services/scaleway/#configuration-reference) |
| `spaces://` | [DigitalOcean Spaces](https://docs.digitalocean.com/products/spaces/reference/aws-sdks/) | `datacenter` (optional with `endpoint`) | `https://<datacenter>.digitaloceanspaces.com` | `us-east-1` (`region` overrides) | virtual-hosted | [`spaces`](https://opendal.apache.org/services/spaces/#configuration-reference) |
| `tigris://` | [Tigris](https://www.tigrisdata.com/docs/sdks/s3/) | *(none)* | `https://t3.storage.dev` | `auto` (`region` overrides) | virtual-hosted | [`tigris`](https://opendal.apache.org/services/tigris/#configuration-reference) |
| `wasabi://` | [Wasabi Object Storage](https://docs.wasabi.com/docs/what-are-the-service-urls-for-wasabi-s-different-storage-regions) | `region` | `https://s3.<region>.wasabisys.com` | `region` | path | [`wasabi`](https://opendal.apache.org/services/wasabi/#configuration-reference) |

Services marked `path only` reject `enable_virtual_host_style`. The other 11
services accept `enable_virtual_host_style` (`'true'` or `'false'`).

## Emulator

For `r2://`, Cloudflare's local R2 simulator
([Miniflare](https://developers.cloudflare.com/r2/local-development/), what
`wrangler dev` runs) serves a local bucket over R2's S3 API once the binding has
S3 credentials. Point `endpoint` at its `/cdn-cgi/local/r2/s3` path:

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

Miniflare enforces R2's own rules, such as equal-size multipart parts, and only
answers requests addressed to `localhost` or `127.0.0.1`. The `r2` test tier
runs on Miniflare (`test/services/r2/`). The `minio` tier runs on `pgsty/silo`
(`test/services/minio/`). The other 14 services run in the `s3` tier against
Floci (`test/services/s3/`).

## Notes

- **Counterpart:** [`httpfs`](../coexistence.md#claimed-schemes) for all 16
  services. `r2://` is a [shared scheme](../coexistence.md#terms). `httpfs`
  serves the other 15 services through `s3://`, and none of those 15 schemes are
  claimed by DuckDB core or a core extension.
- **R2 multipart uploads.** R2 multipart uploads need equal-size parts, so
  `r2://` writes use 8 MiB parts unless `io_config` sets `write.chunk_size`.
  Through `s3://` pointed at R2, set `write.chunk_size` yourself. Without it,
  large writes fail at completion.
- **Virtual-hosted endpoints.** Virtual-hosted addressing requires a DNS
  endpoint and a lowercase DNS-label bucket name. When you point a
  virtual-hosted service at an IP address or a local server, set
  `enable_virtual_host_style` to `'false'`.
- **Built-in region lists.** `ionos` maps `de` to `eu-central-1` and builds
  endpoints for `eu-central-2`, `eu-central-3`, `eu-central-4`, `eu-south-2`,
  and `us-central-1`. `wasabi` builds endpoints for its documented regions. Set
  `endpoint` for any other region or alias.
- **Provider endpoints.** `oci` derives the commercial OC1 path-style endpoint.
  For another realm, set `endpoint`. For OCI's virtual-hosted endpoint, use
  [`s3://`](s3.md). `neon` reads the signing region from a standard
  `https://<branch>.storage.<cell>.<region>.aws.neon.tech` URL, and requires
  `region` for any other endpoint.

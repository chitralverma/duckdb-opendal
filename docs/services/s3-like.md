# S3 and S3-compatible services

`s3://` connects to Amazon S3 and any store that speaks the S3 API. Built-in
defaults cover 21 named S3-compatible services. Eighteen use `s3://` with a
`provider` preset in `config` (plus `'custom'` for any other S3-compatible
store). Three have their own URL scheme and secret type for account, namespace,
or project settings: Cloudflare R2 (`r2://`), Oracle Cloud Infrastructure
Object Storage (`oci://`), and Supabase Storage (`supabase://`).

This project tests `s3://` against Floci (`test/services/s3/`), `r2://` against
Miniflare (`test/services/r2/`), Garage (`provider = 'garage'`,
`test/services/garage/`), RustFS (`provider = 'rustfs'`,
`test/services/rustfs/`), SeaweedFS (`provider = 'seaweedfs'`,
`test/services/seaweedfs/`), and 17 named S3 providers plus `'custom'`,
`oci://`, and `supabase://` against `pgsty/silo`, a maintained MinIO fork
(`test/services/s3-like/`), not against each hosted vendor's live service (`cos`
is covered by config validation only because its buckets require a numeric APPID
suffix).

## URL

```text
<scheme>://bucket/path/to/object
```

The authority is the **bucket** (for example `s3://warehouse/events/2026.parquet`
or `r2://warehouse/events/2026.parquet`).

## Common secret options

These keys work in `config` across `s3`, `r2`, `oci`, and `supabase`:

- `access_key_id` and `secret_access_key` supply static credentials. When
  `provider` is set, or on `r2://`, `oci://`, or `supabase://`, they must be set
  together. Without both, each service falls back to `AWS_*` environment
  variables and the shared AWS credentials file. Generic `s3://` without
  `provider` also checks AWS IAM credential providers.
- `disable_config_load` (`'true'` or `'false'`) turns off `AWS_*` environment
  variables and shared credential files. When `provider` is set, or on `r2://`,
  `oci://`, or `supabase://`, set both `access_key_id` and `secret_access_key`
  when `'true'` (unless `s3://` sets `skip_signature`).
- `endpoint` sets an explicit HTTP(S) base URL without the bucket.
- `root` sets a prefix inside the bucket. The default is `/`.

On `s3://` (including `provider` presets), `enable_virtual_host_style` (`'true'`
or `'false'`) chooses virtual-hosted or path-style URLs. Virtual-hosted
addressing requires a DNS endpoint and a lowercase DNS-label bucket name. When
pointing a virtual-hosted provider at an IP address or local server, set
`enable_virtual_host_style` to `'false'`. `r2://`, `oci://`, and `supabase://`
always use path-style addressing and reject `enable_virtual_host_style`.

## Notes

- **Counterpart:** [`httpfs`](../coexistence.md#claimed-schemes) for `s3://`
  and `r2://`. Both `s3://` and `r2://` are
  [shared schemes](../coexistence.md#terms). `httpfs` also serves `s3a://`,
  `s3n://`, and URLs with query parameters such as `versionId` or a pre-signed
  signature. `s3://` in this extension rejects query strings. `oci://` and
  `supabase://` are not claimed by DuckDB core or a core extension.
- **Multipart uploads.** Large writes use multipart uploads. Tune concurrency
  and part size with `io_config` (see
  [configuration](../configuration.md#io_config)). Multipart uploads and paged
  or `start_after` listings use
  [redacted multi-request errors](README.md#multi-request-errors).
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

To connect another S3-compatible store through `s3://`, set `provider` to a
named provider from [S3 providers](#s3-providers-s3-with-provider) or to
`'custom'` with an explicit `endpoint` and `region`:

```sql
CREATE SECRET generic_s3 (
    TYPE s3,
    SCOPE 's3://warehouse',
    config MAP{
        'provider': 'custom',
        'endpoint': 'http://127.0.0.1:9000',
        'region': 'us-east-1',
        'access_key_id': 'minioadmin',
        'secret_access_key': 'minioadmin'
    }
);
```

## S3 providers (`s3://` with `provider`)

Set `provider` in a `TYPE s3` secret to apply a provider's default endpoint,
signing region, addressing style, and credential policy. Providers do not run
AWS IAM discovery or metadata calls, reject AWS IAM options (`profile`,
`default_region`, `role_arn`, and container credential options), and reject
`skip_signature` combined with direct credentials.

```sql
CREATE SECRET minio_lake (
    TYPE s3,
    SCOPE 's3://warehouse',
    config MAP{
        'provider': 'minio',
        'endpoint': 'http://127.0.0.1:9000',
        'access_key_id': 'minioadmin',
        'secret_access_key': 'minioadmin'
    }
);

CREATE SECRET wasabi_lake (
    TYPE s3,
    SCOPE 's3://analytics',
    config MAP{
        'provider': 'wasabi',
        'region': 'eu-west-2',
        'access_key_id': '...',
        'secret_access_key': '...'
    }
);
```

| `provider` | Service | Required in `config` | Default endpoint | Signing region | Default addressing |
| ---------- | ------- | -------------------- | ---------------- | -------------- | ------------------ |
| `b2` | [Backblaze B2](https://www.backblaze.com/docs/cloud-storage-s3-compatible-api) | `region` | `https://s3.<region>.backblazeb2.com` | `region` | path |
| `ceph-rgw` | [Ceph RGW](https://docs.ceph.com/en/latest/radosgw/s3/) | `endpoint` | *(none)* | `us-east-1` (`region` overrides) | path |
| `cos` | [Tencent Cloud COS](https://www.tencentcloud.com/document/product/436/37421) | `region` | `https://cos.<region>.myqcloud.com` | `region` | virtual-hosted |
| `custom` | Any S3-compatible store | `endpoint`, `region` | *(none)* | `region` | path |
| `exoscale` | [Exoscale Simple Object Storage](https://community.exoscale.com/product/storage/object-storage/quick-start/) | `region` | `https://sos-<region>.exo.io` | `region` | path |
| `garage` | [Garage](https://garagehq.deuxfleurs.fr/documentation/reference-manual/s3-compatibility/) | `endpoint`, `region` | *(none)* | `region` | path |
| `hetzner` | [Hetzner Object Storage](https://docs.hetzner.com/storage/object-storage/getting-started/using-s3-api-tools/) | `region` | `https://<region>.your-objectstorage.com` | `region` | virtual-hosted |
| `ionos` | [IONOS Cloud Object Storage](https://docs.ionos.com/cloud/backup-and-storage/ionos-object-storage/endpoints) | `region` | `https://s3.<location>.ionoscloud.com` | `region` | path |
| `minio` | MinIO | `endpoint` | *(none)* | `auto` (`region` overrides) | path |
| `obs` | [Huawei Cloud OBS](https://support.huaweicloud.com/intl/en-us/api-obs/obs_04_0001.html) | `region` | `https://obs.<region>.myhuaweicloud.com` | `region` | virtual-hosted |
| `oss` | [Alibaba Cloud OSS (S3 API)](https://www.alibabacloud.com/help/en/oss/developer-reference/use-amazon-s3-sdks-to-access-oss) | `region` | `https://s3.oss-<region>.aliyuncs.com` | `region` | virtual-hosted |
| `ovhcloud` | [OVHcloud Object Storage](https://docs.ovhcloud.com/en/guides/storage-and-backup/object-storage/s3-location) | `region` | `https://s3.<region>.io.cloud.ovh.net` | `region` | virtual-hosted |
| `qingstor` | [QingStor Object Storage](https://docsv4.qingcloud.com/user_guide/storage/object_storage/s3/intro/) | `region` | `https://s3.<region>.qsstor.com` | `region` | path |
| `rustfs` | [RustFS](https://docs.rustfs.com/en/developer/sdk) | `endpoint` | *(none)* | `us-east-1` (`region` overrides) | path |
| `scaleway` | [Scaleway Object Storage](https://github.com/scaleway/docs-content/blob/main/pages/object-storage/api-clients/cli-tools-and-clients.mdx) | `region` | `https://s3.<region>.scw.cloud` | `region` | path |
| `seaweedfs` | [SeaweedFS](https://github.com/seaweedfs/seaweedfs/wiki/Amazon-S3-API) | `endpoint` | *(none)* | `us-east-1` (`region` overrides) | path |
| `spaces` | [DigitalOcean Spaces](https://docs.digitalocean.com/products/spaces/reference/aws-sdks/) | `region` | `https://<region>.digitaloceanspaces.com` | `us-east-1` (`region` with explicit `endpoint`) | virtual-hosted |
| `swift` | [OpenStack Swift (s3api)](https://docs.openstack.org/swift/latest/s3_compat.html) | `endpoint` | *(none)* | `us-east-1` (`region` overrides) | path |
| `wasabi` | [Wasabi Object Storage](https://docs.wasabi.com/docs/what-are-the-service-urls-for-wasabi-s-different-storage-regions) | `region` | `https://s3.<region>.wasabisys.com` | `region` | path |

Provider notes:

- **`cos`:** Bucket names must include the numeric APPID suffix
  (`<bucket>-<appid>`).
- **`garage`:** Set `region` to `s3_region` from the cluster's `[s3_api]`
  configuration. Garage does not implement S3 object versioning. Version
  options on `opendal_stat` and `opendal_copy` fail with `Unsupported`.
  `versions := true` and `deleted := true` in `opendal_ls` and `opendal_du`
  fail with `NotImplemented`, even though `opendal_info` reports versioned
  list, source-version copy, and restore as `true`.
- **`ionos`:** Maps `de` to `eu-central-1` and builds endpoints for
  `eu-central-2`, `eu-central-3`, `eu-central-4`, `eu-south-2`, and
  `us-central-1`. Set `endpoint` for any other region or alias.
- **`minio`:** Set `enable_virtual_host_style` to `'true'` when MinIO serves
  buckets through `MINIO_DOMAIN`.
- **`spaces`:** Without `endpoint`, `region` selects the datacenter endpoint
  and signs requests in `us-east-1`. With an explicit `endpoint`, `region` is
  the signing region.
- **`wasabi`:** Builds endpoints for Wasabi's documented regions. Set
  `endpoint` for any other region or alias.

## Standalone S3-backed schemes

These services use their own URL scheme and secret type instead of `s3://` with
`provider`. All three are compiled in with `services-s3` and accept only their
own connection and credential keys.

### Cloudflare R2 (`r2://`)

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

- Set either `account_id` or `endpoint`, not both. Default endpoint:
  `https://<account_id>.r2.cloudflarestorage.com`. Signing region: `auto`.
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

### Oracle Cloud Infrastructure Object Storage (`oci://`)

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
```

- Requires `region`, plus `namespace` unless `endpoint` is set.
- Derives `https://<namespace>.compat.objectstorage.<region>.oci.customer-oci.com`
  in the commercial OC1 realm. Set `endpoint` for another realm, or use `s3://`
  with virtual-hosted addressing for OCI's virtual-hosted endpoint.

### Supabase Storage (`supabase://`)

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

- Requires `region`, plus `project_ref` unless `endpoint` is set.
- Derives `https://<project_ref>.storage.supabase.co/storage/v1/s3`. For local
  Supabase, set `endpoint` to `http://127.0.0.1:54321/storage/v1/s3` and
  `region` to `local`.
- Accepts `session_token` for user JWT authentication with Row Level Security.
- Supabase does not support S3 object versioning or restoring deleted objects.

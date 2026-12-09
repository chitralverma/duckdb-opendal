-- `httpfs` also claims `r2://`.
SET GLOBAL opendal_override_schemes = 'r2';

-- Real R2 uses `account_id`. This tier sets `endpoint` to the Miniflare R2 S3 API.
CREATE SECRET r2_common (
    TYPE r2, SCOPE 'r2://warehouse',
    config MAP{
        'endpoint': '{OPENDAL_R2_ENDPOINT}',
        'access_key_id': '{OPENDAL_R2_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_R2_SECRET_ACCESS_KEY}'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET r2_cached (
    TYPE r2, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'endpoint': '{OPENDAL_R2_ENDPOINT}',
        'access_key_id': '{OPENDAL_R2_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_R2_SECRET_ACCESS_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

-- The Floci credentials in `config.json` are test values, not secrets.
CREATE SECRET s3_common (
    TYPE s3, SCOPE 's3://{OPENDAL_S3_BUCKET}',
    config MAP{
        'access_key_id': '{OPENDAL_S3_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_S3_SECRET_ACCESS_KEY}',
        'region': '{OPENDAL_S3_REGION}',
        'endpoint': '{OPENDAL_S3_ENDPOINT}',
        'enable_virtual_host_style': 'false'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET s3_cached (
    TYPE s3, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'access_key_id': '{OPENDAL_S3_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_S3_SECRET_ACCESS_KEY}',
        'region': '{OPENDAL_S3_REGION}',
        'endpoint': '{OPENDAL_S3_ENDPOINT}',
        'enable_virtual_host_style': 'false'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

-- `test/sql/list_versions.test` needs a bucket with versioning.
CREATE SECRET s3_versioned (
    TYPE s3, SCOPE '{OPENDAL_VERSIONED_BASE}',
    config MAP{
        'access_key_id': '{OPENDAL_S3_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_S3_SECRET_ACCESS_KEY}',
        'region': '{OPENDAL_S3_REGION}',
        'endpoint': '{OPENDAL_S3_ENDPOINT}',
        'enable_virtual_host_style': 'false'
    }
);

CREATE SECRET garage_common (
    TYPE s3, SCOPE 's3://warehouse',
    config MAP{
        'provider': 'garage',
        'endpoint': '{OPENDAL_GARAGE_ENDPOINT}',
        'region': '{OPENDAL_GARAGE_REGION}',
        'access_key_id': '{OPENDAL_GARAGE_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_GARAGE_SECRET_ACCESS_KEY}'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET garage_cached (
    TYPE s3, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'provider': 'garage',
        'endpoint': '{OPENDAL_GARAGE_ENDPOINT}',
        'region': '{OPENDAL_GARAGE_REGION}',
        'access_key_id': '{OPENDAL_GARAGE_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_GARAGE_SECRET_ACCESS_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

CREATE SECRET garage_common (
    TYPE garage, SCOPE 'garage://warehouse',
    config MAP{
        'endpoint': '{OPENDAL_GARAGE_ENDPOINT}',
        'region': '{OPENDAL_GARAGE_REGION}',
        'access_key_id': '{OPENDAL_GARAGE_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_GARAGE_SECRET_ACCESS_KEY}'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET garage_cached (
    TYPE garage, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'endpoint': '{OPENDAL_GARAGE_ENDPOINT}',
        'region': '{OPENDAL_GARAGE_REGION}',
        'access_key_id': '{OPENDAL_GARAGE_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_GARAGE_SECRET_ACCESS_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

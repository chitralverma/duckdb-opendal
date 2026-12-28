-- The keys in `config.json` are test values, not secrets.
CREATE SECRET supabase_common (
    TYPE supabase, SCOPE 'supabase://warehouse',
    config MAP{
        'endpoint': '{OPENDAL_SUPABASE_ENDPOINT}',
        'region': '{OPENDAL_SUPABASE_REGION}',
        'access_key_id': '{OPENDAL_SUPABASE_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_SUPABASE_SECRET_ACCESS_KEY}'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET supabase_cached (
    TYPE supabase, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'endpoint': '{OPENDAL_SUPABASE_ENDPOINT}',
        'region': '{OPENDAL_SUPABASE_REGION}',
        'access_key_id': '{OPENDAL_SUPABASE_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_SUPABASE_SECRET_ACCESS_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

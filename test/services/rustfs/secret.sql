CREATE SECRET rustfs_common (
    TYPE rustfs, SCOPE 'rustfs://warehouse',
    config MAP{
        'endpoint': '{OPENDAL_RUSTFS_ENDPOINT}',
        'access_key_id': '{OPENDAL_RUSTFS_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_RUSTFS_SECRET_ACCESS_KEY}'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET rustfs_cached (
    TYPE rustfs, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'endpoint': '{OPENDAL_RUSTFS_ENDPOINT}',
        'access_key_id': '{OPENDAL_RUSTFS_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_RUSTFS_SECRET_ACCESS_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

-- `test/sql/list_versions.test` needs a bucket with versioning.
CREATE SECRET rustfs_versioned (
    TYPE rustfs, SCOPE '{OPENDAL_VERSIONED_BASE}',
    config MAP{
        'endpoint': '{OPENDAL_RUSTFS_ENDPOINT}',
        'access_key_id': '{OPENDAL_RUSTFS_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_RUSTFS_SECRET_ACCESS_KEY}'
    }
);

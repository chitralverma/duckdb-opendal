CREATE SECRET seaweedfs_common (
    TYPE s3, SCOPE 's3://warehouse',
    config MAP{
        'provider': 'seaweedfs',
        'endpoint': '{OPENDAL_SEAWEEDFS_ENDPOINT}',
        'access_key_id': '{OPENDAL_SEAWEEDFS_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_SEAWEEDFS_SECRET_ACCESS_KEY}'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET seaweedfs_cached (
    TYPE s3, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'provider': 'seaweedfs',
        'endpoint': '{OPENDAL_SEAWEEDFS_ENDPOINT}',
        'access_key_id': '{OPENDAL_SEAWEEDFS_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_SEAWEEDFS_SECRET_ACCESS_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

-- `test/sql/list_versions.test` needs a bucket with versioning.
CREATE SECRET seaweedfs_versioned (
    TYPE s3, SCOPE '{OPENDAL_VERSIONED_BASE}',
    config MAP{
        'provider': 'seaweedfs',
        'endpoint': '{OPENDAL_SEAWEEDFS_ENDPOINT}',
        'access_key_id': '{OPENDAL_SEAWEEDFS_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_SEAWEEDFS_SECRET_ACCESS_KEY}'
    }
);

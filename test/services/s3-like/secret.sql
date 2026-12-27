CREATE SECRET minio_common (
    TYPE minio, SCOPE 'minio://warehouse',
    config MAP{
        'endpoint': '{OPENDAL_S3_LIKE_ENDPOINT}',
        'access_key_id': '{OPENDAL_S3_LIKE_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_S3_LIKE_SECRET_ACCESS_KEY}'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET minio_cached (
    TYPE minio, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'endpoint': '{OPENDAL_S3_LIKE_ENDPOINT}',
        'access_key_id': '{OPENDAL_S3_LIKE_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_S3_LIKE_SECRET_ACCESS_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

-- `test/sql/list_versions.test` needs a bucket with versioning.
CREATE SECRET minio_versioned (
    TYPE minio, SCOPE '{OPENDAL_VERSIONED_BASE}',
    config MAP{
        'endpoint': '{OPENDAL_S3_LIKE_ENDPOINT}',
        'access_key_id': '{OPENDAL_S3_LIKE_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_S3_LIKE_SECRET_ACCESS_KEY}'
    }
);

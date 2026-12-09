-- Init script for the minio:// service (loaded by test/configs/minio.json).
CREATE SECRET minio_common (
    TYPE minio, SCOPE 'minio://warehouse',
    config MAP{
        'endpoint': '{OPENDAL_MINIO_ENDPOINT}',
        'access_key_id': '{OPENDAL_MINIO_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_MINIO_SECRET_ACCESS_KEY}'
    }
);

-- test/sql/common/cache.test reads one object through the data cache and counts
-- the requests of this secret.
CREATE SECRET minio_cached (
    TYPE minio, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'endpoint': '{OPENDAL_MINIO_ENDPOINT}',
        'access_key_id': '{OPENDAL_MINIO_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_MINIO_SECRET_ACCESS_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

-- The request-count tests count the requests of this secret (CONTRIBUTING.md,
-- "Request counts").
CREATE SECRET minio_counted (
    TYPE minio, SCOPE '{OPENDAL_COUNTED_BASE}',
    config MAP{
        'endpoint': '{OPENDAL_MINIO_ENDPOINT}',
        'access_key_id': '{OPENDAL_MINIO_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_MINIO_SECRET_ACCESS_KEY}'
    }
);

-- test/sql/common/list_versions.test lists the versions in a bucket with
-- versioning.
CREATE SECRET minio_versioned (
    TYPE minio, SCOPE '{OPENDAL_VERSIONED_BASE}',
    config MAP{
        'endpoint': '{OPENDAL_MINIO_ENDPOINT}',
        'access_key_id': '{OPENDAL_MINIO_ACCESS_KEY_ID}',
        'secret_access_key': '{OPENDAL_MINIO_SECRET_ACCESS_KEY}'
    }
);

-- Floci GCP does not check credentials, so the requests are not signed.
CREATE SECRET gcs_common (
    TYPE gcs, SCOPE 'gcs://{OPENDAL_GCS_BUCKET}',
    config MAP{
        'endpoint': '{OPENDAL_GCS_ENDPOINT}',
        'skip_signature': 'true'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET gcs_cached (
    TYPE gcs, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'endpoint': '{OPENDAL_GCS_ENDPOINT}',
        'skip_signature': 'true'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

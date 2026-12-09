-- OpenDAL derives `endpoint` (`https://<authority>`) and `account_name` (the authority up to the first dot)
-- from the URL. The secret sets only the filesystem and the credential.
CREATE SECRET azdls_common (
    TYPE azdls, SCOPE 'azdls://{OPENDAL_AZDLS_HOST}',
    config MAP{
        'filesystem': '{OPENDAL_AZDLS_FILESYSTEM}',
        'account_key': '{OPENDAL_AZDLS_ACCOUNT_KEY}'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET azdls_cached (
    TYPE azdls, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'filesystem': '{OPENDAL_AZDLS_FILESYSTEM}',
        'account_key': '{OPENDAL_AZDLS_ACCOUNT_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

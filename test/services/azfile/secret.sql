-- OpenDAL derives `endpoint` (`https://<authority>`) and `account_name` (the authority up to the first dot)
-- from the URL. The secret sets only the share name and the credential.
CREATE SECRET azfile_common (
    TYPE azfile, SCOPE 'azfile://{OPENDAL_AZFILE_HOST}',
    config MAP{
        'share_name': '{OPENDAL_AZFILE_SHARE_NAME}',
        'account_key': '{OPENDAL_AZFILE_ACCOUNT_KEY}'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET azfile_cached (
    TYPE azfile, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'share_name': '{OPENDAL_AZFILE_SHARE_NAME}',
        'account_key': '{OPENDAL_AZFILE_ACCOUNT_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

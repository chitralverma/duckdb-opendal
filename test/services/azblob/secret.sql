-- The account name and key are the public Azurite development credentials, not secrets.
-- The URL authority gives the container (`azblob://<container>/<path>`). The secret gives all other settings.
CREATE SECRET azblob_common (
    TYPE azblob, SCOPE 'azblob://{OPENDAL_AZBLOB_CONTAINER}',
    config MAP{
        'endpoint': '{OPENDAL_AZBLOB_ENDPOINT}',
        'account_name': '{OPENDAL_AZBLOB_ACCOUNT_NAME}',
        'account_key': '{OPENDAL_AZBLOB_ACCOUNT_KEY}'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET azblob_cached (
    TYPE azblob, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'endpoint': '{OPENDAL_AZBLOB_ENDPOINT}',
        'account_name': '{OPENDAL_AZBLOB_ACCOUNT_NAME}',
        'account_key': '{OPENDAL_AZBLOB_ACCOUNT_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

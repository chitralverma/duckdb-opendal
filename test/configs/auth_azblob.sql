-- Init script for the azblob:// service (loaded by test/configs/azblob.json).
-- Values come from the config JSON's test_env (pre-seeded into the runner's
-- substitution map before on_init runs), so this file is pure SQL. For the
-- Azurite emulator the account name/key are Azurite's public, well-known
-- development credentials — non-secret literals set in azblob.json.
--
-- The container comes from the URL authority (azblob://<container>/<path>);
-- everything else must come from the secret because the operator URI carries
-- no path or query.
CREATE SECRET azblob_common (
    TYPE azblob, SCOPE 'azblob://{OPENDAL_AZBLOB_CONTAINER}',
    config MAP{
        'endpoint': '{OPENDAL_AZBLOB_ENDPOINT}',
        'account_name': '{OPENDAL_AZBLOB_ACCOUNT_NAME}',
        'account_key': '{OPENDAL_AZBLOB_ACCOUNT_KEY}'
    }
);

-- test/sql/common/cache.test reads one object through the data cache and counts
-- the requests of this secret.
CREATE SECRET azblob_cached (
    TYPE azblob, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'endpoint': '{OPENDAL_AZBLOB_ENDPOINT}',
        'account_name': '{OPENDAL_AZBLOB_ACCOUNT_NAME}',
        'account_key': '{OPENDAL_AZBLOB_ACCOUNT_KEY}'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

-- The request-count tests count the requests of this secret (CONTRIBUTING.md,
-- "Request counts").
CREATE SECRET azblob_counted (
    TYPE azblob, SCOPE '{OPENDAL_COUNTED_BASE}',
    config MAP{
        'endpoint': '{OPENDAL_AZBLOB_ENDPOINT}',
        'account_name': '{OPENDAL_AZBLOB_ACCOUNT_NAME}',
        'account_key': '{OPENDAL_AZBLOB_ACCOUNT_KEY}'
    }
);

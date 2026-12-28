-- The password in `config.json` is a test value, not a secret.
-- `hacdias/webdav` rejects `PROPFIND Depth: infinity` with 403, so `disable_depth_infinity`
-- walks directories with `Depth: 1`.
CREATE SECRET webdav_common (
    TYPE webdav, SCOPE 'webdav://{OPENDAL_WEBDAV_AUTHORITY}',
    config MAP{
        'endpoint': '{OPENDAL_WEBDAV_ENDPOINT}',
        'username': '{OPENDAL_WEBDAV_USER}',
        'password': '{OPENDAL_WEBDAV_PASSWORD}',
        'disable_depth_infinity': 'true'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET webdav_cached (
    TYPE webdav, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{
        'endpoint': '{OPENDAL_WEBDAV_ENDPOINT}',
        'username': '{OPENDAL_WEBDAV_USER}',
        'password': '{OPENDAL_WEBDAV_PASSWORD}',
        'disable_depth_infinity': 'true'
    },
    cache_config MAP{'memory_size': '64 MiB'}
);

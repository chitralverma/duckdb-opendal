CREATE SECRET webhdfs_common (
    TYPE webhdfs, SCOPE 'webhdfs://{OPENDAL_WEBHDFS_AUTHORITY}',
    config MAP{
        'user_name': 'root',
        'atomic_write_dir': '/tmp/atomic',
        'disable_list_batch': 'true'
    }
);

-- `test/sql/cache.test` reads `OPENDAL_CACHED_FILE` through this data cache.
CREATE SECRET webhdfs_cached (
    TYPE webhdfs, SCOPE '{OPENDAL_CACHED_FILE}',
    config MAP{'user_name': 'root'},
    cache_config MAP{'memory_size': '64 MiB'}
);

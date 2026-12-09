-- The http service is read-only. It can stat and read, but it cannot write, list
-- or delete. So the config sets no OPENDAL_BASE, because the common suite writes
-- its own data. It sets no OPENDAL_EXTERNAL_BASE, because the last assertion of
-- test/sql/external_read.test uses a glob, which needs list. The other common
-- tests still run. test/services/http/http.test holds the read, stat and
-- capability tests.
--
-- httpfs also handles http:// and https://. Claim both schemes, so that the
-- extension load order does not decide which file system gets them.
SET GLOBAL opendal_override_schemes = 'http,https';

-- Anonymous reads need no secret, because the endpoint comes from the URL.
-- This secret applies only to the Basic-auth prefix.
CREATE SECRET http_protected (
    TYPE http, SCOPE '{OPENDAL_HTTP_PROTECTED_BASE}',
    config MAP{
        'username': '{OPENDAL_HTTP_USER}',
        'password': '{OPENDAL_HTTP_PASSWORD}'
    }
);

-- test/sql/cache.test and test/sql/metrics_requests.test read this object and
-- filter the metrics by this secret.
CREATE SECRET http_cached (
    TYPE http, SCOPE '{OPENDAL_CACHED_FILE}',
    cache_config MAP{'memory_size': '64 MiB'}
);

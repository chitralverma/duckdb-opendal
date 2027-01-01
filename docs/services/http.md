# `http://`, `https://` — HTTP servers

Read files straight off a web server, object-store URL, or any static host. One
service serves both schemes.

**Read-only.** It can `read` and `stat`; there is no write, list, glob, copy or
delete. Everything else in this extension still applies — secrets, retries,
timeouts, caching.

## URL

```text
https://example.com/data/events.parquet
http://127.0.0.1:8080/data/events.parquet
```

The authority is the **host** (with port if any); it becomes the endpoint, and
the rest of the URL is the path. Nothing else is needed, so a public file works
with no secret at all:

```sql
SELECT * FROM read_parquet('https://example.com/data/events.parquet');
```

## Secret

Only needed for authentication:

```sql
CREATE SECRET web (
    TYPE https,
    SCOPE 'https://example.com/private',
    config MAP{'username': 'reader', 'password': '...'}
);

SELECT * FROM read_parquet('https://example.com/private/events.parquet');
```

For all `config` keys, see the OpenDAL
[`http` configuration reference](https://opendal.apache.org/services/http/#configuration-reference).

Scope the secret to the prefix that needs it — URLs outside it stay anonymous.
`TYPE http` and `TYPE https` are separate secret types; use the one matching the
scheme in your URLs.

## Partitioned datasets

Globbing a dataset root needs `list`, so it fails here:

```sql
SELECT * FROM read_parquet('https://example.com/data/**/*.parquet');
-- IO Error: ... service 'http' does not support list
```

List the files explicitly instead. Hive partition columns still come from the
paths, and partition filters still prune:

```sql
SELECT year, count(*) FROM read_parquet([
    'https://example.com/data/year=2025/part-0.parquet',
    'https://example.com/data/year=2026/part-0.parquet'
], hive_partitioning = true)
GROUP BY year;
```

With `WHERE year = 2026`, the 2025 file is never fetched — DuckDB opens only the
first file (to bind the schema) and the partitions that match.

If the data lives in an object store, prefer that store's own scheme — globbing
and discovery work normally there. `http`/`https` is for hosts that only speak
plain HTTP.

## Notes

- Host names must be ASCII. Encode internationalized host names as Punycode
  (`xn--...`).
- **Query strings are rejected** (`?token=…`), so pre-signed URLs do not work
  here. Use the service's own scheme (`s3://`, `azblob://`, …) with a secret
  instead — see [configuration](../configuration.md) for the URL rules.
- **Counterpart:** [`httpfs`](../coexistence.md#claimed-schemes). `http://` and
  `https://` are [shared schemes](../coexistence.md#terms). A URL with a query
  string goes to `httpfs`.
- Range requests drive projection and filter pushdown, so reading a few columns
  from a large remote Parquet file does not download all of it. The server must
  honour `Range`: a ranged read answered with `200 OK` instead of
  `206 Partial Content` fails rather than return the wrong bytes.
- Caching helps most here; see [caching](../caching.md).
- The server cannot list, so `opendal_stat` of a path that ends with `/`
  returns a directory, also for a missing one. With an `if_*` option, a `404`
  or `403` answer fails, and so does the root.

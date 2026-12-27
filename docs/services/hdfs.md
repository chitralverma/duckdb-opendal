# `hdfs://`, `hdfs-native://` — HDFS

Reads and writes HDFS over the NameNode RPC protocol using a pure-Rust client,
with no JVM and no `libhdfs`. One service serves both `hdfs://` and
`hdfs-native://`.

HDFS has real directories. `opendal_stat` on a directory prefix returns
`mode = 'directory'`. Rename is server-side, recursive delete removes a
subtree, and writers support empty and multi-part files.

## URL

```text
hdfs://namenode.example.com:8020/path/to/file
hdfs-native://namenode.example.com:8020/path/to/file
```

The authority is a NameNode RPC address (`host:port`) or a logical nameservice
from the Hadoop client configuration. A host without a port (such as
`hdfs://mycluster/path`) is read as a logical nameservice, not port `8020`.
Include the port for a direct NameNode address. The rest of the URL is the
path.

A non-empty URL authority overrides `name_node` in a secret. When a secret sets
`name_node`, leave the URL authority empty (`hdfs:///path/to/file`, three
slashes).

## Secret

A cluster with simple authentication and a direct NameNode address needs no
secret:

```sql
SELECT * FROM read_parquet('hdfs://namenode.example.com:8020/data/events.parquet');
```

Create a secret to set `root`, `user`, `name_node`, client `options`, or
Kerberos settings:

```sql
CREATE SECRET hdfs_warehouse (
    TYPE hdfs,
    SCOPE 'hdfs://namenode.example.com:8020',
    config MAP{
        'root': '/user/analytics',
        'user': 'analytics'
    }
);

SELECT * FROM read_parquet('hdfs://namenode.example.com:8020/events/2026.parquet');
```

Each scheme matches only secrets of its own type: `TYPE hdfs` serves `hdfs://`
URLs, and `TYPE 'hdfs-native'` serves `hdfs-native://` URLs. `TYPE 'hdfs-native'`
accepts the same `config` keys and needs single quotes because of the hyphen.

For all `config` keys, see the OpenDAL
[`hdfs-native` configuration reference](https://opendal.apache.org/services/hdfs-native/#configuration-reference).

### Nameservices and high availability

A logical nameservice configured in `dfs.nameservices` works as the URL
authority. The client fails over between its NameNodes:

```sql
SELECT * FROM read_parquet('hdfs://mycluster/data/events.parquet');
```

Without a nameservice in the Hadoop XML files, list the NameNode addresses in
`name_node` inside the secret. A URL authority cannot hold a comma, so leave
the authority empty:

```sql
CREATE SECRET hdfs_ha (
    TYPE hdfs,
    SCOPE 'hdfs://',
    config MAP{'name_node': 'hdfs://nn1.example.com:8020,nn2.example.com:8020'}
);

SELECT * FROM read_parquet('hdfs:///data/events.parquet');
```

For router-based federation, list the router addresses in `name_node`.

### Default filesystem and ViewFS

Set `name_node` to `'default'` to use `fs.defaultFS` from the Hadoop
configuration, or set it to `'viewfs://<mounttable>'` to select a ViewFS mount
table directly. Leave the URL authority empty:

```sql
CREATE SECRET hdfs_default (
    TYPE hdfs,
    SCOPE 'hdfs://',
    config MAP{'name_node': 'default'}
);

SELECT * FROM read_parquet('hdfs:///data/events.parquet');
```

## Client configuration

The client reads `core-site.xml`, `hdfs-site.xml`, `yarn-site.xml`, and
`mapred-site.xml` from one directory, in this order:

1. `config_dir` in the secret. Setting `config_dir` stops the client from
   reading `HADOOP_CONF_DIR` and `HADOOP_HOME`. Opening a path fails with
   `ConfigInvalid` if `config_dir` is not an existing directory.
2. `HADOOP_CONF_DIR`.
3. `$HADOOP_HOME/etc/hadoop`.

Pass individual Hadoop client properties in `options` as a JSON object string.
Properties in `options` override values from the XML files:

```sql
CREATE SECRET hdfs_inline (
    TYPE hdfs,
    SCOPE 'hdfs://mycluster',
    config MAP{
        'options': '{"dfs.nameservices":"mycluster","dfs.ha.namenodes.mycluster":"nn1,nn2","dfs.namenode.rpc-address.mycluster.nn1":"nn1.example.com:8020","dfs.namenode.rpc-address.mycluster.nn2":"nn2.example.com:8020"}'
    }
);
```

See the
[hdfs-native supported settings](https://github.com/Kimahriman/hdfs-native#supported-hdfs-settings)
for the Hadoop properties the client uses.

`user` sets the HDFS caller name:

- Without Kerberos, the NameNode accepts `user` as the caller. When `user` is
  unset, the client uses `HADOOP_USER_NAME`, then the OS user.
- With Kerberos, the authenticated principal impersonates `user` if the cluster
  allows it through `hadoop.proxyuser.*`. When `user` is unset, the client uses
  `HADOOP_PROXY_USER`, or acts as the principal when that is also unset.

## Security

- **Kerberos.** Set `hadoop.security.authentication` to `kerberos` in `options`
  or in the Hadoop XML files. Use `kerberos_principal`, `kerberos_keytab`, and
  `kerberos_cache` in `config` to authenticate per secret, or leave them unset
  to use the default credential cache from `kinit`. Both `kerberos_keytab` and
  `kerberos_cache` require `kerberos_principal`. Any `kerberos_*` option fails
  with `ConfigInvalid` when `hadoop.security.authentication` is not `kerberos`.
  The client loads `libgssapi_krb5` at runtime (`gssapi64.dll` on Windows).
  Install `libgssapi-krb5-2` on Debian, `krb5-libs` on RHEL, `brew install krb5`
  on macOS, or MIT Kerberos for Windows (with `gssapi64.dll` on `PATH`). On
  macOS, Apple's system `libgssapi_krb5.dylib` lacks credential-store support,
  so start DuckDB with `DYLD_LIBRARY_PATH="$(brew --prefix krb5)/lib"` when
  using `kerberos_keytab` or `kerberos_cache`.
- **Delegation tokens.** Without `kerberos_*` options, the client reads tokens
  from `HADOOP_TOKEN_FILE_LOCATION` when the NameNode accepts tokens. The
  NameNode treats the token owner as the caller, and `user` does not override
  it. For a token issued to `ha-hdfs:<nameservice>`, address the cluster by its
  logical nameservice (`hdfs://<nameservice>/...`) or `name_node = 'default'`,
  not by raw host and port addresses. Set `hadoop.security.authentication` and
  `dfs.data.transfer.protection` when the cluster requires them.
- **Encryption zones (KMS).** Transparent Data Encryption is built in with
  `rustls`. The client discovers the KMS URI from NameNode server defaults when
  configured on the cluster, or reads `hadoop.security.key.provider.path` (for
  example `kms://https@kms.example.com:9600/kms`). With Kerberos, KMS requests
  authenticate with SPNEGO.
- **Wire encryption.** Set `hadoop.rpc.protection` and
  `dfs.data.transfer.protection` in `options` or in the Hadoop XML files.
- **Local path restrictions.** When `enable_external_access = false`,
  `config_dir`, `kerberos_keytab`, and `kerberos_cache` in a secret must stay
  inside `allowed_directories` or `allowed_paths` (`MEMORY:` is still allowed
  for `kerberos_cache`). This check covers secret keys only; process environment
  variables such as `HADOOP_CONF_DIR` and the default credential cache stay
  ambient host state.

## Emulator

The [`test/services/hdfs/`](../../test/services/hdfs/) tier runs a MiniDFS
cluster (a NameNode, a DataNode, a KMS, the encryption zone `/ezone`, the
nameservice `odfs-ns`, and the ViewFS mount table `odfs-view`) on Docker bridge
networking with dynamic host ports. Its proxy rewrites advertised DataNode and
KMS addresses to the published host ports so clients outside the container can
connect directly.

## Notes

- **Direct DataNode connections.** The NameNode returns DataNode addresses for
  reads and writes, so DuckDB must reach every DataNode directly. Clusters
  behind NAT or container networks often fail here. Set
  `dfs.client.use.datanode.hostname` to `true` in `options` or XML if DataNodes
  advertise internal IP addresses.
- **Process-wide delegation token file.** `HADOOP_TOKEN_FILE_LOCATION` is read
  from the process environment, not per secret.
- **ViewFS root listing.** Listing the ViewFS root (`hdfs:///`) does not return
  mount points
  ([`Kimahriman/hdfs-native#261`](https://github.com/Kimahriman/hdfs-native/issues/261)).
  List or query paths inside a mount point.
- **Erasure coding.** Erasure-coded reads and writes depend on `hdfs-native`.
  See its
  [supported feature list](https://github.com/Kimahriman/hdfs-native#supported-hdfs-features)
  for details.
- **Aborted writes.** HDFS writes do not support server-side abort. Overwriting
  an existing file with `COPY ... TO` stages through a temporary file by
  default, while writing a new file or using `USE_TMP_FILE false` writes in
  place; a crash or failed in-place write can leave a partial file.
- **Retries and timeouts.** Default
  [`retry_config`](../configuration.md#retry_config) and
  [`timeout_config`](../configuration.md#timeout_config) apply. Write timeouts
  fail without retrying, so blocks are not written twice; read timeouts retry as
  configured. `hdfs-native` defaults to 15 NameNode failover attempts
  (`dfs.client.failover.max.attempts`), so a wrong or unreachable NameNode
  address takes about two minutes to fail with an operation timeout. Set a lower
  `dfs.client.failover.max.attempts` in `options` (for example `"1"`) to fail
  faster on single-NameNode clusters. When an unreachable NameNode drops packets
  instead of refusing connections, also lower `timeout_config`
  `operation_timeout` or `retry_config` `max_times`.
- **No HTTP metrics.** HDFS uses the NameNode RPC and DataNode transfer
  protocols, not HTTP. `opendal_metrics()` reports operation metrics only,
  `HTTP` logs stay empty, and
  [`concurrent_limit`](../configuration.md#io_config) does not cap RPC or
  DataNode connections.
- **Caching.** DuckDB's
  [external file cache](../caching.md#duckdbs-external-file-cache) does not
  keep `hdfs://` or `hdfs-native://` data by default. Use the extension's
  [data cache](../caching.md) (`cache_config`) instead.
- **HTTP-only access.** When DuckDB cannot reach NameNode RPC or DataNode
  data-transfer ports, but can reach WebHDFS HTTP or HTTPS endpoints (or a
  gateway such as Knox or HttpFS), use [`webhdfs://` or `swebhdfs://`](webhdfs.md).

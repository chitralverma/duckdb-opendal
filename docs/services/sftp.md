# `sftp://` — SFTP servers

Files on a server that runs an SSH server with SFTP, such as OpenSSH. The
service uses SFTP version 3, the version that OpenSSH uses. Overwrites and
copies on the server also need two SFTP extensions, which [Notes](#notes) names.

## URL

```text
sftp://host/path/to/file
sftp://host:2222/path/to/file
```

The authority is the **server**: its host name or IP address, and its port if
the port is not 22. Put the user name in the secret, not in the URL.

Paths are relative to `root` in the secret. Without `root`, they are relative to
the login directory of the user. `root` does not limit access: the server
resolves `..`, so a path can leave `root`. The file permissions on the server
decide what the user can read and write.

## Secret

```sql
CREATE SECRET files (
    TYPE sftp,
    SCOPE 'sftp://sftp.example.com',
    config MAP{
        'user': 'alice',
        'key': '/home/alice/.ssh/id_ed25519',
        'root': '/srv/data'
    }
);

SELECT * FROM read_parquet('sftp://sftp.example.com/events/2026.parquet');
```

For all `config` keys, see the OpenDAL
[`sftp` configuration reference](https://opendal.apache.org/services/sftp/#configuration-reference).

### Authentication

`password` logs in with a password. Without `password`, the service tries
public keys in this order:

1. The private key file at `key`. The service then tries no other key.
2. The keys in the SSH agent at `SSH_AUTH_SOCK`, on Linux and macOS.
3. `~/.ssh/id_rsa`, `~/.ssh/id_ecdsa` and `~/.ssh/id_ed25519`.

- Do not set both `key` and `password`.
- `user` defaults to the `USER` or `USERNAME` environment variable.
- The service cannot read a key file that has a passphrase. Load the key into
  the SSH agent, and leave `key` unset.

### Host keys

`known_hosts_strategy` sets how the service checks the host key of the server
against `~/.ssh/known_hosts` and the other files that OpenSSH reads:

| Value              | Same key in the files | Different key in the files | Host not in the files                          |
| ------------------ | --------------------- | -------------------------- | ---------------------------------------------- |
| `strict` (default) | Accept                | Reject                     | Reject                                         |
| `add`              | Accept                | Reject                     | Add the key to `~/.ssh/known_hosts` and accept |
| `accept`           | Accept                | Accept                     | Accept                                         |

Add the key of a server before the first query, and compare its fingerprint
with the one that the server administrator gives you:

```sh
ssh-keyscan -p 2222 sftp.example.com > sftp.example.com.key
ssh-keygen -lf sftp.example.com.key
cat sftp.example.com.key >> ~/.ssh/known_hosts
```

`accept` accepts any server, also one that is not the server you expect. Use it
only for a test server.

## Emulator

Any OpenSSH server works. The
[`linuxserver/openssh-server`](https://docs.linuxserver.io/images/docker-openssh-server/)
image listens on port 2222. Set `USER_NAME`, `USER_PASSWORD` and
`PASSWORD_ACCESS=true` for a password login:

```sql
CREATE SECRET sftp_local (
    TYPE sftp,
    SCOPE 'sftp://127.0.0.1:2222',
    config MAP{
        'user': 'odfs',
        'password': 'odfs-test-secret',
        'known_hosts_strategy': 'accept'
    }
);
```

## Notes

- The service does not read `~/.ssh/config`. Set the host and port in the URL,
  and `user` and `key` in the secret.
- `ProxyJump` and `ProxyCommand` are not supported. Forward a local port, for
  example with `ssh -N -L 2222:sftp.internal:22 jump.example.com`, and use
  `sftp://127.0.0.1:2222/...`.
- On Windows, the SSH agent is not supported. Set `key` to a key file without a
  passphrase.
- A [copy on the server](../table-functions.md#opendal_copy) needs the
  `copy-data` SFTP extension, which OpenSSH has from 9.0. On a server without
  it, the copy fails. It also rejects `if_not_exists := true`.
- `COPY ... TO` an existing file writes a temporary file and renames it over
  the old one. SFTP version 3 cannot rename over a file, so this needs the
  `posix-rename@openssh.com` extension, which OpenSSH has. On a server without
  it, the overwrite fails.
- Each secret opens up to 64 SSH connections to the server. Pool waits and
  connection setup follow [`timeout_config`](../configuration.md#timeout_config).
  Turning `timeout_config` off removes that limit. The service sends no HTTP
  requests, so [`concurrent_limit`](../configuration.md#io_config) does not
  lower this number.
- DuckDB's [external file cache](../caching.md#duckdbs-external-file-cache)
  does not keep `sftp://` data. The extension's [data cache](../caching.md)
  can keep it. SFTP gives modification times in whole seconds, so an overwrite
  with the same size in the same second keeps the old data in the cache.
- After failed logins, OpenSSH 9.8 and later refuse connections from your
  address for a while. The error then says `Disconnected`, not that the login
  failed.

-- The password in `config.json` is a test value, not a secret. Each new server
-- container has a new host key, so the secret accepts any host key.
CREATE SECRET sftp_common (
    TYPE sftp, SCOPE 'sftp://{OPENDAL_SFTP_AUTHORITY}',
    config MAP{
        'user': '{OPENDAL_SFTP_USER}',
        'password': '{OPENDAL_SFTP_PASSWORD}',
        'root': '{OPENDAL_SFTP_ROOT}',
        'known_hosts_strategy': 'accept'
    }
);

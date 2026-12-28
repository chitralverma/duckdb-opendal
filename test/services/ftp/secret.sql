-- The password in `config.json` is a test value, not a secret.
-- Run the common suite over explicit FTPS (`AUTH TLS` + TLS data connections).
CREATE SECRET ftp_common (
    TYPE ftp, SCOPE 'ftp://{OPENDAL_FTP_AUTHORITY}',
    config MAP{
        'endpoint': 'ftps://{OPENDAL_FTP_AUTHORITY}',
        'user': '{OPENDAL_FTP_USER}',
        'password': '{OPENDAL_FTP_PASSWORD}'
    }
);

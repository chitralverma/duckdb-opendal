-- hdfs:// works without a secret when the URL has a NameNode authority.
-- This file exists so that each service has a `secret.sql`.
CREATE SECRET hdfs_common (TYPE hdfs, SCOPE 'hdfs://{OPENDAL_HDFS_AUTHORITY}');

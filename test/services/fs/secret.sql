-- The fs service needs a root. {TEST_DIR} is relative to the working directory,
-- so root '.' puts fs:///{TEST_DIR} at the same place as the local file system.
CREATE SECRET fs_common (TYPE fs, SCOPE 'fs://', config MAP{'root': '.'});

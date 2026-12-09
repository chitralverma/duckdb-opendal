-- memory:// works without a secret. This file exists so that each service has
-- a `secret.sql`.
CREATE SECRET memory_common (TYPE memory, SCOPE 'memory://');

-- The setting was never validated nor read: every realm signs with RS256,
-- whatever it stores ('RSA256' for the master realm). It takes effect from this
-- version on, so it starts from what the realm really does.
UPDATE realm_settings
SET default_signing_algorithm = 'RS256'
WHERE default_signing_algorithm IS DISTINCT FROM 'RS256';

ALTER TABLE realm_settings
    ALTER COLUMN default_signing_algorithm SET DEFAULT 'RS256';

ALTER TABLE refresh_tokens
    DROP COLUMN IF EXISTS previous_certificate_thumbprint,
    DROP COLUMN IF EXISTS certificate_thumbprint;

ALTER TABLE clients
    DROP COLUMN IF EXISTS tls_client_certificate_bound_access_tokens;

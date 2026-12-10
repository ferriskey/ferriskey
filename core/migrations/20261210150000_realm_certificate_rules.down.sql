ALTER TABLE realm_settings
    DROP COLUMN IF EXISTS require_certificate_bound_access_tokens,
    DROP COLUMN IF EXISTS require_client_certificate_authentication;

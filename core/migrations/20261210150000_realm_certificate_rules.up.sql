ALTER TABLE realm_settings
    ADD COLUMN require_client_certificate_authentication BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN require_certificate_bound_access_tokens BOOLEAN NOT NULL DEFAULT FALSE;

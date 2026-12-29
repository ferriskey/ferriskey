ALTER TABLE realm_settings
    ADD COLUMN password_login_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    ADD COLUMN password_login_exempt_role_id UUID NULL
        CONSTRAINT fk_realm_settings_password_login_exempt_role
        REFERENCES roles(id) ON DELETE SET NULL DEFERRABLE INITIALLY DEFERRED;

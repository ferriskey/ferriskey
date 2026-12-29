ALTER TABLE realm_settings
    DROP COLUMN IF EXISTS password_login_exempt_role_id,
    DROP COLUMN IF EXISTS password_login_enabled;

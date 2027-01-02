DROP INDEX IF EXISTS idx_clients_secret_expires_at;

ALTER TABLE clients
    DROP CONSTRAINT IF EXISTS clients_secret_lifetime_secs_check,
    DROP COLUMN IF EXISTS secret_expired_event_at,
    DROP COLUMN IF EXISTS secret_lifetime_secs,
    DROP COLUMN IF EXISTS secret_expires_at;

ALTER TABLE realm_settings
    DROP CONSTRAINT IF EXISTS realm_settings_client_secret_default_grace_secs_check,
    DROP CONSTRAINT IF EXISTS realm_settings_client_secret_lifetime_secs_check,
    DROP COLUMN IF EXISTS client_secret_default_grace_secs,
    DROP COLUMN IF EXISTS client_secret_lifetime_secs;

ALTER TABLE realm_settings
    ADD COLUMN client_secret_lifetime_secs BIGINT NULL,
    ADD COLUMN client_secret_default_grace_secs BIGINT NULL,
    ADD CONSTRAINT realm_settings_client_secret_lifetime_secs_check
        CHECK (
            client_secret_lifetime_secs IS NULL
            OR (client_secret_lifetime_secs >= 1 AND client_secret_lifetime_secs <= 315360000)
        ),
    ADD CONSTRAINT realm_settings_client_secret_default_grace_secs_check
        CHECK (
            client_secret_default_grace_secs IS NULL
            OR (client_secret_default_grace_secs >= 0 AND client_secret_default_grace_secs <= 2592000)
        );

ALTER TABLE clients
    ADD COLUMN secret_expires_at TIMESTAMPTZ NULL,
    ADD COLUMN secret_lifetime_secs BIGINT NULL,
    ADD COLUMN secret_expired_event_at TIMESTAMPTZ NULL,
    ADD CONSTRAINT clients_secret_lifetime_secs_check
        CHECK (
            secret_lifetime_secs IS NULL
            OR (secret_lifetime_secs >= 0 AND secret_lifetime_secs <= 315360000)
        );

CREATE INDEX idx_clients_secret_expires_at
    ON clients (secret_expires_at)
    WHERE secret_expires_at IS NOT NULL AND secret_expired_event_at IS NULL;

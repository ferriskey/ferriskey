ALTER TABLE realm_settings
    ADD COLUMN IF NOT EXISTS lockout_wait_increment_seconds INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS lockout_max_wait_seconds INT NULL,
    ADD COLUMN IF NOT EXISTS failure_window_seconds INT NULL,
    ADD COLUMN IF NOT EXISTS permanent_lockout_after INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS lock_window_seconds INT NULL;

ALTER TABLE realm_settings
    ADD CONSTRAINT chk_realm_settings_lockout_wait_increment_non_negative
        CHECK (lockout_wait_increment_seconds >= 0),
    ADD CONSTRAINT chk_realm_settings_lockout_max_wait_valid
        CHECK (
            lockout_max_wait_seconds IS NULL
            OR (lockout_max_wait_seconds >= 1 AND lockout_max_wait_seconds >= lockout_duration_seconds)
        ),
    ADD CONSTRAINT chk_realm_settings_failure_window_positive
        CHECK (failure_window_seconds IS NULL OR failure_window_seconds >= 1),
    ADD CONSTRAINT chk_realm_settings_permanent_lockout_after_non_negative
        CHECK (permanent_lockout_after >= 0),
    ADD CONSTRAINT chk_realm_settings_lock_window_positive
        CHECK (lock_window_seconds IS NULL OR lock_window_seconds >= 1);

ALTER TABLE users
    ADD COLUMN IF NOT EXISTS first_failed_login_at TIMESTAMPTZ NULL,
    ADD COLUMN IF NOT EXISTS consecutive_lockouts INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS first_lockout_at TIMESTAMPTZ NULL,
    ADD COLUMN IF NOT EXISTS permanently_locked BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS permanently_locked_at TIMESTAMPTZ NULL;

LOCK TABLE users IN ACCESS EXCLUSIVE MODE;

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM users WHERE permanently_locked = TRUE) THEN
        RAISE EXCEPTION 'Cannot roll back progressive/permanent lockout migration while permanently locked users exist; unlock all permanently locked accounts first';
    END IF;
END
$$;

ALTER TABLE users
    DROP COLUMN IF EXISTS permanently_locked_at,
    DROP COLUMN IF EXISTS permanently_locked,
    DROP COLUMN IF EXISTS first_lockout_at,
    DROP COLUMN IF EXISTS consecutive_lockouts,
    DROP COLUMN IF EXISTS first_failed_login_at;

ALTER TABLE realm_settings
    DROP CONSTRAINT IF EXISTS chk_realm_settings_lock_window_positive,
    DROP CONSTRAINT IF EXISTS chk_realm_settings_permanent_lockout_after_non_negative,
    DROP CONSTRAINT IF EXISTS chk_realm_settings_failure_window_positive,
    DROP CONSTRAINT IF EXISTS chk_realm_settings_lockout_max_wait_valid,
    DROP CONSTRAINT IF EXISTS chk_realm_settings_lockout_wait_increment_non_negative,
    DROP COLUMN IF EXISTS lock_window_seconds,
    DROP COLUMN IF EXISTS permanent_lockout_after,
    DROP COLUMN IF EXISTS failure_window_seconds,
    DROP COLUMN IF EXISTS lockout_max_wait_seconds,
    DROP COLUMN IF EXISTS lockout_wait_increment_seconds;

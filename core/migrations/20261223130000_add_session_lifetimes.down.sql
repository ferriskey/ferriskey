ALTER TABLE user_sessions
    DROP COLUMN offline;

ALTER TABLE clients
    DROP COLUMN sso_session_idle_timeout_secs,
    DROP COLUMN sso_session_max_lifespan_secs,
    DROP COLUMN offline_session_idle_timeout_secs,
    DROP COLUMN offline_session_max_lifespan_secs;

ALTER TABLE realm_settings
    DROP COLUMN sso_session_idle_timeout_secs,
    DROP COLUMN sso_session_max_lifespan_secs,
    DROP COLUMN offline_session_idle_timeout_secs,
    DROP COLUMN offline_session_max_lifespan_secs;

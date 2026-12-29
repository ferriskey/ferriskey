ALTER TABLE realm_settings
    ADD COLUMN sso_session_idle_timeout_secs INTEGER DEFAULT NULL,
    ADD COLUMN sso_session_max_lifespan_secs INTEGER DEFAULT NULL,
    ADD COLUMN offline_session_idle_timeout_secs INTEGER DEFAULT NULL,
    ADD COLUMN offline_session_max_lifespan_secs INTEGER DEFAULT NULL;

ALTER TABLE clients
    ADD COLUMN sso_session_idle_timeout_secs INTEGER DEFAULT NULL,
    ADD COLUMN sso_session_max_lifespan_secs INTEGER DEFAULT NULL,
    ADD COLUMN offline_session_idle_timeout_secs INTEGER DEFAULT NULL,
    ADD COLUMN offline_session_max_lifespan_secs INTEGER DEFAULT NULL;

ALTER TABLE user_sessions
    ADD COLUMN offline BOOLEAN NOT NULL DEFAULT FALSE;

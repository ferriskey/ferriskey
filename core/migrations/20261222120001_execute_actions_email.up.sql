ALTER TABLE realm_settings
    ADD COLUMN IF NOT EXISTS action_token_max_lifespan_seconds INTEGER NOT NULL DEFAULT 43200
        CHECK (action_token_max_lifespan_seconds >= 60),
    ADD COLUMN IF NOT EXISTS action_token_default_lifespan_seconds INTEGER NOT NULL DEFAULT 43200
        CHECK (action_token_default_lifespan_seconds >= 60),
    ADD COLUMN IF NOT EXISTS password_reset_ttl INTEGER NOT NULL DEFAULT 1800
        CHECK (password_reset_ttl >= 60),
    ADD COLUMN IF NOT EXISTS required_actions_template_id UUID NULL
        REFERENCES email_templates (id) ON DELETE SET NULL;

ALTER TABLE realm_settings
    ADD CONSTRAINT realm_settings_action_token_default_le_max
        CHECK (action_token_default_lifespan_seconds <= action_token_max_lifespan_seconds),
    ADD CONSTRAINT realm_settings_password_reset_ttl_le_max
        CHECK (password_reset_ttl <= action_token_max_lifespan_seconds);

CREATE TABLE IF NOT EXISTS action_tokens (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    realm_id UUID NOT NULL REFERENCES realms (id) ON DELETE CASCADE,
    email TEXT NOT NULL,
    token_id UUID NOT NULL UNIQUE,
    token_hash TEXT NOT NULL,
    actions JSONB NOT NULL,
    remaining_actions JSONB NOT NULL,
    client_id UUID NULL REFERENCES clients (id) ON DELETE SET NULL,
    redirect_uri TEXT NULL,
    execution_token_hash TEXT NULL,
    webauthn_challenge JSONB NULL,
    webauthn_challenge_issued_at TIMESTAMPTZ NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL,
    consumed_at TIMESTAMPTZ NULL,
    completed_at TIMESTAMPTZ NULL
);

CREATE INDEX IF NOT EXISTS idx_action_tokens_user_id ON action_tokens (user_id);
CREATE INDEX IF NOT EXISTS idx_action_tokens_expires_at ON action_tokens (expires_at);

ALTER TABLE login_mail_outbox
    ADD COLUMN IF NOT EXISTS metadata JSONB NULL;

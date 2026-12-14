CREATE TABLE IF NOT EXISTS login_mail_outbox (
    id UUID PRIMARY KEY,
    realm_id UUID NOT NULL REFERENCES realms(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    email TEXT NOT NULL,
    kind VARCHAR(32) NOT NULL,
    token_id UUID NOT NULL,
    base_url TEXT NOT NULL,
    user_agent TEXT NULL,
    requested_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    attempt_count INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMPTZ NOT NULL,
    leased_until TIMESTAMPTZ NULL
);

CREATE INDEX IF NOT EXISTS idx_login_mail_outbox_next_attempt_at ON login_mail_outbox (next_attempt_at);

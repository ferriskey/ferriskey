CREATE TABLE user_failed_login_sources (
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    ip_hash VARCHAR(64) NOT NULL,
    attempts INT NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_id, ip_hash)
);

UPDATE users
SET failed_login_attempts = 0
WHERE locked_until IS NULL
  AND failed_login_attempts > 0;

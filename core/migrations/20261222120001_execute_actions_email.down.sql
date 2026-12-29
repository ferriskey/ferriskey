DELETE FROM login_mail_outbox
WHERE kind = 'required_actions';

ALTER TABLE login_mail_outbox
    DROP COLUMN IF EXISTS metadata;

DROP INDEX IF EXISTS idx_action_tokens_expires_at;
DROP INDEX IF EXISTS idx_action_tokens_user_id;
DROP TABLE IF EXISTS action_tokens;

ALTER TABLE realm_settings
    DROP CONSTRAINT IF EXISTS realm_settings_password_reset_ttl_le_max,
    DROP CONSTRAINT IF EXISTS realm_settings_action_token_default_le_max;

ALTER TABLE realm_settings
    DROP COLUMN IF EXISTS required_actions_template_id,
    DROP COLUMN IF EXISTS password_reset_ttl,
    DROP COLUMN IF EXISTS action_token_default_lifespan_seconds,
    DROP COLUMN IF EXISTS action_token_max_lifespan_seconds;

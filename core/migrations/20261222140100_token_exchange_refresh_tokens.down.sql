LOCK TABLE refresh_tokens IN ACCESS EXCLUSIVE MODE;

UPDATE refresh_tokens
SET revoked = TRUE,
    status = 'revoked'
WHERE exchange_policy_id IS NOT NULL
  AND (revoked = FALSE OR status <> 'revoked');

ALTER TABLE refresh_tokens
    DROP CONSTRAINT IF EXISTS chk_refresh_tokens_exchange_context,
    DROP CONSTRAINT IF EXISTS chk_refresh_tokens_exchange_mode,
    DROP COLUMN IF EXISTS exchange_mode,
    DROP COLUMN IF EXISTS exchange_target_client_id,
    DROP COLUMN IF EXISTS exchange_act,
    DROP COLUMN IF EXISTS exchange_audience,
    DROP COLUMN IF EXISTS exchange_policy_id;

ALTER TABLE token_exchange_policies
    DROP COLUMN IF EXISTS allow_refresh_token;

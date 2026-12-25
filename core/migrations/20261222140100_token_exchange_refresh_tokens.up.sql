ALTER TABLE token_exchange_policies
    ADD COLUMN allow_refresh_token BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE refresh_tokens
    ADD COLUMN exchange_policy_id UUID NULL,
    ADD COLUMN exchange_audience TEXT NULL,
    ADD COLUMN exchange_target_client_id UUID NULL,
    ADD COLUMN exchange_mode VARCHAR(16) NULL,
    ADD COLUMN exchange_act JSONB NULL,
    ADD CONSTRAINT chk_refresh_tokens_exchange_mode
        CHECK (exchange_mode IS NULL OR exchange_mode IN ('delegation', 'impersonation')),
    ADD CONSTRAINT chk_refresh_tokens_exchange_context
        CHECK (
            (exchange_policy_id IS NULL
                AND exchange_audience IS NULL
                AND exchange_target_client_id IS NULL
                AND exchange_mode IS NULL
                AND exchange_act IS NULL)
            OR (exchange_policy_id IS NOT NULL
                AND exchange_audience IS NOT NULL
                AND exchange_target_client_id IS NOT NULL
                AND exchange_mode IS NOT NULL)
        );

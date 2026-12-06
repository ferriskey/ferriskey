CREATE TABLE identity_provider_mappers (
    id                   UUID         PRIMARY KEY,
    identity_provider_id UUID         NOT NULL REFERENCES identity_providers (id) ON DELETE CASCADE,
    realm_id             UUID         NOT NULL REFERENCES realms (id) ON DELETE CASCADE,
    name                 VARCHAR(255) NOT NULL,
    mapper_type          VARCHAR(64)  NOT NULL,
    sync_mode            VARCHAR(16)  NOT NULL,
    config               JSONB        NOT NULL,
    created_at           TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    updated_at           TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_identity_provider_mappers_name UNIQUE (identity_provider_id, name),
    CONSTRAINT ck_identity_provider_mappers_sync_mode CHECK (sync_mode IN ('import', 'force'))
);

CREATE INDEX idx_identity_provider_mappers_realm_id ON identity_provider_mappers (realm_id);

CREATE TABLE identity_provider_mapper_grants (
    mapper_id     UUID        NOT NULL REFERENCES identity_provider_mappers (id) ON DELETE CASCADE,
    user_id       UUID        NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    target_kind   VARCHAR(16) NOT NULL,
    target_key    TEXT        NOT NULL,
    assignment_id TEXT        NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT pk_identity_provider_mapper_grants PRIMARY KEY (mapper_id, user_id, target_kind, target_key),
    CONSTRAINT ck_identity_provider_mapper_grants_kind CHECK (target_kind IN ('role', 'group', 'attribute'))
);

CREATE INDEX idx_identity_provider_mapper_grants_user_id ON identity_provider_mapper_grants (user_id);

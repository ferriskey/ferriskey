CREATE TABLE realm_trust_anchors (
    id              UUID         PRIMARY KEY,
    realm_id        UUID         NOT NULL REFERENCES realms (id) ON DELETE CASCADE,
    name            VARCHAR(255) NOT NULL,
    certificate_der BYTEA        NOT NULL,
    thumbprint      VARCHAR(43)  NOT NULL,
    subject         TEXT         NOT NULL,
    not_before      TIMESTAMPTZ  NOT NULL,
    not_after       TIMESTAMPTZ  NOT NULL,
    created_at      TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_realm_trust_anchors_thumbprint UNIQUE (realm_id, thumbprint),
    CONSTRAINT uq_realm_trust_anchors_name UNIQUE (realm_id, name)
);

-- Assertions signed by an external issuer have no row in clients to hang their
-- jti on. A table of their own, rather than a new key on client_assertion_jtis,
-- keeps the previous release working while a rolling update is in progress.
CREATE TABLE external_assertion_jtis (
    issuer TEXT NOT NULL,
    jti TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (issuer, jti)
);

CREATE INDEX idx_external_assertion_jtis_expires_at ON external_assertion_jtis (expires_at);

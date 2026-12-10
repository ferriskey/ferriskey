ALTER TABLE realm_trust_anchors
    ADD COLUMN crl_url                          TEXT,
    ADD COLUMN ocsp_url                         TEXT,
    ADD COLUMN accept_unknown_revocation_status BOOLEAN NOT NULL DEFAULT FALSE;

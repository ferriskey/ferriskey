ALTER TABLE realm_trust_anchors
    DROP COLUMN IF EXISTS accept_unknown_revocation_status,
    DROP COLUMN IF EXISTS ocsp_url,
    DROP COLUMN IF EXISTS crl_url;

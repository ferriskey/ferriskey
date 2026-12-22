CREATE TABLE IF NOT EXISTS security_event_audit_keys (
    realm_id UUID PRIMARY KEY REFERENCES realms(id) ON DELETE CASCADE,
    audit_key TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

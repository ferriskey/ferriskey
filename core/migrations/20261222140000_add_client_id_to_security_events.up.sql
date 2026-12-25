ALTER TABLE security_events
    ADD COLUMN client_id UUID;

CREATE INDEX idx_security_events_realm_client_timestamp
    ON security_events (realm_id, client_id, timestamp DESC)
    WHERE client_id IS NOT NULL;

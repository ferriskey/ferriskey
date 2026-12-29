LOCK TABLE security_event_audit_keys IN ACCESS EXCLUSIVE MODE;

DO $$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM security_event_audit_keys
    ) THEN
        RAISE EXCEPTION 'Refusing to drop security_event_audit_keys while persisted realm audit keys exist (dropping them would break unknown-account hash continuity)';
    END IF;
END
$$;

DROP TABLE IF EXISTS security_event_audit_keys;

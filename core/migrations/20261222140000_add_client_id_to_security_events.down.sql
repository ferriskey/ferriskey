LOCK TABLE security_events IN ACCESS EXCLUSIVE MODE;

DO $$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM security_events
        WHERE client_id IS NOT NULL
    ) THEN
        RAISE EXCEPTION 'Refusing to drop security_events.client_id while rows with non-null client_id exist (dropping it would break audit hash-chain verification)';
    END IF;
END
$$;

DROP INDEX IF EXISTS idx_security_events_realm_client_timestamp;

ALTER TABLE security_events
    DROP COLUMN IF EXISTS client_id;

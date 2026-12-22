ALTER TABLE jwt_keys ADD COLUMN algorithm TEXT NOT NULL DEFAULT 'RS256';

DROP INDEX IF EXISTS jwt_keys_one_active_per_realm;

CREATE UNIQUE INDEX jwt_keys_one_active_per_algorithm
    ON jwt_keys (realm_id, algorithm)
    WHERE rotated_at IS NULL AND revoked_at IS NULL;

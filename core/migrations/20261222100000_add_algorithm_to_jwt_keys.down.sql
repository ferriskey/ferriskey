WITH other_keys AS (
    DELETE FROM jwt_keys
    WHERE algorithm <> 'RS256'
    RETURNING id, realm_id, private_key, public_key, created_at
)
INSERT INTO jwt_keys_superseded (id, realm_id, private_key, public_key, created_at)
SELECT id, realm_id, private_key, public_key, created_at
FROM other_keys
ON CONFLICT (id) DO NOTHING;

DROP INDEX IF EXISTS jwt_keys_one_active_per_algorithm;

ALTER TABLE jwt_keys DROP COLUMN IF EXISTS algorithm;

CREATE UNIQUE INDEX jwt_keys_one_active_per_realm
    ON jwt_keys (realm_id)
    WHERE rotated_at IS NULL AND revoked_at IS NULL;

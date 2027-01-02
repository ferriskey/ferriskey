ALTER TABLE realm_settings
    DROP COLUMN IF EXISTS require_introspection_audience;

ALTER TABLE clients
    DROP COLUMN IF EXISTS require_introspection_audience;

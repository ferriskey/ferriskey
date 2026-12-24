ALTER TABLE clients
    ADD COLUMN require_introspection_audience BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE realm_settings
    ADD COLUMN require_introspection_audience BOOLEAN NOT NULL DEFAULT FALSE;

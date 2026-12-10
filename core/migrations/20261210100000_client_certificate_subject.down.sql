ALTER TABLE clients
    DROP CONSTRAINT IF EXISTS ck_clients_certificate_subject,
    DROP COLUMN IF EXISTS certificate_subject_value,
    DROP COLUMN IF EXISTS certificate_subject_kind;

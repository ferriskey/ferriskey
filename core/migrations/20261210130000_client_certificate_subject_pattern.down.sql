UPDATE clients
SET certificate_subject_kind = NULL, certificate_subject_value = NULL
WHERE certificate_subject_kind = 'subject_dn_pattern';

ALTER TABLE clients
    DROP CONSTRAINT ck_clients_certificate_subject,
    ADD CONSTRAINT ck_clients_certificate_subject CHECK (
        (certificate_subject_kind IS NULL AND certificate_subject_value IS NULL)
        OR (
            certificate_subject_kind IS NOT NULL
            AND certificate_subject_kind IN ('subject_dn', 'san_dns', 'san_uri', 'san_ip', 'san_email')
            AND certificate_subject_value IS NOT NULL
        )
    );

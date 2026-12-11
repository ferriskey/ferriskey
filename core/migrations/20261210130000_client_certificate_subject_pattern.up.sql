ALTER TABLE clients
    DROP CONSTRAINT ck_clients_certificate_subject,
    ADD CONSTRAINT ck_clients_certificate_subject CHECK (
        (certificate_subject_kind IS NULL AND certificate_subject_value IS NULL)
        OR (
            certificate_subject_kind IS NOT NULL
            AND certificate_subject_kind IN (
                'subject_dn', 'subject_dn_pattern', 'san_dns', 'san_uri', 'san_ip', 'san_email'
            )
            AND certificate_subject_value IS NOT NULL
        )
    ) NOT VALID;

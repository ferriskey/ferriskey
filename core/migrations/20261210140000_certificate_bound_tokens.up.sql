ALTER TABLE clients
    ADD COLUMN tls_client_certificate_bound_access_tokens BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE refresh_tokens
    ADD COLUMN certificate_thumbprint VARCHAR(43),
    ADD COLUMN previous_certificate_thumbprint VARCHAR(43);

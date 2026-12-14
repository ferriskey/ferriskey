-- A token proves control of the address it was mailed to. Tokens issued before
-- this column existed carry no address and cannot be checked, so they are dropped.
DELETE FROM email_verification_tokens;

ALTER TABLE email_verification_tokens ADD COLUMN email TEXT NOT NULL;

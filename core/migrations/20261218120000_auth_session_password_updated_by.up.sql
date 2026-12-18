-- The user whose password this login replaced. A step that is sent again after
-- the change (lost answer, double submit, reload) continues the login instead
-- of being refused.
ALTER TABLE auth_sessions
    ADD COLUMN password_updated_by UUID;

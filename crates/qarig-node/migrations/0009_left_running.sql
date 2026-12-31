-- qarig node database, schema version 9: programs of a command that stay open for the commands that go on from it.

-- 1 while the node keeps them (crate::executor, ADR 0044). They are not to outlive the node program: what is found here at
-- its next start is ended.
ALTER TABLE launches ADD COLUMN kept_running INTEGER NOT NULL DEFAULT 0 CHECK (kept_running IN (0, 1));

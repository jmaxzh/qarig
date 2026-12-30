-- qarig node database, schema version 8: directories with a repository of their own, and copies of what jobs changed in them.

-- The code that was sent along last (JSON: commit, base, branch, known): such a directory has a repository of its own
-- (crate::code). NULL for a git worktree of the registered repository.
ALTER TABLE worktrees ADD COLUMN given_json TEXT;

-- One row per look at such a directory: after each attempt in it, and before something in it was replaced or removed.
-- Rows stay when the directory goes.
CREATE TABLE kept_code (
    id             INTEGER PRIMARY KEY,
    -- worktrees.lease_epoch of the directory.
    worktree       INTEGER NOT NULL,
    -- The attempt that had just ended; NULL before a replacement or a removal.
    lease_epoch    INTEGER,
    -- The git bundle; NULL when there was nothing to keep. Rows with the same content share it.
    path           TEXT,
    sha256         TEXT,
    size           INTEGER,
    -- Tells whether the content is the same.
    signature      TEXT,
    created_at_ms  INTEGER NOT NULL,
    removed_at_ms  INTEGER,
    CHECK ((path IS NULL) = (sha256 IS NULL)),
    CHECK ((path IS NULL) = (size IS NULL)),
    CHECK ((path IS NULL) = (signature IS NULL))
) STRICT;
CREATE INDEX kept_code_worktree ON kept_code (worktree, signature);

-- 1 once the hub was told what an attempt changed (the event is in the outbox).
ALTER TABLE launches ADD COLUMN changes_said INTEGER NOT NULL DEFAULT 0 CHECK (changes_said IN (0, 1));

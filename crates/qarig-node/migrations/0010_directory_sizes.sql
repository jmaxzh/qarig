-- qarig node database, schema version 10: how large a directory with each repository gets.

-- What the directories measured last took, a few for each repository. A row outlives its directory: it says how much room
-- the next one needs.
CREATE TABLE directory_sizes (
    -- worktrees.lease_epoch of the directory.
    worktree       INTEGER PRIMARY KEY,
    repo           TEXT NOT NULL,
    -- With what its series has beside it.
    bytes          INTEGER NOT NULL CHECK (bytes >= 0),
    measured_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX directory_sizes_repo ON directory_sizes (repo, measured_at_ms);

INSERT INTO directory_sizes (worktree, repo, bytes, measured_at_ms)
    SELECT w.lease_epoch, w.repo,
           w.bytes + coalesce((SELECT s.bytes FROM series s WHERE s.id = w.lease_epoch AND s.removed_at_ms IS NULL), 0),
           w.measured_at_ms
      FROM worktrees w WHERE w.bytes IS NOT NULL AND w.measured_at_ms IS NOT NULL;

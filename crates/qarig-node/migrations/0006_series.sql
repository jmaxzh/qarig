-- qarig node database, schema version 6: the directories of series of jobs, and files commands send back.

-- A series is a job and those that go on from it, each on this node (`continues`, `setup`). It has one directory for
-- the files that come along and for what its jobs make, and one for temporary files. Both are recorded before they exist.
CREATE TABLE series (
    -- The lease epoch of its first attempt.
    id             INTEGER PRIMARY KEY CHECK (id >= 1),
    -- The first job.
    job            INTEGER NOT NULL,
    -- `<worktree_root>/j-<first job>-<id>`, absolute, as programs get it.
    path           TEXT NOT NULL UNIQUE,
    -- In the system's temporary directory.
    temp_path      TEXT NOT NULL,
    -- 1 when nothing was in it and it was removed: a later job makes it again.
    emptied        INTEGER NOT NULL DEFAULT 0 CHECK (emptied IN (0, 1)),
    created_at_ms  INTEGER NOT NULL
) STRICT;

-- The attempts of a series.
CREATE TABLE series_uses (
    lease_epoch  INTEGER PRIMARY KEY CHECK (lease_epoch >= 1),
    series       INTEGER NOT NULL REFERENCES series (id) ON DELETE CASCADE,
    job          INTEGER NOT NULL,
    -- The name of its directory in `out/`: the job's number, with the lease epoch when an earlier job had the same
    -- number (a hub restored from a backup gives numbers out twice).
    out_name     TEXT NOT NULL
) STRICT;
CREATE INDEX series_uses_series ON series_uses (series, job);

-- What an attempt is to send back once it ended (a JSON array of paths).
CREATE TABLE saves (
    lease_epoch  INTEGER PRIMARY KEY CHECK (lease_epoch >= 1),
    asked_json   TEXT NOT NULL CHECK (json_valid(asked_json)),
    -- 1 once `saved_files` is in the outbox.
    done         INTEGER NOT NULL DEFAULT 0 CHECK (done IN (0, 1))
) STRICT;

-- 1 for a file sent back, whose copy goes once the hub has it: the original is in the series' directory.
ALTER TABLE evidence ADD COLUMN saved INTEGER NOT NULL DEFAULT 0 CHECK (saved IN (0, 1));

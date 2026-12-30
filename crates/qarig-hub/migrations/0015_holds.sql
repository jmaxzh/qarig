-- qarig hub database, schema version 15: devices that stay with a series of commands between two of them.

-- 1 for a command that keeps its resources for the next one of its series.
ALTER TABLE jobs ADD COLUMN hold INTEGER NOT NULL DEFAULT 0 CHECK (hold IN (0, 1));

-- Unlike a lease no job needs to run for it.
CREATE TABLE holds (
    node           TEXT NOT NULL REFERENCES nodes (name) ON DELETE CASCADE,
    resource       TEXT NOT NULL,
    series         INTEGER NOT NULL,
    -- The latest job of the series that was given to the node.
    job            INTEGER NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    -- It counts longer while that job runs.
    expires_at_ms  INTEGER NOT NULL,
    PRIMARY KEY (node, resource)
) STRICT, WITHOUT ROWID;

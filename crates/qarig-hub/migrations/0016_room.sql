-- qarig hub database, schema version 16: what jobs take of the disk of their node.

-- The free bytes of the disk jobs work on when the node began to prepare the attempt and when it had ended.
ALTER TABLE attempts ADD COLUMN disk_free_before INTEGER;
ALTER TABLE attempts ADD COLUMN disk_free_after INTEGER;
-- The bytes in the worktree it worked in, counted after it and before another attempt worked there.
ALTER TABLE attempts ADD COLUMN directory_bytes INTEGER;

-- The disk of a job that runs became nearly full. SQLite cannot change a CHECK: the table is copied.
CREATE TABLE job_attention_new (
    id     INTEGER PRIMARY KEY AUTOINCREMENT,
    job    INTEGER NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    kind   TEXT NOT NULL CHECK (kind IN ('question', 'quiet', 'offline', 'person_needed', 'disk_low')),
    at_ms  INTEGER NOT NULL
) STRICT;
INSERT INTO job_attention_new (id, job, kind, at_ms) SELECT id, job, kind, at_ms FROM job_attention;
-- Cursors that clients hold stay valid: ids go on where they were.
UPDATE sqlite_sequence SET seq = max(seq, coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'job_attention'), 0))
 WHERE name = 'job_attention_new';
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'job_attention_new', seq FROM sqlite_sequence WHERE name = 'job_attention'
     AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'job_attention_new');
DROP TABLE job_attention;
ALTER TABLE job_attention_new RENAME TO job_attention;
CREATE INDEX job_attention_job ON job_attention (job, id);

-- qarig node database, schema version 7: removing the directories of series by age, and saying what stays.

-- As for `worktrees`: set before the directory is renamed, so that after a crash a renamed one is known to be the node's.
ALTER TABLE series ADD COLUMN removing_at_ms INTEGER;
-- When it was removed. The row stays: a job that goes on from one of these attempts is refused, not started afresh.
ALTER TABLE series ADD COLUMN removed_at_ms INTEGER;
-- When the node last looked whether it can go, and why it stays although it is old enough.
ALTER TABLE series ADD COLUMN checked_at_ms INTEGER;
ALTER TABLE series ADD COLUMN kept_reason TEXT;

-- The bytes in a directory and when they were counted, which happens while no job runs.
ALTER TABLE series ADD COLUMN bytes INTEGER;
ALTER TABLE series ADD COLUMN measured_at_ms INTEGER;
ALTER TABLE worktrees ADD COLUMN bytes INTEGER;
ALTER TABLE worktrees ADD COLUMN measured_at_ms INTEGER;

-- Why a job directory stays although it is old enough: files nothing can make again that the hub never took.
ALTER TABLE job_dirs ADD COLUMN kept_reason TEXT;

-- 1 when a file that was there could not be copied: the original is the only one. Until this version that was not
-- recorded, so it may be so for each from before.
ALTER TABLE saves ADD COLUMN missed INTEGER NOT NULL DEFAULT 0 CHECK (missed IN (0, 1));
UPDATE saves SET missed = 1 WHERE done = 1;

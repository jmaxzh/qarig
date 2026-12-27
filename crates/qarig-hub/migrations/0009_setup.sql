-- qarig hub database, schema version 9: steps that run in a job's directory before its agent starts.

-- The job that runs them. Its prompt is the steps as JSON; its runtime is `command`.
ALTER TABLE jobs ADD COLUMN setup_job INTEGER REFERENCES jobs (id) ON DELETE SET NULL;
CREATE INDEX jobs_setup ON jobs (setup_job) WHERE setup_job IS NOT NULL;

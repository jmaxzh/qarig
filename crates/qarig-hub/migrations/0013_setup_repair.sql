-- qarig hub database, schema version 13: an agent repairs what kept a setup from passing.

-- On a job with a setup: whether an agent is started to repair a step that failed. NULL and 0: the job ends.
ALTER TABLE jobs ADD COLUMN setup_repair INTEGER CHECK (setup_repair IN (0, 1));

-- On the job of such an agent: the job whose setup it repairs. Its `setup_job` is the setup that failed.
ALTER TABLE jobs ADD COLUMN repair_of INTEGER REFERENCES jobs (id) ON DELETE SET NULL;

CREATE INDEX jobs_repair_of ON jobs (repair_of) WHERE repair_of IS NOT NULL;

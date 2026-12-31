-- qarig hub database, schema version 17: directories that were removed for their age and are made again.

-- For a job that goes on from an earlier one whose directory was gone: the first job that works in the
-- directory made again, which is its setup or the job itself. NULL for every other job.
ALTER TABLE jobs ADD COLUMN again_from INTEGER;

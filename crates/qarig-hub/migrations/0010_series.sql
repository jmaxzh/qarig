-- qarig hub database, schema version 10: series of jobs, files commands send back.

-- The first job of the series a job belongs to: itself, or that of the job it goes on from or that made its directory
-- ready. The jobs of a series share a directory on their node and run one at a time.
ALTER TABLE jobs ADD COLUMN series INTEGER;
WITH RECURSIVE member (id, series) AS (
    SELECT id, id FROM jobs WHERE coalesce(setup_job, continues_job) IS NULL
    UNION ALL
    SELECT j.id, m.series FROM jobs j JOIN member m ON coalesce(j.setup_job, j.continues_job) = m.id
)
UPDATE jobs SET series = (SELECT series FROM member WHERE member.id = jobs.id);
CREATE INDEX jobs_series ON jobs (series);

-- What a command is to send back once it ended (a JSON array of paths on the node).
ALTER TABLE jobs ADD COLUMN save_json TEXT;

-- The series' directory on the node and the bytes in it after the attempt.
ALTER TABLE attempts ADD COLUMN series_path TEXT;
ALTER TABLE attempts ADD COLUMN series_bytes INTEGER;

-- What the node took of it.
CREATE TABLE saved_files (
    job         INTEGER NOT NULL,
    attempt     INTEGER NOT NULL,
    position    INTEGER NOT NULL CHECK (position >= 0),
    -- The entry of jobs.save_json, from 0.
    asked       INTEGER NOT NULL CHECK (asked >= 0),
    -- Where it goes below the directory the files are written to.
    path        TEXT NOT NULL,
    -- NULL when there is none; `problem` says why.
    sha256      TEXT CHECK (sha256 IS NULL OR length(sha256) = 64),
    size        INTEGER CHECK (size IS NULL OR size >= 0),
    problem     TEXT,
    PRIMARY KEY (job, attempt, position),
    FOREIGN KEY (job, attempt) REFERENCES attempts (job, attempt) ON DELETE CASCADE,
    CHECK ((sha256 IS NULL) = (size IS NULL)),
    CHECK (sha256 IS NOT NULL OR problem IS NOT NULL)
) STRICT, WITHOUT ROWID;

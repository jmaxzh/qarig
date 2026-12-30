-- qarig hub database, schema version 13: what jobs changed in code that was sent along, and commands that install something.

-- The directory in the repository a command with such code runs in, names separated by `/`; NULL for its top.
ALTER TABLE jobs ADD COLUMN subdirectory TEXT;
-- 1 for a command that installs something on its node: one at a time there.
ALTER TABLE jobs ADD COLUMN installs INTEGER NOT NULL DEFAULT 0 CHECK (installs IN (0, 1));

-- What the node found after an attempt in a directory with such code.
CREATE TABLE code_changes (
    job          INTEGER NOT NULL,
    attempt      INTEGER NOT NULL,
    -- The commit that was sent along: what the changes are measured from.
    sent         TEXT NOT NULL,
    -- The changed files, the first ones (JSON). Untrusted.
    files_json   TEXT NOT NULL CHECK (json_valid(files_json)),
    count        INTEGER NOT NULL CHECK (count >= 0),
    commits      INTEGER NOT NULL CHECK (commits >= 0),
    -- 0 when something of the attempt could still write there.
    settled      INTEGER NOT NULL CHECK (settled IN (0, 1)),
    -- The git bundle with them; NULL when nothing changed, or with `problem`.
    sha256       TEXT CHECK (sha256 IS NULL OR length(sha256) = 64),
    size         INTEGER CHECK (size IS NULL OR size >= 0),
    -- Why they could not be kept.
    problem      TEXT,
    PRIMARY KEY (job, attempt),
    FOREIGN KEY (job, attempt) REFERENCES attempts (job, attempt) ON DELETE CASCADE,
    CHECK ((sha256 IS NULL) = (size IS NULL))
) STRICT, WITHOUT ROWID;
CREATE INDEX code_changes_sha256 ON code_changes (sha256);

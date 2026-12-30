-- qarig hub database, schema version 11: when a node removes what a series of jobs left.

-- By the node's clock, at the earliest; NULL when it does not say, or keeps it for good.
ALTER TABLE attempts ADD COLUMN series_remove_at_ms INTEGER;

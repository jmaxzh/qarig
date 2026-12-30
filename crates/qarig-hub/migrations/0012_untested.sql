-- qarig hub database, schema version 12: what the agent did not try of a check.

-- What the check asks for and the agent did not try, in its words. Untrusted. NULL when it said that it tried all of it, and
-- from nodes before protocol 1.12. A `passed` result with it does not count as passed.
ALTER TABLE check_results ADD COLUMN untested TEXT;

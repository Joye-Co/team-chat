-- Machine note (owner description) and runner machine pool (JSON array of machine ids).
ALTER TABLE machines ADD COLUMN note TEXT;
ALTER TABLE bot_runners ADD COLUMN machine_ids TEXT;

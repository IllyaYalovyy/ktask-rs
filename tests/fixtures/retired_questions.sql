-- Applied after the current V1 schema, this restores what held owner questions and
-- dependency declines, as released before the discussion replaced them.
CREATE TABLE questions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    prompt TEXT NOT NULL CHECK (length(trim(prompt)) > 0),
    state TEXT NOT NULL CHECK (state IN ('open', 'answered', 'cancelled')),
    answer TEXT,
    answered_by TEXT,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    resolved_at_ms INTEGER CHECK (resolved_at_ms >= created_at_ms)
) STRICT;
CREATE INDEX ix_questions_attempt ON questions(attempt_id, id);
ALTER TABLE task_requirements ADD COLUMN decline_reason TEXT;
ALTER TABLE task_requirements ADD COLUMN declined_by_kind TEXT;
ALTER TABLE task_requirements ADD COLUMN declined_by TEXT;

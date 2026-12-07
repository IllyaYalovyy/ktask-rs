-- Applied after the current V1 schema, this restores what held message kinds, topic
-- promotion and planner requests, as released before they were removed.
DROP TABLE discussion_messages;
DROP TABLE discussion_topics;
CREATE TABLE discussion_topics (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    title TEXT NOT NULL CHECK (length(trim(title)) > 0),
    origin_message INTEGER,
    UNIQUE (task_id, id),
    UNIQUE (task_id, origin_message),
    FOREIGN KEY (task_id, origin_message) REFERENCES discussion_messages(task_id, id)
) STRICT;
CREATE INDEX ix_discussion_topics_task ON discussion_topics(task_id, id);

CREATE TABLE discussion_messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL,
    topic_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('human','ai')),
    author TEXT NOT NULL CHECK (length(trim(author)) > 0),
    body TEXT NOT NULL CHECK (length(trim(body)) > 0),
    kind TEXT NOT NULL CHECK (kind IN ('comment','question','answer','proposal','decision','constraint','hint','critique')),
    reply_to INTEGER,
    created_at_ms INTEGER NOT NULL,
    planner_request INTEGER REFERENCES discussion_requests(id),
    UNIQUE (task_id, id),
    FOREIGN KEY (task_id, topic_id) REFERENCES discussion_topics(task_id, id) ON DELETE CASCADE,
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision),
    FOREIGN KEY (task_id, reply_to) REFERENCES discussion_messages(task_id, id),
    CHECK (kind <> 'answer' OR reply_to IS NOT NULL)
) STRICT;
CREATE INDEX ix_discussion_messages_topic ON discussion_messages(topic_id, id);
CREATE INDEX ix_discussion_replies ON discussion_messages(reply_to) WHERE reply_to IS NOT NULL;
CREATE INDEX ix_discussion_planner_messages ON discussion_messages(planner_request) WHERE planner_request IS NOT NULL;
CREATE INDEX ix_discussion_ai_messages ON discussion_messages(task_id, id) WHERE author_kind = 'ai';

CREATE TABLE discussion_requests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL,
    task_id INTEGER NOT NULL,
    topic_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    source_message INTEGER NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('discuss','challenge')),
    attempt_id INTEGER,
    deferred_attempt_id INTEGER,
    state TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued','ready','failed')),
    brief TEXT,
    executor_input TEXT,
    error TEXT,
    offered_step INTEGER REFERENCES attempt_steps(id),
    delivered_at_ms INTEGER,
    FOREIGN KEY (task_id, topic_id) REFERENCES discussion_topics(task_id, id) ON DELETE CASCADE,
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision),
    FOREIGN KEY (task_id, source_message) REFERENCES discussion_messages(task_id, id),
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    FOREIGN KEY (attempt_id, project_id, task_id, revision) REFERENCES attempts(id, project_id, task_id, revision),
    FOREIGN KEY (deferred_attempt_id, project_id, task_id, revision) REFERENCES attempts(id, project_id, task_id, revision),
    UNIQUE (source_message),
    CHECK (deferred_attempt_id IS NULL OR attempt_id IS NULL),
    CHECK (executor_input IS NULL OR (attempt_id IS NOT NULL AND state = 'ready')),
    CHECK (delivered_at_ms IS NULL OR (offered_step IS NOT NULL AND (executor_input IS NOT NULL OR state='failed')))
) STRICT;
CREATE INDEX ix_discussion_planning ON discussion_requests(project_id, id) WHERE state='queued';
CREATE INDEX ix_discussion_relay ON discussion_requests(attempt_id, id)
    WHERE delivered_at_ms IS NULL;
CREATE INDEX ix_discussion_offered ON discussion_requests(offered_step) WHERE offered_step IS NOT NULL;

ALTER TABLE attempts ADD COLUMN conversation_sealed INTEGER NOT NULL DEFAULT 0 CHECK (conversation_sealed IN (0,1));
ALTER TABLE attempt_steps ADD COLUMN discussion_context TEXT CHECK (discussion_context IS NULL OR
    (role='execution' AND discussion_context IN ('offered','received')));

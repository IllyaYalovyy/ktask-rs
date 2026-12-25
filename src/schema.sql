CREATE TABLE IF NOT EXISTS tasks (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  goal TEXT NOT NULL DEFAULT '',
  in_scope TEXT NOT NULL DEFAULT '',
  out_scope TEXT NOT NULL DEFAULT '',
  details TEXT NOT NULL DEFAULT '',
  criteria TEXT NOT NULL DEFAULT '',
  complexity TEXT NOT NULL CHECK (complexity IN ('S','M','L','XL')),
  workflow TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN
    ('incoming','ready','active','blocked','failed','done','canceled')),
  position REAL NOT NULL,
  source TEXT NOT NULL CHECK (source IN ('owner','lead')),
  -- 0 for the owner's work, one more than its source task for a follow-up.
  generation INTEGER NOT NULL DEFAULT 0,
  source_task INTEGER REFERENCES tasks(id),
  -- The task whose work led to the suggestion: its source task, or the one that filed it.
  filed_by INTEGER REFERENCES tasks(id),
  -- The Lead's step whose answer made the suggestion: a report, or the last call that stopped a
  -- task and gave a replacement. NULL for what others filed.
  suggested_in INTEGER REFERENCES steps(id),
  -- A follow-up for a fault that its source task left in its own result, not for an older
  -- problem or an improvement.
  fault INTEGER NOT NULL DEFAULT 0,
  -- A follow-up for a fault that ordinary use does not reach. Only the owner takes it up.
  edge_case INTEGER NOT NULL DEFAULT 0,
  why TEXT NOT NULL DEFAULT '',
  who TEXT NOT NULL DEFAULT '',
  if_skipped TEXT NOT NULL DEFAULT '',
  advice TEXT NOT NULL DEFAULT '',
  -- The current attempt, its repairs, the next step and what that step must fix.
  run INTEGER NOT NULL DEFAULT 0,
  round INTEGER NOT NULL DEFAULT 0,
  cursor TEXT,
  guidance TEXT NOT NULL DEFAULT '',
  design TEXT NOT NULL DEFAULT '',
  -- One sentence: why it waits, failed or ended the way it did.
  sentence TEXT NOT NULL DEFAULT '',
  summary TEXT NOT NULL DEFAULT '',
  -- Rare faults the Lead left in the delivered result, one plain line each: what leads to it
  -- and why it was left.
  limits TEXT NOT NULL DEFAULT '',
  demo TEXT NOT NULL DEFAULT '',
  stop_after INTEGER NOT NULL DEFAULT 0,
  -- Marked done by the owner: not a delivery.
  manual INTEGER NOT NULL DEFAULT 0,
  -- The owner's verdict on a delivered result: '', 'accepted' or 'rejected'.
  verdict TEXT NOT NULL DEFAULT '',
  -- NULL unless an agent or the program suggested it in Incoming. For a suggestion: '' while the
  -- owner's decision on it does not stand, 'new' once they took it up or rejected it, until the
  -- Lead has drawn its lessons from that, then 'learned'.
  owner_decision TEXT,
  delivered_commit TEXT,
  created INTEGER NOT NULL,
  started INTEGER,
  closed INTEGER
);
-- So the statistics find what each task filed, its findings and its events without reading all.
CREATE INDEX IF NOT EXISTS tasks_filed_by ON tasks(filed_by);
CREATE TABLE IF NOT EXISTS needs (
  task INTEGER NOT NULL REFERENCES tasks(id),
  needs INTEGER NOT NULL REFERENCES tasks(id),
  PRIMARY KEY (task, needs)
);
-- Every agent turn, check and Git action, including Lead turns outside a task.
CREATE TABLE IF NOT EXISTS steps (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task INTEGER REFERENCES tasks(id),
  run INTEGER NOT NULL DEFAULT 0,
  round INTEGER NOT NULL DEFAULT 0,
  step TEXT NOT NULL,
  -- lead, developer, reviewer, operator, check or git.
  kind TEXT NOT NULL,
  -- For a git step: what it did, integrate or deliver, whatever the workflow's step is named.
  git TEXT,
  -- A reply of the Lead in the discussion opened it, not the runner.
  by_reply INTEGER NOT NULL DEFAULT 0,
  provider TEXT, model TEXT, effort TEXT, session TEXT,
  workflow TEXT, workflow_hash TEXT, prompt TEXT, prompt_hash TEXT,
  -- running, waiting, passed, failed, interrupted or error. A waiting step does nothing until
  -- its provider accepts work again; the sentence says why.
  state TEXT NOT NULL,
  -- When a waiting step asks its provider again; 0 is at once.
  until INTEGER,
  sentence TEXT NOT NULL DEFAULT '',
  result TEXT,
  command TEXT, tree TEXT,
  -- For a check that ran and passed: the tree it vouches for. Empty if the run changed files.
  verified_tree TEXT,
  dir TEXT NOT NULL DEFAULT '',
  started INTEGER NOT NULL, finished INTEGER,
  -- While it is open: the last moment its process was known to be working on it.
  alive INTEGER,
  input INTEGER, cached INTEGER, output INTEGER,
  -- From a version that did not record waiting: its time may count a wait.
  waits_unrecorded INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS steps_task ON steps(task, id);
-- When a step did nothing but wait, for a provider's limit or for the Lead. No working time.
CREATE TABLE IF NOT EXISTS waits (
  step INTEGER NOT NULL REFERENCES steps(id),
  since INTEGER NOT NULL,
  -- NULL while it goes on, and if the step ended without going on.
  until INTEGER
);
CREATE INDEX IF NOT EXISTS waits_step ON waits(step);
CREATE TABLE IF NOT EXISTS findings (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task INTEGER NOT NULL REFERENCES tasks(id),
  run INTEGER NOT NULL, round INTEGER NOT NULL,
  title TEXT NOT NULL, label TEXT NOT NULL, reason TEXT NOT NULL,
  -- What the reviewer said about it: where, when, the impact and the evidence.
  details TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS findings_task ON findings(task, label);
CREATE TABLE IF NOT EXISTS topics (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task INTEGER REFERENCES tasks(id),
  title TEXT NOT NULL,
  created INTEGER NOT NULL,
  -- What agents read instead of the messages up to `summarized`, the id of the last one it
  -- covers (0 without a summary): the owner's requests in their own words, and the rest in short.
  asked TEXT NOT NULL DEFAULT '',
  summary TEXT NOT NULL DEFAULT '',
  summarized INTEGER NOT NULL DEFAULT 0,
  -- Why the operator's newest try left no summary: the line for which it was refused, or why its
  -- turn failed. At most one is set; both are empty once a summary is kept.
  refused TEXT NOT NULL DEFAULT '',
  failed TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  topic INTEGER NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
  -- owner, lead, developer or operator.
  author TEXT NOT NULL,
  body TEXT NOT NULL,
  created INTEGER NOT NULL,
  edited INTEGER,
  -- The owner has seen it; the Lead has answered it.
  seen INTEGER NOT NULL DEFAULT 0,
  answered INTEGER NOT NULL DEFAULT 0,
  -- What the Lead told the developer because of it, which goes when the message does.
  note INTEGER REFERENCES notes(id) ON DELETE SET NULL
);
-- So Current counts the messages about its task without reading those about every other.
CREATE INDEX IF NOT EXISTS topics_task ON topics(task);
CREATE INDEX IF NOT EXISTS messages_topic ON messages(topic);
-- What a working developer must hear before it goes on.
CREATE TABLE IF NOT EXISTS notes (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task INTEGER NOT NULL REFERENCES tasks(id),
  -- All of it: the owner's words and what the Lead adds.
  body TEXT NOT NULL,
  -- What the Lead adds, which every later prompt about the task repeats beside the owner's words.
  lead TEXT NOT NULL DEFAULT '',
  -- A working developer has it, or the prompt that its turn began with had it.
  delivered INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at INTEGER NOT NULL, task INTEGER, text TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS events_task ON events(task);
-- The exact prompt, workflow and memory texts that were in use.
CREATE TABLE IF NOT EXISTS versions (
  hash TEXT PRIMARY KEY, name TEXT NOT NULL, content TEXT NOT NULL, first_used INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

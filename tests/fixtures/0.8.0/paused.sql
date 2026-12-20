-- Written by ktask-mk4 0.8.0, without the texts in `versions`. As died-asked.sql, and then Run, and Pause in the same step.
BEGIN TRANSACTION;
CREATE TABLE events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at INTEGER NOT NULL, task INTEGER, text TEXT NOT NULL
);
INSERT INTO "events" VALUES(1,1797726871,1,'#1 is active.');
CREATE TABLE findings (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task INTEGER NOT NULL REFERENCES tasks(id),
  run INTEGER NOT NULL, round INTEGER NOT NULL,
  title TEXT NOT NULL, label TEXT NOT NULL, reason TEXT NOT NULL
);
CREATE TABLE messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  topic INTEGER NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
  -- owner, lead, developer or operator.
  author TEXT NOT NULL,
  body TEXT NOT NULL,
  created INTEGER NOT NULL,
  edited INTEGER,
  -- The owner has seen it; the Lead has answered it.
  seen INTEGER NOT NULL DEFAULT 0,
  answered INTEGER NOT NULL DEFAULT 0
);
INSERT INTO "messages" VALUES(1,1,'owner','What happened?',1797726872,NULL,1,1);
INSERT INTO "messages" VALUES(2,1,'lead','Understood.',1797726872,NULL,1,1);
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO "meta" VALUES('control','');
INSERT INTO "meta" VALUES('halted','');
INSERT INTO "meta" VALUES('lay-there:1','[]');
INSERT INTO "meta" VALUES('asked:1','');
INSERT INTO "meta" VALUES('context:reply-session-1','100');
INSERT INTO "meta" VALUES('lead_session','reply-session-1 1 claude/claude-fable-5-2 high');
CREATE TABLE needs (
  task INTEGER NOT NULL REFERENCES tasks(id),
  needs INTEGER NOT NULL REFERENCES tasks(id),
  PRIMARY KEY (task, needs)
);
CREATE TABLE notes (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task INTEGER NOT NULL REFERENCES tasks(id),
  body TEXT NOT NULL,
  delivered INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE steps (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task INTEGER REFERENCES tasks(id),
  run INTEGER NOT NULL DEFAULT 0,
  round INTEGER NOT NULL DEFAULT 0,
  step TEXT NOT NULL,
  -- lead, developer, reviewer, operator, check or git.
  kind TEXT NOT NULL,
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
  input INTEGER, cached INTEGER, output INTEGER
);
INSERT INTO "steps" VALUES(1,1,1,0,'start','check',NULL,NULL,NULL,NULL,'end-to-end','90e1e6287441',NULL,NULL,'passed',NULL,'',NULL,'true','cbca6b67883a265a3d61d443c89a353d46f0532b','cbca6b67883a265a3d61d443c89a353d46f0532b','task-1/00001-start',1797726872,1797726872,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(2,1,1,0,'reply','developer','claude','claude-opus-5-5','high','work-session-1','end-to-end','90e1e6287441','developer-implement','9c8d92585a48','interrupted',NULL,'ktask-mk4 ended during this step.',NULL,NULL,NULL,NULL,'task-1/00002-reply',1797726872,1797726872,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(3,1,1,0,'reply','lead','claude','claude-fable-5-2','high','reply-session-1','end-to-end',NULL,'lead-reply','1384d821bad1','passed',NULL,'','{"memory_add":[],"memory_remove":[],"note":null,"reply":"Understood.","tell_developer":false,"unblock":false}',NULL,NULL,NULL,'task-1/00003-reply',1797726872,1797726872,100,50,10);
INSERT INTO "steps" VALUES(4,1,1,0,'reply','developer','claude','claude-opus-5-5','high','work-session-1','end-to-end','90e1e6287441','developer-resume','e3eaffd4a51b','interrupted',NULL,'Interrupted by the owner.',NULL,NULL,NULL,NULL,'task-1/00004-reply',1797726872,1797726873,0,0,0);
CREATE TABLE tasks (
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
  -- A follow-up for a fault that its source task left in its own result, not for an older
  -- problem or an improvement.
  fault INTEGER NOT NULL DEFAULT 0,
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
  demo TEXT NOT NULL DEFAULT '',
  stop_after INTEGER NOT NULL DEFAULT 0,
  -- Marked done by the owner: not a delivery.
  manual INTEGER NOT NULL DEFAULT 0,
  -- The owner's verdict on a delivered result: '', 'accepted' or 'rejected'.
  verdict TEXT NOT NULL DEFAULT '',
  delivered_commit TEXT,
  created INTEGER NOT NULL,
  started INTEGER,
  closed INTEGER
);
INSERT INTO "tasks" VALUES(1,'Alpha','','','','','','M','end-to-end','active',1.0,'owner',0,NULL,0,'','','','',1,0,'reply','','','','','',0,0,'',NULL,1797726871,1797726871,NULL);
CREATE TABLE topics (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task INTEGER REFERENCES tasks(id),
  title TEXT NOT NULL,
  created INTEGER NOT NULL
);
INSERT INTO "topics" VALUES(1,1,'Alpha',1797726872);
CREATE TABLE versions (
  hash TEXT PRIMARY KEY, name TEXT NOT NULL, content TEXT NOT NULL, first_used INTEGER NOT NULL
);
CREATE INDEX steps_task ON steps(task, id);
DELETE FROM "sqlite_sequence";
INSERT INTO "sqlite_sequence" VALUES('tasks',1);
INSERT INTO "sqlite_sequence" VALUES('events',1);
INSERT INTO "sqlite_sequence" VALUES('steps',4);
INSERT INTO "sqlite_sequence" VALUES('topics',1);
INSERT INTO "sqlite_sequence" VALUES('messages',2);
COMMIT;

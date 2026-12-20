-- Written by ktask-mk4 0.8.0, without `versions`. The runner of #1 was lost in the final report,
-- after the operator had looked at a command of it. The next runner finished the report and the
-- task. Then a reply in Discussion ran a quiet command, which the operator looked at.
-- The runner of #2 was lost while it built. The next one stopped at a question for the owner. The
-- operator looked at a command of a reply, and then the owner canceled the task.
BEGIN TRANSACTION;
CREATE TABLE events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at INTEGER NOT NULL, task INTEGER, text TEXT NOT NULL
);
INSERT INTO "events" VALUES(1,1797755871,1,'#1 is active.');
INSERT INTO "events" VALUES(2,1797755878,1,'#1 is done. Work 1 is done.');
INSERT INTO "events" VALUES(3,1797755878,NULL,'Nothing is ready to run.');
INSERT INTO "events" VALUES(4,1797755880,2,'#2 is active.');
INSERT INTO "events" VALUES(5,1797755883,2,'#2 is blocked. The Lead asks: The developer cannot go on without this: An account.');
INSERT INTO "events" VALUES(6,1797755883,NULL,'Nothing is ready to run.');
INSERT INTO "events" VALUES(7,1797755885,2,'#2 is canceled. Not now');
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
INSERT INTO "messages" VALUES(1,1,'owner','Was it long?',1797755878,NULL,1,1);
INSERT INTO "messages" VALUES(2,1,'lead','Understood.',1797755880,NULL,0,1);
INSERT INTO "messages" VALUES(3,2,'lead','The developer cannot go on without this: An account.',1797755883,NULL,0,1);
INSERT INTO "messages" VALUES(4,2,'owner','Which account?',1797755884,NULL,1,1);
INSERT INTO "messages" VALUES(5,2,'lead','Understood.',1797755885,NULL,0,1);
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO "meta" VALUES('control','');
INSERT INTO "meta" VALUES('halted','');
INSERT INTO "meta" VALUES('lay-there:1','');
INSERT INTO "meta" VALUES('asked:1','');
INSERT INTO "meta" VALUES('context:work-session-1','100');
INSERT INTO "meta" VALUES('heard:1','0');
INSERT INTO "meta" VALUES('context:operator-session-1','100');
INSERT INTO "meta" VALUES('context:report-session-2','100');
INSERT INTO "meta" VALUES('lead_session','report-session-2 3 claude/claude-fable-5-2 high');
INSERT INTO "meta" VALUES('context:operator-session-2','100');
INSERT INTO "meta" VALUES('lay-there:2','[]');
INSERT INTO "meta" VALUES('asked:2','');
INSERT INTO "meta" VALUES('context:work-session-2','100');
INSERT INTO "meta" VALUES('context:operator-session-3','100');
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
INSERT INTO "steps" VALUES(1,1,1,0,'start','check',NULL,NULL,NULL,NULL,'end-to-end','60ee4b9055f1',NULL,NULL,'passed',NULL,'',NULL,'true','cbca6b67883a265a3d61d443c89a353d46f0532b','cbca6b67883a265a3d61d443c89a353d46f0532b','task-1/00001-start',1797755871,1797755871,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(2,1,1,0,'implement','developer','claude','claude-opus-5-5','high','work-session-1','end-to-end','60ee4b9055f1','developer-implement','9c8d92585a48','passed',NULL,'Work 1 is done.','{"answers":[],"blocked_on":null,"demo":"Demo 1.","result":"done","sentence":"Work 1 is done."}',NULL,NULL,NULL,'task-1/00002-implement',1797755871,1797755871,100,50,10);
INSERT INTO "steps" VALUES(3,1,1,0,'check','check',NULL,NULL,NULL,NULL,'end-to-end','60ee4b9055f1',NULL,NULL,'passed',NULL,'',NULL,'true','75271a28ec5736800b5fce5dc5e5124244ab41a3','75271a28ec5736800b5fce5dc5e5124244ab41a3','task-1/00003-check',1797755872,1797755872,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(4,1,1,0,'full','check',NULL,NULL,NULL,NULL,'end-to-end','60ee4b9055f1',NULL,NULL,'passed',NULL,'Passed before on exactly these files.',NULL,'true','75271a28ec5736800b5fce5dc5e5124244ab41a3',NULL,'',1797755872,1797755872,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(5,1,1,0,'review','reviewer','codex','gpt-6.2-astra','high','tests-review-session-1','end-to-end','60ee4b9055f1','review-tests','619a12c4d788','passed',NULL,'The tests review found nothing that blocks.','{"blockers":[],"follow_ups":[]}',NULL,'75271a28ec5736800b5fce5dc5e5124244ab41a3',NULL,'task-1/00005-review',1797755872,1797755872,60,40,10);
INSERT INTO "steps" VALUES(6,1,1,0,'review','reviewer','codex','gpt-6.2-astra','high','code-review-session-1','end-to-end','60ee4b9055f1','review-code','6482529a72dd','passed',NULL,'The code review found nothing that blocks.','{"blockers":[],"follow_ups":[]}',NULL,'75271a28ec5736800b5fce5dc5e5124244ab41a3',NULL,'task-1/00006-review',1797755872,1797755872,60,40,10);
INSERT INTO "steps" VALUES(7,1,1,0,'review','reviewer','codex','gpt-6.2-astra','high','architecture-review-session-1','end-to-end','60ee4b9055f1','review-architecture','3d4b0b52bb4e','passed',NULL,'The architecture review found nothing that blocks.','{"blockers":[],"follow_ups":[]}',NULL,'75271a28ec5736800b5fce5dc5e5124244ab41a3',NULL,'task-1/00007-review',1797755872,1797755872,60,40,10);
INSERT INTO "steps" VALUES(8,1,1,0,'review','reviewer','codex','gpt-6.2-astra','high','review-session-1','end-to-end','60ee4b9055f1','review-task','d126f1ee4d98','passed',NULL,'The task review found nothing that blocks.','{"blockers":[],"follow_ups":[]}',NULL,'75271a28ec5736800b5fce5dc5e5124244ab41a3',NULL,'task-1/00008-review',1797755872,1797755872,60,40,10);
INSERT INTO "steps" VALUES(9,1,1,0,'decide','lead',NULL,NULL,NULL,NULL,'end-to-end','60ee4b9055f1',NULL,NULL,'passed',NULL,'Nothing to decide: the reviewer reported no problem.','{"sentence":"Nothing to decide: the reviewer reported no problem.","findings":[],"missing":[]}',NULL,NULL,NULL,'task-1/00009-decide',1797755872,1797755872,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(10,1,1,0,'integrate','git',NULL,NULL,NULL,NULL,'end-to-end','60ee4b9055f1',NULL,NULL,'passed',NULL,'',NULL,NULL,NULL,NULL,'',1797755872,1797755873,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(11,1,1,0,'version','developer','claude','claude-opus-5-5','high','work-session-1','end-to-end','60ee4b9055f1','developer-version','747809e0e91d','passed',NULL,'Work 1 is done.','{"answers":[],"blocked_on":null,"demo":"Demo 1.","result":"done","sentence":"Work 1 is done."}',NULL,NULL,NULL,'task-1/00011-version',1797755873,1797755873,100,50,10);
INSERT INTO "steps" VALUES(12,1,1,0,'merged','check',NULL,NULL,NULL,NULL,'end-to-end','60ee4b9055f1',NULL,NULL,'passed',NULL,'Passed before on exactly these files.',NULL,'true','75271a28ec5736800b5fce5dc5e5124244ab41a3',NULL,'',1797755873,1797755873,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(13,1,1,0,'deliver','git',NULL,NULL,NULL,NULL,'end-to-end','60ee4b9055f1',NULL,NULL,'passed',NULL,'Delivered as 74747ff288.',NULL,NULL,NULL,NULL,'',1797755873,1797755874,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(14,1,1,0,'report','lead','claude','claude-fable-5-2','high','report-session-1','end-to-end','60ee4b9055f1','lead-report','9eb5b6ac739f','interrupted',NULL,'ktask-mk4 ended during this step.',NULL,NULL,NULL,NULL,'task-1/00014-report',1797755874,1797755874,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(15,1,1,0,'operator','operator','claude','claude-haiku-5-5',NULL,'operator-session-1','end-to-end',NULL,'operator-look','bc1317b20b12','passed',NULL,'It has a reason to wait.','{"action":"wait","sentence":"It has a reason to wait."}',NULL,NULL,NULL,'task-1/00015-operator',1797755875,1797755875,100,50,10);
INSERT INTO "steps" VALUES(16,1,1,0,'report','lead','claude','claude-fable-5-2','high','report-session-2','end-to-end','60ee4b9055f1','lead-report','9eb5b6ac739f','passed',NULL,'It is delivered.','{"follow_ups":[],"memory_add":[],"memory_remove":[],"sentence":"It is delivered.","summary":"The user has it now."}',NULL,NULL,NULL,'task-1/00016-report',1797755878,1797755878,100,50,10);
INSERT INTO "steps" VALUES(17,1,1,0,'tidy','operator',NULL,NULL,NULL,NULL,'end-to-end','60ee4b9055f1',NULL,NULL,'passed',NULL,'Nothing to tidy up: the task left 0 KB beside the project''s files.',NULL,NULL,NULL,NULL,'',1797755878,1797755878,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(18,1,1,0,'reply','lead','claude','claude-fable-5-2','high','report-session-2','end-to-end',NULL,'lead-reply','1384d821bad1','passed',NULL,'','{"memory_add":[],"memory_remove":[],"note":null,"reply":"Understood.","tell_developer":false,"unblock":false}',NULL,NULL,NULL,'task-1/00018-reply',1797755878,1797755880,100,50,10);
INSERT INTO "steps" VALUES(19,1,1,0,'operator','operator','claude','claude-haiku-5-5',NULL,'operator-session-2','end-to-end',NULL,'operator-look','bc1317b20b12','passed',NULL,'It has a reason to wait.','{"action":"wait","sentence":"It has a reason to wait."}',NULL,NULL,NULL,'task-1/00019-operator',1797755879,1797755880,100,50,10);
INSERT INTO "steps" VALUES(20,2,1,0,'start','check',NULL,NULL,NULL,NULL,'end-to-end','60ee4b9055f1',NULL,NULL,'passed',NULL,'Passed before on exactly these files.',NULL,'true','75271a28ec5736800b5fce5dc5e5124244ab41a3',NULL,'',1797755880,1797755880,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(21,2,1,0,'implement','developer','claude','claude-opus-5-5','high','work-session-2','end-to-end','60ee4b9055f1','developer-implement','9c8d92585a48','interrupted',NULL,'ktask-mk4 ended during this step.',NULL,NULL,NULL,NULL,'task-2/00021-implement',1797755880,1797755880,NULL,NULL,NULL);
INSERT INTO "steps" VALUES(22,2,1,0,'implement','developer','claude','claude-opus-5-5','high','work-session-2','end-to-end','60ee4b9055f1','developer-resume','e3eaffd4a51b','interrupted',NULL,'Work 3 is done.','{"answers":[],"blocked_on":"An account.","demo":"Demo 3.","result":"blocked","sentence":"Work 3 is done."}',NULL,NULL,NULL,'task-2/00022-implement',1797755882,1797755883,100,50,10);
INSERT INTO "steps" VALUES(23,2,1,0,'reply','lead','claude','claude-fable-5-2','high','report-session-2','end-to-end',NULL,'lead-reply','1384d821bad1','passed',NULL,'','{"memory_add":[],"memory_remove":[],"note":null,"reply":"Understood.","tell_developer":false,"unblock":false}',NULL,NULL,NULL,'task-2/00023-reply',1797755884,1797755885,100,50,10);
INSERT INTO "steps" VALUES(24,2,1,0,'operator','operator','claude','claude-haiku-5-5',NULL,'operator-session-3','end-to-end',NULL,'operator-look','bc1317b20b12','passed',NULL,'It has a reason to wait.','{"action":"wait","sentence":"It has a reason to wait."}',NULL,NULL,NULL,'task-2/00024-operator',1797755885,1797755885,100,50,10);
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
INSERT INTO "tasks" VALUES(1,'Patience','','','','','','M','end-to-end','done',1.0,'owner',0,NULL,0,'','','','',1,0,NULL,'','','Work 1 is done.','The user has it now.','Demo 1.',0,0,'','74747ff288a581d42d60074f55285c939f811b3a',1797755870,1797755871,1797755878);
INSERT INTO "tasks" VALUES(2,'Greet','','','','','','M','end-to-end','canceled',2.0,'owner',0,NULL,0,'','','','',1,0,'implement','','','Not now','','',0,0,'',NULL,1797755880,1797755880,1797755885);
CREATE TABLE topics (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task INTEGER REFERENCES tasks(id),
  title TEXT NOT NULL,
  created INTEGER NOT NULL
);
INSERT INTO "topics" VALUES(1,1,'Patience',1797755878);
INSERT INTO "topics" VALUES(2,2,'Greet',1797755883);
CREATE TABLE versions (
  hash TEXT PRIMARY KEY, name TEXT NOT NULL, content TEXT NOT NULL, first_used INTEGER NOT NULL
);
CREATE INDEX steps_task ON steps(task, id);
DELETE FROM "sqlite_sequence";
INSERT INTO "sqlite_sequence" VALUES('tasks',2);
INSERT INTO "sqlite_sequence" VALUES('events',7);
INSERT INTO "sqlite_sequence" VALUES('steps',24);
INSERT INTO "sqlite_sequence" VALUES('topics',2);
INSERT INTO "sqlite_sequence" VALUES('messages',5);
COMMIT;

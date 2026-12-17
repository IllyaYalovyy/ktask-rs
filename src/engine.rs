//! Runs a project's queue: takes the next task through its workflow, step by step.
use crate::{
    db::{Db, NewStep, Task},
    files::{Every, Model, Project, hash},
    git::{Delivered, Repo},
    lead::{Decision, Design, Final, Help, Report},
    process::{self, Line, Spec, Tick},
    prompt::{Vars, render},
    text,
    turn::{Ask, Crew, End, Halt},
    workflow::{Action, Agent, Check, DONE, Git, Output, STOP, Step, Workflow},
};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::{fs::File, process::Command, time::Duration};

#[derive(Deserialize)]
struct Work {
    result: String,
    blocked_on: Option<String>,
}

#[derive(Deserialize)]
struct Review {
    blockers: Vec<Problem>,
    #[serde(rename = "follow_ups")]
    _follow_ups: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Problem {
    title: String,
    location: String,
    in_scope: bool,
    trigger: String,
    evidence: String,
    required: String,
}

/// Where a step leads.
enum Outcome {
    Pass,
    /// With what has to be fixed.
    Fail(String),
    Moved,
    Blocked(String),
    Interrupted,
}

const MOVES: usize = 5;

/// Held while a runner works. `None` when another one already does.
pub fn lock(project: &Project) -> Result<Option<File>> {
    let file = File::create(project.dir.join("runner.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Looks with a shared lock, so that several programs can look at the same time.
pub fn running(project: &Project) -> bool {
    File::create(project.dir.join("runner.lock")).is_ok_and(|file| {
        matches!(
            file.try_lock_shared(),
            Err(std::fs::TryLockError::WouldBlock)
        )
    })
}

/// Starts a runner, or a reply of the Lead, that lives on when this program ends.
pub fn detach(project: &Project, command: &str) -> Result<()> {
    let log = File::options()
        .create(true)
        .append(true)
        .open(project.dir.join("runner.log"))?;
    let mut child = Command::new("setsid")
        .arg("--fork")
        .arg(std::env::current_exe()?)
        .args(["--project", &project.name, command])
        .env("MK4_HOME", &project.home.0)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    child.wait()?;
    Ok(())
}

/// Asks a working runner to pause or stop. Without one, a stop takes effect at once.
pub fn control(project: &Project, db: &Db, what: &str) -> Result<()> {
    if running(project) {
        return db.set_meta("control", what);
    }
    if what == "stop"
        && let Some(task) = db.next()?.filter(|t| t.state == "active")
    {
        db.transition(
            task.id,
            "ready",
            "Stopped by the owner. The work so far is kept.",
        )?;
    }
    Ok(())
}

/// Works through the queue until it is empty, or the owner or a problem stops it.
pub fn run(project: Project) -> Result<()> {
    // A screen that looks at the lock holds it for a moment; another runner keeps it.
    let mut held = None;
    for _ in 0..20 {
        held = lock(&project)?;
        if held.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some(_lock) = held else {
        bail!("{} is already running.", project.name);
    };
    let crew = Crew::open(project, true)?;
    crew.db.set_meta("control", "")?;
    crew.db.set_meta("halted", "")?;
    // Only a runner that died leaves a step running.
    crew.db.conn.execute(
        "UPDATE steps SET state='interrupted', sentence='The runner ended during this step.',
           finished=started WHERE state='running' AND (task IS NOT NULL OR step='groom')",
        [],
    )?;
    crew.remove_old_logs()?;
    let end = crew.run_queue();
    let control = crew.db.meta("control")?;
    if control == "stop"
        && let Some(task) = crew.db.next()?.filter(|t| t.state == "active")
    {
        Repo::open(&crew.project)?.save(task.id)?;
        crew.db.transition(
            task.id,
            "ready",
            "Stopped by the owner. The work so far is kept.",
        )?;
    }
    crew.db.set_meta("control", "")?;
    crew.db.set_meta("waiting", "")?;
    if let Err(error) = &end {
        crew.db.set_meta("halted", &format!("{error:#}"))?;
        crew.db.event(None, &format!("Stopped: {error:#}"))?;
    }
    end
}

impl Crew {
    /// The database keeps what happened; only the files of long finished steps go.
    fn remove_old_logs(&self) -> Result<()> {
        let days = self.config.keep_logs_days;
        if days == 0 {
            return Ok(());
        }
        let old = self.db.query_steps(
            "WHERE dir <> '' AND finished < ?1 AND (task IS NULL OR
               task IN (SELECT id FROM tasks WHERE state IN ('done', 'canceled')))",
            [crate::db::now() - days * 86_400],
        )?;
        for step in old {
            std::fs::remove_dir_all(self.project.artifacts().join(&step.dir)).ok();
            self.db
                .conn
                .execute("UPDATE steps SET dir='' WHERE id=?1", [step.id])?;
        }
        Ok(())
    }

    /// Adds the prepared tasks that are due, each only once at a time. Counting starts when the
    /// schedule is first seen.
    fn queue_scheduled(&self) -> Result<()> {
        for (name, every) in &self.project.settings.schedule {
            let key = format!("scheduled:{name}");
            let delivered: i64 = self.db.conn.query_row(
                "SELECT count(*) FROM tasks WHERE state='done' AND NOT manual",
                [],
                |r| r.get(0),
            )?;
            let now = crate::db::now();
            // "deliveries time task", as they were when it was last queued.
            let last = self.db.meta(&key)?;
            let last: Vec<i64> = last.split(' ').filter_map(|n| n.parse().ok()).collect();
            let &[count, time, task] = &last[..] else {
                self.db.set_meta(&key, &format!("{delivered} {now} 0"))?;
                continue;
            };
            let due = match every {
                Every::Tasks(n) => delivered - count >= *n,
                Every::Days(n) => now - time >= n * 86_400,
            };
            if !due || self.db.task(task).is_ok_and(|t| t.open()) {
                continue;
            }
            let id = self.db.add(&Task {
                // Like a follow-up: what comes out of it waits for the owner.
                source: "lead".into(),
                generation: 1,
                why: format!("project.yaml asks for it {every}."),
                ..crate::cli::prepared_task(&self.project, name)?
            })?;
            self.db.set_meta(&key, &format!("{delivered} {now} {id}"))?;
            self.db
                .event(Some(id), &format!("#{id} is queued, as scheduled: {name}."))?;
        }
        Ok(())
    }

    fn run_queue(&self) -> Result<()> {
        loop {
            if self.interrupted()? {
                return Ok(());
            }
            self.queue_scheduled()?;
            let Some(task) = self.db.next()? else {
                if self.groom()? {
                    continue;
                }
                return self.db.event(None, "Nothing is ready to run.");
            };
            self.run_task(task.id)?;
            let task = self.db.task(task.id)?;
            if task.stop_after && !matches!(task.state.as_str(), "active" | "ready") {
                self.db.set(task.id, "stop_after", false)?;
                return self.db.event(
                    None,
                    &format!("The queue stops after #{}, as you asked.", task.id),
                );
            }
        }
    }

    fn run_task(&self, id: i64) -> Result<()> {
        let mut task = self.db.task(id)?;
        let source = self
            .project
            .read(&format!("workflows/{}.yaml", task.workflow))?;
        let workflow = Workflow::parse(&source)
            .with_context(|| format!("The workflow {} is not usable", task.workflow))?;
        let version = hash(&source);
        self.db
            .remember_version(&version, &task.workflow, &source)?;
        if task.state == "ready" {
            if task.cursor.is_none() {
                self.db.set(id, "run", task.run + 1)?;
                self.db.set(id, "round", 0)?;
            }
            if task.started.is_none() {
                self.db.set(id, "started", crate::db::now())?;
            }
            self.db.set_meta(&format!("asked:{id}"), "")?;
            self.db.transition(id, "active", "")?;
        }
        let repo = Repo::open(&self.project)?;
        repo.start(id)?;
        let mut moves = 0;
        loop {
            task = self.db.task(id)?;
            let cursor = match &task.cursor {
                Some(cursor) if workflow.step(cursor).is_ok() => cursor.clone(),
                // A new attempt, or a workflow that was changed meanwhile.
                _ => workflow
                    .steps
                    .first()
                    .context("The workflow has no steps.")?
                    .id
                    .clone(),
            };
            self.db.set(id, "cursor", &cursor)?;
            let step = workflow.step(&cursor)?;
            if !step.applies(&task.complexity) {
                self.db.set(id, "cursor", workflow.after(step))?;
                continue;
            }
            let outcome = match step.action()? {
                Action::Agent(agent, prompt, output) => self.agent_step(
                    &task, step, agent, prompt, output, &repo, &workflow, &version,
                )?,
                Action::Check(check) => self.check_step(&task, step, check, &repo, &version)?,
                Action::Git(Git::Integrate) => self.integrate_step(&task, step, &repo, &version)?,
                Action::Git(Git::Deliver) => {
                    if let Some(judge) = workflow.judge()
                        && self.owner_spoke_since_judgement(id)?
                    {
                        self.db.event(
                            Some(id),
                            "The owner wrote meanwhile, so the work is judged again.",
                        )?;
                        self.db.set(id, "cursor", &judge.id)?;
                        continue;
                    }
                    self.deliver_step(&task, step, &repo, &version)?
                }
            };
            let next = match outcome {
                Outcome::Pass => workflow.after(step),
                Outcome::Moved => {
                    moves += 1;
                    if moves > MOVES {
                        let halt = "The base branch keeps changing during delivery. Press Run to try again.";
                        return Err(Halt(halt.into()).into());
                    }
                    step.moved.clone().unwrap_or_else(|| step.id.clone())
                }
                Outcome::Fail(guidance) => {
                    self.db.set(id, "guidance", &guidance)?;
                    step.fail.clone().unwrap_or(STOP.into())
                }
                Outcome::Blocked(question) => {
                    repo.save(id)?;
                    return self.ask_owner(id, &question);
                }
                Outcome::Interrupted => return Ok(()),
            };
            match self.enter(id, &next, step, &workflow, &repo)? {
                Entered::Step => {}
                Entered::Interrupted => return Ok(()),
                Entered::Done => {
                    self.db.set(id, "cursor", None::<String>)?;
                    let sentence = self.last_sentence(&task)?;
                    return self.db.transition(id, "done", &sentence);
                }
                Entered::Failed => {
                    repo.save(id)?;
                    self.db.set(id, "cursor", None::<String>)?;
                    let sentence = self.last_sentence(&task)?;
                    return self.db.transition(id, "failed", &sentence);
                }
            }
        }
    }

    /// Moves on to `next`. A repair step uses up one repair; when none is left, the workflow's
    /// `exhausted:` step follows, once.
    fn enter(
        &self,
        id: i64,
        next: &str,
        from: &Step,
        workflow: &Workflow,
        repo: &Repo,
    ) -> Result<Entered> {
        let mut next = next.to_owned();
        let task = self.db.task(id)?;
        if workflow.step(&next).is_ok_and(|s| s.repair) {
            if task.round >= workflow.repair_limit {
                next = workflow.exhausted.clone();
                let visited = self
                    .db
                    .last_result(&task, &format!("step='{}'", next.replace('\'', "")))?;
                if visited.is_some() {
                    next = STOP.into();
                }
            } else {
                // Twice the same trouble: the Lead looks for the cause before the next try. After
                // its own decision the Lead has just done that.
                let round = task.round + 1;
                if round >= 2 && from.output != Some(Output::Decision) {
                    let mut vars = self.vars(Some(&task))?;
                    vars.insert("round", round.to_string());
                    vars.insert("repair_limit", workflow.repair_limit.to_string());
                    vars.insert("attempts", self.attempts(&task)?);
                    vars.insert("base", repo.base()?);
                    match self.lead::<Help>(Some(&task), "help", "lead-help", "help", vars, None)? {
                        End::Answer { answer, .. } => {
                            let plan =
                                format!("{}\n\n### What failed\n{}", answer.plan, task.guidance);
                            self.db.set(id, "guidance", plan)?;
                        }
                        // The cursor still points at the failed step, which runs again after Run.
                        _ => return Ok(Entered::Interrupted),
                    }
                }
                self.db.set(id, "round", round)?;
            }
        }
        match next.as_str() {
            DONE => Ok(Entered::Done),
            STOP => Ok(Entered::Failed),
            _ => {
                self.db.set(id, "cursor", &next)?;
                Ok(Entered::Step)
            }
        }
    }

    /// The latest judgement in words: the developer's when the task is done, else the last one.
    fn last_sentence(&self, task: &Task) -> Result<String> {
        let delivered = self
            .db
            .last_result(task, "kind='git' AND step='deliver' AND state='passed'")?;
        let filter = if delivered.is_some() {
            "kind='developer' AND state='passed' AND sentence<>''"
        } else {
            "sentence<>''"
        };
        Ok(self
            .db
            .last_result(task, filter)?
            .map(|s| s.sentence)
            .unwrap_or_default())
    }

    #[allow(clippy::too_many_arguments)]
    fn agent_step(
        &self,
        task: &Task,
        step: &Step,
        agent: Agent,
        prompt: &str,
        output: Output,
        repo: &Repo,
        workflow: &Workflow,
        version: &str,
    ) -> Result<Outcome> {
        let heard = self.last_word(task.id)?;
        let mut vars = self.vars(Some(task))?;
        vars.insert("repair_limit", workflow.repair_limit.to_string());
        if agent == Agent::Developer {
            let outcome = self.developer_step(task, step, prompt, vars, version)?;
            repo.save(task.id)?;
            return Ok(outcome);
        }
        self.describe_change(task, repo, &mut vars)?;
        vars.insert("attempts", self.attempts(task)?);
        let reviews = self.db.query_steps(
            "WHERE task=?1 AND run=?2 AND round=?3 AND kind='reviewer' AND state='passed' ORDER BY id",
            [task.id, task.run, task.round],
        )?;
        let reviews: Vec<String> = reviews.into_iter().filter_map(|s| s.result).collect();
        vars.insert("review", text::or_none(reviews.join("\n\n")));
        match output {
            Output::Review => {
                let judges = step.judges();
                let end = self.turn::<Review>(Ask {
                    task: Some(task),
                    step: &step.id,
                    kind: "reviewer",
                    model: &self.config.models["reviewer"],
                    session: None,
                    prompt: render(&self.project, prompt, &vars)?,
                    schema: "review",
                    part: None,
                    workflow_hash: Some(version),
                    vars,
                })?;
                let End::Answer { step, answer } = end else {
                    return Ok(Outcome::Interrupted);
                };
                // A problem outside the task stays in the answer, where the Lead's report finds it.
                let blockers: Vec<&Problem> = answer
                    .blockers
                    .iter()
                    .filter(|p| p.in_scope || !judges)
                    .collect();
                let sentence = match &blockers[..] {
                    [] => "The reviewer found nothing that blocks.".into(),
                    [only] => format!("The reviewer reports: {}", only.title),
                    [first, ..] => format!(
                        "The reviewer reports {} problems, first: {}",
                        blockers.len(),
                        first.title
                    ),
                };
                if !judges {
                    self.sentence(step, "passed", &sentence)?;
                    return Ok(Outcome::Pass);
                }
                self.heard(task, heard)?;
                if blockers.is_empty() {
                    self.sentence(step, "passed", &sentence)?;
                    return Ok(Outcome::Pass);
                }
                self.sentence(step, "failed", &sentence)?;
                let mut problems = Vec::new();
                for problem in &blockers {
                    self.finding(task, &problem.title, "blocker", &problem.evidence)?;
                    problems.push(problem.describe());
                }
                Ok(Outcome::Fail(problems.join("\n\n")))
            }
            Output::Design => {
                let End::Answer { answer, .. } = self.lead::<Design>(
                    Some(task),
                    &step.id,
                    prompt,
                    "design",
                    vars,
                    Some(version),
                )?
                else {
                    return Ok(Outcome::Interrupted);
                };
                self.db.set(task.id, "design", &answer.design)?;
                if let Some(complexity) = answer.complexity.filter(|c| *c != task.complexity) {
                    self.db.event(
                        Some(task.id),
                        &format!(
                            "The Lead changed the complexity of #{} to {complexity}.",
                            task.id
                        ),
                    )?;
                    self.db.set(task.id, "complexity", complexity)?;
                }
                Ok(
                    match answer.owner_question.filter(|q| !q.trim().is_empty()) {
                        Some(question) => {
                            // Designing again after the reply would only repeat this.
                            self.db.set(task.id, "cursor", workflow.after(step))?;
                            Outcome::Blocked(question)
                        }
                        None => Outcome::Pass,
                    },
                )
            }
            Output::Decision => {
                let End::Answer { step, answer } = self.lead::<Decision>(
                    Some(task),
                    &step.id,
                    prompt,
                    "decision",
                    vars,
                    Some(version),
                )?
                else {
                    return Ok(Outcome::Interrupted);
                };
                self.heard(task, heard)?;
                self.decided(task, step, answer)
            }
            Output::Final => {
                let End::Answer { step, answer } =
                    self.lead::<Final>(Some(task), &step.id, prompt, "final", vars, Some(version))?
                else {
                    return Ok(Outcome::Interrupted);
                };
                if answer.action == "accept" {
                    self.deliverable(task, answer.summary.as_deref().unwrap_or(&answer.sentence))?;
                    return Ok(Outcome::Pass);
                }
                if let Some(replacement) = &answer.replacement {
                    self.file_follow_up(task, replacement)?;
                }
                self.sentence(step, "failed", &answer.sentence)?;
                Ok(Outcome::Fail(task.guidance.clone()))
            }
            Output::Report => {
                vars.insert("commit", task.delivered_commit.clone().unwrap_or_default());
                let End::Answer { answer, .. } = self.lead::<Report>(
                    Some(task),
                    &step.id,
                    prompt,
                    "report",
                    vars,
                    Some(version),
                )?
                else {
                    return Ok(Outcome::Interrupted);
                };
                for item in &answer.follow_ups {
                    self.file_follow_up(task, item)?;
                }
                self.deliverable(task, &answer.summary)?;
                Ok(Outcome::Pass)
            }
            Output::Work => bail!("Step {}: only the developer returns work.", step.id),
        }
    }

    fn sentence(&self, step: i64, state: &str, sentence: &str) -> Result<()> {
        self.db.conn.execute(
            "UPDATE steps SET state=?2, sentence=?3 WHERE id=?1",
            (step, state, sentence),
        )?;
        Ok(())
    }

    fn finding(&self, task: &Task, title: &str, label: &str, reason: &str) -> Result<()> {
        self.db.conn.execute(
            "INSERT INTO findings (task, run, round, title, label, reason) VALUES (?1,?2,?3,?4,?5,?6)",
            (task.id, task.run, task.round, title, label, reason),
        )?;
        Ok(())
    }

    /// Remembers the owner's last message that a judgement took into account.
    fn heard(&self, task: &Task, message: i64) -> Result<()> {
        self.db
            .set_meta(&format!("heard:{}", task.id), &message.to_string())
    }

    fn decided(&self, task: &Task, step: i64, decision: Decision) -> Result<Outcome> {
        let mut blockers = Vec::new();
        for finding in &decision.findings {
            self.finding(task, &finding.title, &finding.label, &finding.reason)?;
            if finding.label == "blocker" {
                blockers.push(format!("- {}: {}", finding.title, finding.reason));
            }
        }
        if decision.accept && blockers.is_empty() {
            for item in &decision.follow_ups {
                self.file_follow_up(task, item)?;
            }
            self.deliverable(
                task,
                decision.summary.as_deref().unwrap_or(&decision.sentence),
            )?;
            return Ok(Outcome::Pass);
        }
        self.sentence(step, "failed", &decision.sentence)?;
        let plan = decision.plan.unwrap_or(decision.sentence);
        Ok(Outcome::Fail(format!("{plan}\n\n{}", blockers.join("\n"))))
    }

    /// Keeps what History shows about the result.
    fn deliverable(&self, task: &Task, summary: &str) -> Result<()> {
        self.db.set(task.id, "summary", summary)
    }

    fn developer_model(&self, task: &Task) -> Result<&Model> {
        self.config
            .models
            .get(&task.complexity)
            .with_context(|| format!("config.yaml has no model for {}", task.complexity))
    }

    fn developer_step(
        &self,
        task: &Task,
        step: &Step,
        prompt: &str,
        vars: Vars,
        version: &str,
    ) -> Result<Outcome> {
        let model = self.developer_model(task)?;
        // The developer keeps its session for the whole task while the model stays the same.
        let label = [Some(&model.model), model.effort.as_ref()];
        let label = label
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        let before = self
            .db
            .query_steps(
                "WHERE task=?1 AND run=?2 AND kind='developer' ORDER BY id DESC LIMIT 1",
                [task.id, task.run],
            )?
            .pop();
        let session = before
            .as_ref()
            .filter(|s| s.model == label)
            .and_then(|s| s.session.clone());
        let resumes =
            session.is_some() && before.is_some_and(|s| s.state != "passed" && s.step == step.id);
        let prompt = if resumes { "developer-resume" } else { prompt };
        let end = self.turn::<Work>(Ask {
            task: Some(task),
            step: &step.id,
            kind: "developer",
            model,
            session,
            prompt: render(&self.project, prompt, &vars)?,
            schema: "work",
            part: None,
            workflow_hash: Some(version),
            vars,
        })?;
        match end {
            End::Interrupted => Ok(Outcome::Interrupted),
            End::Blocked(question) => Ok(Outcome::Blocked(question)),
            End::Answer { step, answer } if answer.result == "blocked" => {
                self.db
                    .conn
                    .execute("UPDATE steps SET state='interrupted' WHERE id=?1", [step])?;
                let need = answer
                    .blocked_on
                    .unwrap_or("something outside the project".into());
                Ok(Outcome::Blocked(format!(
                    "The developer cannot go on without this: {need}"
                )))
            }
            End::Answer { step, .. } => {
                let demo: String = self.db.conn.query_row(
                    "SELECT coalesce(json_extract(result, '$.demo'), '') FROM steps WHERE id=?1",
                    [step],
                    |r| r.get(0),
                )?;
                self.db.set(task.id, "demo", demo)?;
                Ok(Outcome::Pass)
            }
        }
    }

    fn check_step(
        &self,
        task: &Task,
        step: &Step,
        check: Check,
        repo: &Repo,
        version: &str,
    ) -> Result<Outcome> {
        repo.save(task.id)?;
        let command = match check {
            Check::Focused => &self.project.settings.checks.focused,
            Check::Full => &self.project.settings.checks.full,
        };
        let Some(command) = command else {
            return Ok(Outcome::Pass);
        };
        let tree = repo.tree()?;
        let id = self.db.start_step(&NewStep {
            task: Some(task),
            step: &step.id,
            kind: "check",
            workflow_hash: Some(version),
            command: Some(command),
            tree: Some(&tree),
            ..NewStep::default()
        })?;
        let known: bool = self.db.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM steps WHERE kind='check' AND state='passed' AND command=?1 AND tree=?2)",
            [command, &tree],
            |r| r.get(0),
        )?;
        if known {
            self.db
                .end_step(id, "passed", "Passed before on exactly these files.", None)?;
            return Ok(Outcome::Pass);
        }
        let mut record = self.record(id, Some(task.id), &step.id)?;
        record.log(&format!("$ {command}"))?;
        let spec = Spec {
            program: "sh",
            args: vec!["-c".into(), command.clone()],
            input: String::new(),
            env: vec![("MK4_BASE_COMMIT", repo.base()?)],
            write: true,
            extra: Vec::new(),
        };
        let minutes = self.config.check_timeout_minutes;
        let mut running = process::start(
            &self.project,
            &self.config,
            spec,
            Duration::from_secs(minutes * 60),
        )?;
        let mut looked = std::time::Instant::now();
        let mut watch = self.watch();
        let whole = process::Command {
            text: command.clone(),
            ..Default::default()
        };
        let mut stuck = None;
        let code = loop {
            match running.tick()? {
                Tick::Line(Line::Out(text) | Line::Err(text)) => record.log(&text)?,
                Tick::Exited(code) => break Some(code),
                Tick::TimedOut => break None,
                Tick::Quiet => {}
            }
            if looked.elapsed() > Duration::from_millis(500) {
                looked = std::time::Instant::now();
                if self.interrupted()? {
                    self.db
                        .end_step(id, "interrupted", "Interrupted by the owner.", None)?;
                    return Ok(Outcome::Interrupted);
                }
                stuck = self.stuck(Some(task), &mut watch, &running, &whole, &mut record)?;
                if let Some(stuck) = &stuck {
                    self.note_stop(Some(task), "the check", stuck, &mut record)?;
                    break None;
                }
            }
        };
        drop(running);
        if code == Some(0) {
            self.db.end_step(id, "passed", "", None)?;
            return Ok(Outcome::Pass);
        }
        let log = std::fs::read_to_string(record.dir.join("log.txt"))?;
        let how = match (code, &stuck) {
            (Some(code), _) => format!("ended with exit code {code}"),
            (None, Some(stuck)) => format!("was stopped after {}, stuck", stuck.minutes),
            (None, None) => format!("took longer than {minutes} minutes"),
        };
        let sentence = match stuck.map(|s| s.sentence).or_else(|| telling_line(&log)) {
            Some(line) => format!("`{command}` {how}: {line}"),
            None => format!("`{command}` {how}."),
        };
        self.db.end_step(id, "failed", &sentence, None)?;
        Ok(Outcome::Fail(format!(
            "The check {sentence}\n\nThe end of its output:\n\n```\n{}\n```\n\nThe complete output is in {}.",
            text::tail(&log, 120, 10_000),
            record.dir.join("log.txt").display()
        )))
    }

    fn git_step(&self, task: &Task, step: &Step, version: &str) -> Result<i64> {
        self.db.start_step(&NewStep {
            task: Some(task),
            step: &step.id,
            kind: "git",
            workflow_hash: Some(version),
            ..NewStep::default()
        })
    }

    fn integrate_step(
        &self,
        task: &Task,
        step: &Step,
        repo: &Repo,
        version: &str,
    ) -> Result<Outcome> {
        let id = self.git_step(task, step, version)?;
        let markers = repo.markers()?;
        let (sentence, files) = if markers.is_empty() {
            repo.save(task.id)?;
            match repo.integrate()? {
                None => {
                    self.db.end_step(id, "passed", "", None)?;
                    return Ok(Outcome::Pass);
                }
                Some(files) => (
                    "Newer work on the base branch conflicts with this change.",
                    files,
                ),
            }
        } else {
            ("Conflict markers are still in the files.", markers)
        };
        self.db.end_step(id, "failed", sentence, None)?;
        Ok(Outcome::Fail(format!(
            "{sentence} Resolve the conflict markers so that both changes work. Do not commit. The files:\n{files}"
        )))
    }

    fn deliver_step(
        &self,
        task: &Task,
        step: &Step,
        repo: &Repo,
        version: &str,
    ) -> Result<Outcome> {
        let id = self.git_step(task, step, version)?;
        let mut vars = self.vars(Some(task))?;
        let said = self
            .db
            .last_result(task, "kind='developer' AND state='passed'")?;
        vars.insert("sentence", said.map(|s| s.sentence).unwrap_or_default());
        let message = render(&self.project, "commit-message", &vars)?;
        repo.save(task.id)?;
        let change = repo.change_in(&self.project.settings.protected)?;
        if !change.is_empty() && self.db.meta(&format!("approved:{}", task.id))? != hash(&change) {
            self.record(id, Some(task.id), &step.id)?.log(&change)?;
            self.db
                .set_meta(&format!("asked:{}", task.id), &hash(&change))?;
            self.db.end_step(
                id,
                "interrupted",
                "Changes protected files, so it waits for your approval.",
                None,
            )?;
            let files = change.split("\n\n").next().unwrap_or_default();
            return Ok(Outcome::Blocked(format!(
                "The work is finished, but it changes files that you protect:\n\n{files}\n\nThe log of the {} step shows the exact change. Approve it, or write here what should happen instead.",
                step.id
            )));
        }
        match repo.deliver(message.text()) {
            Ok(Delivered::Commit(commit)) => {
                self.db.set(task.id, "delivered_commit", &commit)?;
                if task.summary.is_empty() {
                    self.deliverable(task, vars["sentence"].as_str())?;
                }
                self.db.end_step(
                    id,
                    "passed",
                    &format!("Delivered as {}.", &commit[..10]),
                    None,
                )?;
                Ok(Outcome::Pass)
            }
            Ok(Delivered::Moved) => {
                self.db.end_step(
                    id,
                    "interrupted",
                    "The base branch moved; the work is checked again.",
                    None,
                )?;
                Ok(Outcome::Moved)
            }
            Err(error) => {
                let sentence = format!("{error:#}");
                self.db.end_step(id, "failed", &sentence, None)?;
                Ok(Outcome::Fail(sentence))
            }
        }
    }
}

impl Problem {
    fn describe(&self) -> String {
        format!(
            "### {}\n- Where: {}\n- When: {}\n- Evidence: {}\n- Must be true afterwards: {}",
            self.title, self.location, self.trigger, self.evidence, self.required
        )
    }
}

enum Entered {
    Step,
    Done,
    Failed,
    Interrupted,
}

/// The line of a failed check that most likely says what is wrong.
fn telling_line(log: &str) -> Option<String> {
    let words = ["panicked at", "error", "failed", "failure"];
    words.iter().find_map(|word| {
        log.lines()
            .skip(1)
            .find(|line| line.to_lowercase().contains(word))
            .map(|line| line.trim().chars().take(160).collect())
    })
}

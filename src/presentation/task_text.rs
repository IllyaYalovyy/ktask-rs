//! The one task text. `ktask show` prints it in full; task details print the overview and
//! page through each attempt's evidence in their own sections.
use super::{model_setting, role_setting};
use crate::application::{
    Definition, ROLES, Revision, Task, brief::Brief, categories::Category, lenses::Lens, limits,
    usage_report::RoleUsage, usage_report::UsageTotals,
};
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// Definitions, revisions, attempt summaries and resolution.
    Overview,
    /// The overview plus each attempt's report, artifacts, checks, verdicts and output.
    Full,
    /// Full, with the stored failure texts in place of ops' sentences for them.
    Raw,
}

/// Usage across all of a task's attempts.
pub fn usage(task: &Task) -> UsageTotals {
    let mut total = UsageTotals::default();
    for attempt in &task.attempts {
        total.merge(&attempt.usage);
    }
    total
}

/// "Revision 2 · Title", then its approval, goal, criteria, the executor model and its limits.
pub fn revision(revision: &Revision, escape: fn(&str) -> String) -> String {
    let definition = &revision.definition;
    // Review, validation and remediation always run with the defaults: only the executor is
    // a task's own choice.
    let models = escape(&role_setting(ROLES[0], definition.models[0].as_ref()));
    // On the approval line: a row of its own would push the models out of a short pane.
    let category = revision.category.as_ref().map_or(String::new(), |c| {
        format!(" · Category: {}", category_text(c, escape))
    });
    let lenses = if revision.lenses.is_empty() {
        String::new()
    } else {
        format!(
            " · Review lenses: {}",
            lens_list(&revision.lenses, |lens| escape(&lens.name))
        )
    };
    let limits = execution_limits(definition)
        .map(|(name, value)| format!("{name}: {value}"))
        .join(" · ");
    let repeat_checks = if definition.check_runs > 1 {
        format!(" · Full-suite check runs: {}", definition.check_runs)
    } else {
        String::new()
    };
    let preparation = preparation_text(revision, escape) + &reversal_text(revision, escape);
    format!(
        "Revision {} · {}\nApproval: {} · {}{category}{lenses}\n{preparation}Goal: {}\nAcceptance: {}\n{models}\n{limits}{repeat_checks}",
        revision.number,
        escape(&definition.title),
        revision.lifecycle,
        escape(revision.actor.as_deref().unwrap_or("not recorded")),
        escape(&definition.goal),
        definition
            .criteria
            .iter()
            .enumerate()
            .map(|(i, criterion)| format!("{}: {}", i + 1, escape(criterion)))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

fn preparation_text(revision: &Revision, escape: fn(&str) -> String) -> String {
    revision
        .preparation
        .as_ref()
        .map_or_else(String::new, |prep| {
            format!(
                "{} · {}\n{}\n",
                prep.label(),
                escape(&prep.planner),
                escape(&prep.reason)
            )
        })
}

/// "Intended change of direction · planner codex/x", then the evidence behind it.
fn reversal_text(revision: &Revision, escape: fn(&str) -> String) -> String {
    revision
        .reversal
        .as_ref()
        .map_or_else(String::new, |record| {
            format!(
                "{} · {}\nEvidence: {}\n",
                record.label(),
                escape(&record.planner),
                escape(&record.evidence)
            )
        })
}

pub(crate) fn revision_text<'a>(
    label: &str,
    number: i64,
    title: &str,
    goal: &str,
    criteria: impl IntoIterator<Item = &'a str>,
) -> String {
    let mut text =
        format!("{label} revision {number} · {title}\nGoal: {goal}\nAcceptance criteria\n");
    for (index, criterion) in criteria.into_iter().enumerate() {
        let _ = writeln!(text, "{}. {criterion}", index + 1);
    }
    text
}

fn category_text(category: &Category, escape: fn(&str) -> String) -> String {
    let checks = if category.checks {
        "checks apply"
    } else {
        "no checks"
    };
    format!(
        "{} ({}, {checks})",
        escape(&category.name),
        category.scope.label()
    )
}

fn lens_list(lenses: &[Lens], format_name: impl FnMut(&Lens) -> String) -> String {
    lenses
        .iter()
        .map(format_name)
        .collect::<Vec<_>>()
        .join(", ")
}

fn execution_limits(definition: &Definition) -> [(&'static str, String); 3] {
    [
        (
            "Attempt limit",
            definition
                .attempt_limit
                .map_or("unlimited".into(), |limit| limit.to_string()),
        ),
        ("Task limit", limits::label(definition.timeout_ms)),
        ("Stage limit", limits::label(definition.stage_timeout_ms)),
    ]
}

fn execution_settings(revision: &Revision, show_check_runs: bool) -> Vec<(&'static str, String)> {
    let definition = &revision.definition;
    let category = revision.category.as_ref().map_or_else(
        || "none".into(),
        |category| category_text(category, str::to_owned),
    );
    let lenses = if revision.lenses.is_empty() {
        "none".into()
    } else {
        lens_list(&revision.lenses, |lens| {
            format!("{} ({})", lens.name, lens.scope.label())
        })
    };
    let mut settings = vec![
        ("Kind", definition.kind.as_str().to_owned()),
        ("Work category", category),
        ("Review lenses", lenses),
    ];
    settings.push((
        super::ROLES[0],
        model_setting(definition.models[0].as_ref()),
    ));
    settings.extend(execution_limits(definition));
    if show_check_runs {
        settings.push(("Full-suite check runs", definition.check_runs.to_string()));
    }
    settings
}

/// Keep the proposal first, followed by its ready counterpart and the changed settings.
pub(crate) fn revision_decision(draft: &Revision, ready: Option<&Revision>) -> String {
    let section = |label, revision: &Revision| {
        revision_text(
            label,
            revision.number,
            &revision.definition.title,
            &revision.definition.goal,
            revision.definition.criteria.iter().map(String::as_str),
        )
    };
    let mut text = section("Proposed", draft);
    if let Some((heading, _)) = text.split_once('\n') {
        let decided = preparation_text(draft, str::to_owned) + &reversal_text(draft, str::to_owned);
        text.insert_str(heading.len() + 1, &decided);
    }
    let show_check_runs =
        draft.definition.check_runs > 1 || ready.is_some_and(|r| r.definition.check_runs > 1);
    let proposed_settings = execution_settings(draft, show_check_runs);
    if let Some(ready) = ready {
        let _ = write!(text, "\n{}", section("Effective ready", ready));
        text.push_str("\nExecution setting changes (ready → proposed)\n");
        let start = text.len();
        for ((setting, proposed), (_, effective)) in proposed_settings
            .into_iter()
            .zip(execution_settings(ready, show_check_runs))
        {
            if proposed != effective {
                let _ = writeln!(text, "{setting}: {effective} → {proposed}");
            }
        }
        pinned_prompt_changes(&mut text, ready, draft);
        if text.len() == start {
            text.push_str("None");
        }
    } else {
        text.push_str("\nNo ready revision\n\nProposed execution settings\n");
        for (setting, value) in proposed_settings {
            let _ = writeln!(text, "{setting}: {value}");
        }
    }
    text.trim_end().to_owned()
}

fn pinned_prompt_changes(text: &mut String, ready: &Revision, draft: &Revision) {
    if let (Some(ready), Some(draft)) = (&ready.category, &draft.category)
        && ready.name.eq_ignore_ascii_case(&draft.name)
    {
        for role in crate::application::categories::TEMPLATE_ROLES {
            let before = ready.templates.get(role).unwrap_or_default();
            let after = draft.templates.get(role).unwrap_or_default();
            if before != after {
                let _ = writeln!(
                    text,
                    "\nCategory {role} template\nReady\n{before}\nProposed\n{after}"
                );
            }
        }
    }
    for lens in &draft.lenses {
        if let Some(before) = ready
            .lenses
            .iter()
            .find(|before| before.name.eq_ignore_ascii_case(&lens.name))
            && before.instructions != lens.instructions
        {
            let _ = writeln!(
                text,
                "\n{} lens instructions\nReady\n{}\nProposed\n{}",
                lens.name, before.instructions, lens.instructions
            );
        }
    }
}

/// One role's share of an attempt: "execution: codex/gpt / high · 3 calls … · provider time 2m 01s".
pub fn role_usage(role: &RoleUsage) -> String {
    format!(
        "{} · {} · provider time {}",
        super::role_model(&role.role, Some((&role.model, role.effort.as_deref()))),
        role.totals.label(),
        limits::elapsed(role.provider_elapsed_ms)
    )
}

/// "Brief v2 · ops (AI claude/haiku)", why it is behind when it is, then its text. A brief
/// ops never wrote is one line saying why.
pub(crate) fn brief_text(brief: &Brief, escape: fn(&str) -> String) -> String {
    let behind = brief.note.as_ref().map(|note| {
        format!(
            "not updated through #{}: {}",
            brief.through_message,
            escape(note)
        )
    });
    let Some(body) = &brief.text else {
        return format!("Brief v{} {}\n", brief.version, behind.unwrap_or_default());
    };
    let mut text = format!(
        "Brief v{} · ops (AI {})\n",
        brief.version,
        escape(&brief.author)
    );
    if let Some(behind) = behind {
        let _ = writeln!(text, "N{}", &behind[1..]);
    }
    for line in body.lines() {
        let _ = writeln!(text, "{}", escape(line));
    }
    text
}

pub fn task(task: &Task, detail: Detail, escape: fn(&str) -> String) -> String {
    let selected = task.definition();
    let state = task.state();
    let total = usage(task);
    let brief = task
        .brief
        .as_ref()
        .map_or_else(String::new, |brief| brief_text(brief, escape));
    let mut text = format!(
        "#{} v{} · {} · {}\n{}\n{brief}Actions: {}\nCurrent {}\nTask usage: {}{}\n",
        task.id,
        task.version,
        state.label(),
        selected.definition.kind.as_str(),
        escape(&selected.definition.title),
        state
            .actions()
            .iter()
            .map(|a| a.label())
            .collect::<Vec<_>>()
            .join(", "),
        revision(selected, escape),
        if total.cost_microusd.is_some() {
            "cost "
        } else {
            ""
        },
        total.cost_label()
    );
    if task.stop_after_completion {
        text.push_str("Stop after completion\n");
    }
    if detail != Detail::Overview {
        let answer = if task.remediated { "yes" } else { "no" };
        let _ = writeln!(text, "Remediated: {answer}");
    }
    if let (Some(origin), Some(attempt)) = (task.origin_task_id, task.origin_attempt_id) {
        text.push_str(&format!(
            "Follow-up from task #{origin}, attempt #{attempt}\n"
        ));
    }
    if let Some(stop) = crate::application::stop::unresolvable(task) {
        let _ = writeln!(
            text,
            "\nExecution stopped\n{}\n{}\n{}",
            stop.reason, stop.unresolved, stop.next
        );
    }
    for (id, title) in &task.follow_ups {
        text.push_str(&format!("Follow-up #{id}: {}\n", escape(title)));
    }
    for other in &task.revisions {
        let shown = revision(other, escape);
        if other.number < selected.number {
            text.push_str(&format!("Earlier {shown}\n"));
        } else if other.number > selected.number && other.lifecycle == "draft" {
            text.push_str(&format!(
                "Newer draft revision {} (needs approval)\n{shown}\n",
                other.number
            ));
        } else if other.number > selected.number {
            text.push_str(&format!("Newer {shown}\n"));
        }
    }
    for (number, attempt) in (1..).zip(&task.attempts) {
        let summary = attempt.summary.as_deref().filter(|_| detail != Detail::Raw);
        let outcome = summary.map_or_else(
            || escape(attempt.outcome.as_deref().unwrap_or("in progress")),
            |sentence| format!("{} (ops summary)", escape(sentence)),
        );
        // The task's own count, then the id that stashes and commits name.
        text.push_str(&format!(
            "Attempt {number} · #{}: {} · revision {} · active {} · waiting {}\n  Outcome: {}\n  Usage: {}\n",
            attempt.id,
            attempt.state,
            attempt.revision,
            limits::elapsed(attempt.active_ms),
            limits::elapsed(attempt.waiting_ms),
            outcome,
            attempt.usage.label()
        ));
        for role in &attempt.role_usage {
            text.push_str(&format!("  {}\n", escape(&role_usage(role))));
        }
        if let Some(pause) = &attempt.resource_pause {
            text.push_str(&format!(
                "  Resource pause: {}. {}\n",
                pause.describe(),
                escape(&pause.offer())
            ));
        }
        if let Some(truncated) = &attempt.truncated_evidence {
            text.push_str(&format!(
                "  {}. {}\n",
                truncated.label(),
                escape(&truncated.note)
            ));
        }
        if detail != Detail::Overview {
            repairs(&mut text, attempt, escape);
            let stored = attempt.report.as_deref().filter(|_| summary.is_none());
            evidence(&mut text, attempt, stored, escape);
        }
    }
    if let Some(reason) = &task.resolution_reason {
        text.push_str(&format!(
            "Resolution: {} · {}\n",
            escape(task.resolved_by.as_deref().unwrap_or("unknown actor")),
            escape(reason)
        ));
    }
    for entry in &task.lifecycle_events {
        text.push_str(&format!(
            "{}: {} · {} · {} · {}\n",
            if entry.action == "closed" {
                "Resolution"
            } else {
                "Reopened"
            },
            entry.outcome.as_deref().unwrap_or("pending"),
            escape(&entry.actor),
            escape(&entry.reason),
            entry.occurred_at_ms
        ));
    }
    for entry in &task.dependency_history {
        text.push_str(&format!(
            "Dependency {}: {}\n",
            entry.kind.trim_start_matches("dependency."),
            escape(&entry.message)
        ));
    }
    text
}

pub(crate) fn repairs(
    text: &mut String,
    attempt: &crate::application::Attempt,
    escape: fn(&str) -> String,
) {
    for repair in &attempt.repair_rounds {
        let _ = writeln!(
            text,
            "  {} · {}",
            repair.heading(),
            escape(&repair.reason())
        );
    }
}

/// What ran each step: the ktask release and, for an AI turn, its prompt template.
fn steps(text: &mut String, a: &crate::application::Attempt, escape: fn(&str) -> String) {
    if !a.steps.is_empty() {
        text.push_str("  Steps:\n");
    }
    for step in &a.steps {
        let name = match (&step.lens, &step.check_name) {
            (Some(lens), _) => format!("{} ({} lens)", step.role, escape(lens)),
            (None, Some(check)) => format!("{} {}", step.role, escape(check)),
            (None, None) => step.role.clone(),
        };
        let _ = write!(
            text,
            "    {name} · {} · ktask {}",
            step.state,
            step.ktask_version.as_deref().unwrap_or("unrecorded")
        );
        if step.role != "check" {
            let _ = write!(
                text,
                " · prompt {}",
                step.prompt_hash.as_deref().unwrap_or("unrecorded")
            );
        }
        text.push('\n');
    }
}

/// An attempt's recorded evidence, indented under its summary.
fn evidence(
    text: &mut String,
    a: &crate::application::Attempt,
    report: Option<&str>,
    escape: fn(&str) -> String,
) {
    if a.output_pruning_records > 0 {
        text.push_str(&format!(
            "  PARTIALLY PRUNED: {} stored output bytes were removed by retention; remaining records are shown.\n",
            a.output_pruning_bytes
        ));
    } else if a.output_pruned {
        text.push_str("  PRUNED: stored output was removed by retention.\n");
    }
    if let Some(report) = report {
        text.push_str(&format!("  Supervisor outcome: {}\n", escape(report)));
    }
    for artifact in &a.artifacts {
        text.push_str(&format!(
            "  Artifact {}: {} · {} · {} bytes · sha256 {} · tree {}{}\n",
            artifact.id,
            escape(&artifact.name),
            artifact.media_type,
            artifact.size_bytes,
            artifact.checksum_sha256.as_deref().unwrap_or("unrecorded"),
            artifact.source_tree.as_deref().unwrap_or("unrecorded"),
            if artifact.pruned { " · PRUNED" } else { "" }
        ));
    }
    steps(text, a, escape);
    if a.steps.iter().any(|step| step.role == "check") {
        text.push_str("  Supervisor check results:\n");
    }
    for step in a.steps.iter().filter(|step| step.role == "check") {
        let counts = step.counts.map_or_else(
            || "test counts unavailable".into(),
            |counts| {
                format!(
                    "{} passed, {} failed, {} ignored",
                    counts.passed, counts.failed, counts.ignored
                )
            },
        );
        text.push_str(&format!(
            "  Check {}: {counts}\n",
            escape(step.check_name.as_deref().unwrap_or("unknown"))
        ));
    }
    if let Some(claim) = &a.worker_claim {
        text.push_str(&format!("  Worker claim (unverified): {}\n", escape(claim)));
    }
    for step in a
        .steps
        .iter()
        .filter(|step| matches!(step.role.as_str(), "review" | "validation"))
    {
        text.push_str(&format!(
            "  {} verdict · {}/{} · {}: {}\n",
            match &step.lens {
                Some(lens) => format!("{} ({} lens)", step.role, escape(lens)),
                None => step.role.clone(),
            },
            step.provider.as_deref().unwrap_or("unknown"),
            step.model.as_deref().unwrap_or("unknown"),
            step.state,
            escape(step.report.as_deref().unwrap_or("No report recorded"))
        ));
    }
    if a.state == "succeeded"
        && a.steps
            .iter()
            .any(|step| step.role == "validation" && step.state == "succeeded")
    {
        text.push_str("  Accepted: validation passed\n");
    }
    for line in &a.logs {
        text.push_str(&format!("  {}\n", escape(line)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{Attempt, Kind, ModelConfig, categories::Scope};

    fn revision_with(number: i64, lifecycle: &str, title: &str) -> Revision {
        Revision {
            number,
            lifecycle: lifecycle.into(),
            actor: Some("Human: owner".into()),
            category: None,
            lenses: Vec::new(),
            preparation: None,
            reversal: None,
            definition: Definition {
                title: title.into(),
                goal: format!("{title} goal"),
                kind: Kind::Ai,
                category: None,
                lenses: None,
                criteria: vec!["First".into(), "Second".into()],
                models: std::array::from_fn(|i| {
                    (i != 3).then(|| ModelConfig {
                        provider: "codex".into(),
                        model: format!("m{i}"),
                        effort: (i == 0).then(|| "high".into()),
                    })
                }),
                attempt_limit: Some(3),
                timeout_ms: Some(123_000),
                stage_timeout_ms: None,
                check_runs: 1,
            },
        }
    }

    fn sample() -> Task {
        Task {
            id: 7,
            discussion: Default::default(),
            version: 4,
            lifecycle: "open".into(),
            status: "failed".into(),
            order_key: "a".into(),
            stop_after_completion: false,
            remediated: false,
            origin_task_id: Some(2),
            origin_attempt_id: Some(5),
            follow_ups: vec![(9, "Later\twork".into())],
            resolution_reason: None,
            resolved_by: None,
            lifecycle_events: Vec::new(),
            dependency_history: Vec::new(),
            ops_summaries: Vec::new(),
            causes: Vec::new(),
            revisions: vec![
                revision_with(1, "retired", "First take"),
                revision_with(2, "ready", "Current take"),
                revision_with(3, "draft", "Proposed take"),
            ],
            attempts: vec![Attempt {
                id: 11,
                revision: 2,
                state: "failed".into(),
                outcome: Some("Checks failed".into()),
                failure_category: Some("check".into()),
                active_ms: 61_000,
                waiting_ms: 0,
                owner: Default::default(),
                usage: UsageTotals::default(),
                role_usage: Vec::new(),
                wait_reason: None,
                resume_at_ms: None,
                session: None,
                logs: vec!["log line".into()],
                output_pruned: true,
                output_pruning_bytes: 0,
                output_pruning_records: 0,
                cost_microusd: None,
                report: Some("Supervisor said".into()),
                repair: None,
                repair_rounds: Vec::new(),
                direction_calls: Vec::new(),
                observer_handoff: None,
                observer_blocker: None,
                worker_claim: None,
                summary: None,
                steps: Vec::new(),
                workflow: None,
                lens_reviews: Vec::new(),
                artifacts: Vec::new(),
                resource_pause: None,
                truncated_evidence: None,
            }],
            owner: Default::default(),
            attempts_used: 1,
            counted_from: 0,
            closed_at_ms: None,
            brief: None,
            escalation: None,
        }
    }

    #[test]
    fn current_attempt_number_follows_the_coding_budget() {
        let mut task = sample();
        let number = |task: &Task| {
            crate::projection::project_task(task)
                .unwrap()
                .attempt_number
        };
        assert_eq!(number(&task), 1);

        // An infrastructure failure leaves the same coding attempt available.
        let mut environment = task.attempts[0].clone();
        environment.id += 1;
        environment.failure_category = Some("environment".into());
        task.attempts.push(environment.clone());
        assert_eq!(number(&task), 2);
        environment.id += 1;
        task.attempts.push(environment.clone());
        assert_eq!(number(&task), 2);

        // Retry resets the stored budget while retaining the earlier attempts.
        task.status = "running".into();
        task.counted_from = 3;
        task.attempts_used = 0;
        environment.id += 1;
        environment.state = "running".into();
        environment.failure_category = None;
        task.attempts.push(environment);
        assert_eq!(number(&task), 1);

        task.attempts.last_mut().unwrap().state = "succeeded".into();
        task.status = "succeeded".into();
        task.attempts_used = 1;
        assert_eq!(number(&task), 1);
    }

    #[test]
    fn revision_lists_approval_criteria_roles_and_limits() {
        assert_eq!(
            revision(&revision_with(2, "ready", "Take"), str::to_owned),
            "Revision 2 · Take\nApproval: ready · Human: owner\nGoal: Take goal\nAcceptance: 1: First; 2: Second\nexecution: codex/m0 / high\nAttempt limit: 3 · Task limit: 2 min 3 s · Stage limit: Off"
        );
    }

    #[test]
    fn task_details_show_only_the_executor_model_for_every_revision() {
        let text = task(&sample(), Detail::Full, str::to_owned);
        for title in ["First take", "Current take", "Proposed take"] {
            assert!(text.contains(title), "{text}");
        }
        assert_eq!(
            text.matches("execution: codex/m0 / high").count(),
            3,
            "{text}"
        );
        for role in ["review", "validation", "remediation"] {
            assert!(!text.contains(&format!("{role}: ")), "{role} in {text}");
        }
        // Per-task oversight settings stay out of the draft-against-ready comparison too.
        let ready = revision_with(1, "ready", "Take");
        let mut draft = revision_with(2, "draft", "Take");
        draft.definition.models[1].as_mut().unwrap().model = "other".into();
        draft.definition.models[0].as_mut().unwrap().model = "executor".into();
        let decision = revision_decision(&draft, Some(&ready));
        assert!(
            decision.contains("Execution: codex/m0 / high → codex/executor / high"),
            "{decision}"
        );
        for role in ["Review", "Validation", "Remediation"] {
            assert!(!decision.contains(&format!("{role}: ")), "{decision}");
        }
    }

    #[test]
    fn revision_decision_shows_changed_pins_across_name_casing() {
        let mut ready = revision_with(1, "ready", "Original");
        let mut category = Category::for_kind(Kind::Ai).unwrap();
        category.templates.execution = "Use the ready template".into();
        ready.category = Some(category.clone());
        let lens = Lens {
            name: "security".into(),
            description: String::new(),
            instructions: "Use the ready lens instructions".into(),
            scope: Scope::BuiltIn,
        };
        ready.lenses = vec![lens.clone()];

        let mut draft = revision_with(2, "draft", "Proposal");
        draft.definition.kind = Kind::Docs;
        category.name = "Code".into();
        category.scope = Scope::Project;
        category.templates.execution = "Use the proposed template".into();
        draft.category = Some(category);
        draft.lenses = vec![
            Lens {
                name: "Security".into(),
                instructions: "Use the proposed lens instructions".into(),
                scope: Scope::Project,
                ..lens.clone()
            },
            Lens {
                name: "maintainability".into(),
                ..lens
            },
        ];

        let preview = revision_decision(&draft, Some(&ready));
        for expected in [
            "Kind: ai → docs",
            "Work category: code (built-in, checks apply) → Code (project, checks apply)",
            "Review lenses: security (built-in) → Security (project), maintainability (built-in)",
            "Category execution template\nReady\nUse the ready template\nProposed\nUse the proposed template",
            "Security lens instructions\nReady\nUse the ready lens instructions\nProposed\nUse the proposed lens instructions",
        ] {
            assert!(
                preview.contains(expected),
                "Missing {expected:?} in {preview:?}"
            );
        }
    }

    #[test]
    fn overview_places_each_revision_once_and_full_adds_attempt_evidence() {
        let task = sample();
        let overview = super::task(&task, Detail::Overview, str::to_owned);
        assert!(overview.starts_with("#7 v4 · Failed · ai\nCurrent take\nActions: "));
        assert!(overview.contains("\nCurrent Revision 2 · Current take\n"));
        assert_eq!(
            overview.matches("Earlier Revision 1 · First take").count(),
            1
        );
        assert_eq!(
            overview
                .matches("Newer draft revision 3 (needs approval)\nRevision 3 · Proposed take")
                .count(),
            1
        );
        assert!(!overview.contains("Newer Revision"));
        assert!(
            overview.contains("Follow-up from task #2, attempt #5\nFollow-up #9: Later\twork\n")
        );
        assert!(overview.contains(
            "Attempt 1 · #11: failed · revision 2 · active 1m 01s · waiting 0s\n  Outcome: Checks failed\n  Usage: 0 calls"
        ));
        assert!(!overview.contains("PRUNED") && !overview.contains("log line"));
        let full = super::task(&task, Detail::Full, |s| s.escape_default().to_string());
        assert!(full.contains("Follow-up #9: Later\\twork\n"));
        assert!(full.contains("  PRUNED: stored output was removed by retention.\n"));
        assert!(full.contains("  Supervisor outcome: Supervisor said\n  log line\n"));
    }
}

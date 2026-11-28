//! One bounded, independent opinion when the normal remediator leaves a queue blocked.
use super::{
    Workspace, diagnosis,
    observer::{NETWORK_RECHECK_MS, recovery_network_error},
    process::capture_readonly_while,
    provider::{Access, Provider, Stream},
    provider_invocation, registration,
};
use crate::{
    application::{
        Service, Task, VersionedTask, now_ms,
        session::{ExecutionSession, ObserverAssessment},
    },
    instance::Paths,
    scratch::Scratch,
    storage::{Error, Result},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub(super) fn reconsider(
    service: &mut Service,
    paths: &Paths,
    intent: &ExecutionSession,
    task: &Task,
    evidence: &str,
    repair_available: bool,
    stop: &AtomicBool,
) -> Result<()> {
    let Some(model) = remediation_model(task) else {
        return Ok(());
    };
    let provider = Provider::of(model)?;
    let Some(claim) = registration::claim(paths, service.project_id)? else {
        return Ok(());
    };
    let workspace = Workspace::acquire(&service.project_root()?)?;
    let tools = service.resolve_tools(paths);
    let tree = workspace.fingerprint(&paths.cache.join("workers"))?;
    let fingerprint = tools
        .as_ref()
        .map_or("unavailable", |tools| tools.fingerprint.as_str());
    let key = format!(
        "{:x}",
        Sha256::digest(
            serde_json::json!([
                task.id,
                task.definition().number,
                &tree,
                fingerprint,
                evidence
            ])
            .to_string()
        )
    );
    let target = VersionedTask {
        id: task.id,
        version: task.version,
    };
    if !service.should_assess_observer_evidence(intent.generation, target, &key)? {
        return Ok(());
    }
    let result = diagnose(
        service,
        paths,
        task,
        &workspace,
        &tree,
        evidence,
        repair_available,
        provider,
        intent.generation,
        stop,
    );
    if !stop.load(Ordering::Relaxed) {
        record(
            service,
            task,
            intent.generation,
            target,
            key,
            repair_available,
            result,
        )?;
    }
    service.pause_settled()?;
    drop(workspace);
    drop(claim);
    Ok(())
}

enum ResultOfTurn {
    Decision(diagnosis::Judgment),
    Deferred(i64),
}

fn record(
    service: &mut Service,
    task: &Task,
    generation: i64,
    target: VersionedTask,
    key: String,
    repair_available: bool,
    result: Result<ResultOfTurn>,
) -> Result<()> {
    let (report, plan, key, retry_at_ms) = match result {
        Ok(ResultOfTurn::Decision(diagnosis::Judgment::Repair { reason, plan }))
            if service.observer_repair_was_tried(task.id, task.definition().number, &plan)? =>
        {
            (
                format!(
                    "Instance observer proposed a remedy already tried on this revision: {reason}"
                ),
                None,
                key,
                None,
            )
        }
        Ok(ResultOfTurn::Decision(diagnosis::Judgment::Repair { reason, plan }))
            if repair_available =>
        {
            (
                format!("Instance observer approves an in-scope recovery: {reason}\n{plan}"),
                Some(format!(
                    "Instance observer repair: {reason}\n{plan}\nPreserve configuration, authority, existing work and the task's original goal. The supervisor owns checks and delivery."
                )),
                key,
                None,
            )
        }
        Ok(ResultOfTurn::Decision(decision)) => (
            format!(
                "Instance observer assessed the unresolved stop: {}",
                decision.reason()
            ),
            None,
            key,
            None,
        ),
        Ok(ResultOfTurn::Deferred(at)) => (
            "Instance observer is waiting for the remediation provider to recover".into(),
            None,
            format!("deferred:{key}"),
            Some(at),
        ),
        Err(error) if recovery_network_error(&error.to_string()) => (
            "Instance observer is waiting for the remediation provider to recover".into(),
            None,
            format!("deferred:{key}"),
            Some(now_ms() + NETWORK_RECHECK_MS),
        ),
        Err(error) => (
            format!("Instance observer assessment unavailable: {error}"),
            None,
            format!("unavailable:{key}"),
            None,
        ),
    };
    service.record_observer_diagnosis(
        generation,
        target,
        ObserverAssessment {
            report: &report,
            plan: plan.as_deref(),
            revision: task.definition().number,
            key: &key,
            retry_at_ms,
        },
    )
}

fn remediation_model(task: &Task) -> Option<&crate::application::ModelConfig> {
    crate::application::ROLES
        .iter()
        .position(|role| *role == "remediation")
        .and_then(|index| task.definition().definition.models[index].as_ref())
}

#[allow(clippy::too_many_arguments)]
fn diagnose(
    service: &mut Service,
    paths: &Paths,
    task: &Task,
    workspace: &Workspace,
    tree: &str,
    evidence: &str,
    repair_available: bool,
    provider: Provider,
    generation: i64,
    stop: &AtomicBool,
) -> Result<ResultOfTurn> {
    let model = remediation_model(task).expect("observer model");
    let packet = Scratch::new(&paths.state.join("review-packets"))?;
    let packet_index = match task.attempts.last() {
        Some(attempt) => service.review_bundle(
            attempt.id,
            &paths.state,
            packet.path(),
            tree,
            evidence,
            false,
        )?,
        None => "The runner stopped before starting an attempt.".into(),
    };
    let definition = &task.definition().definition;
    let decisions = service.failure_decisions(task.id)?;
    let prompt = format!(
        "You are the instance observer providing a second opinion after normal remediation stopped. You are read-only. Inspect the prior repair and evidence independently. Do not run commands or tests. Decide whether a concrete new workspace repair can achieve the original task under its existing authorization. Never repeat a previously tried operation on unchanged evidence. Never change owner decisions, system settings, credentials, permissions, explicit limits, or deliver directly. Wait for genuinely external setup or a consequential owner decision only after feasible recovery is ruled out. Repair is available within the current limits: {repair_available}. If a repair is available, return a specific plan an execution worker can verify. Otherwise escalate with the evidence and reason.\n\nTask #{}: {}\nGoal: {}\nCriteria: {:?}\nStop evidence: {evidence}\n{decisions}\n{packet_index}",
        task.id, definition.title, definition.goal, definition.criteria
    );
    let launch = provider.launch(
        model,
        None,
        Access::ReadOnly,
        false,
        &diagnosis::schema(repair_available, false),
        prompt,
    );
    let mut invocation = provider_invocation(
        provider,
        launch,
        Access::ReadOnly,
        &workspace.root,
        paths,
        paths.cache.join("workers"),
        workspace.worker_lock.clone(),
    )?;
    invocation.scratch_limits = Some(service.project_scratch_limits()?);
    if let Ok(tools) = service.resolve_tools(paths)
        && let Some(sandbox) = invocation.sandbox.as_mut()
    {
        for path in tools.installations {
            sandbox.protect(&path)?;
        }
    }
    let bounded = definition
        .stage_timeout_ms
        .and_then(|ms| u64::try_from(ms).ok())
        .map_or(Duration::from_secs(45), Duration::from_millis)
        .min(Duration::from_secs(45));
    let mut next_check = Instant::now();
    let (status, stdout, stderr) =
        capture_readonly_while(&paths.executable, &invocation, bounded, || {
            if stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            if Instant::now() < next_check {
                return Ok(true);
            }
            next_check = Instant::now() + Duration::from_millis(250);
            Ok(service.execution_session()?.is_some_and(|session| {
                session.generation == generation && session.observer_enabled
            }))
        })?;
    let mut stream = Stream::new(provider);
    let parsed = stream.feed(&stdout);
    if stream.rate_limited {
        let next = stream
            .reset_at_ms
            .unwrap_or_else(|| now_ms() + NETWORK_RECHECK_MS);
        return Ok(ResultOfTurn::Deferred(next.max(now_ms() + 30_000)));
    }
    if status != 0 || !stream.completed || stream.failed {
        let diagnostic = String::from_utf8_lossy(&stderr);
        if recovery_network_error(&diagnostic)
            || recovery_network_error(&String::from_utf8_lossy(&stdout))
        {
            return Ok(ResultOfTurn::Deferred(now_ms() + NETWORK_RECHECK_MS));
        }
        let summary: String = diagnostic.chars().take(500).collect();
        return Err(Error::Conflict(format!(
            "Remediation provider did not complete: {summary}"
        )));
    }
    parsed?;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        judgment: diagnosis::Judgment,
    }
    let reply = serde_json::from_str::<Reply>(stream.last_message.as_deref().unwrap_or(""))
        .map_err(|_| {
            Error::Conflict("Remediation provider returned no valid observer decision".into())
        })?;
    match &reply.judgment {
        diagnosis::Judgment::Repair { plan, .. } if plan.trim().is_empty() => {
            return Err(Error::Conflict(
                "Observer returned an empty repair plan".into(),
            ));
        }
        _ if reply.judgment.reason().is_empty() => {
            return Err(Error::Conflict(
                "Observer returned an empty decision reason".into(),
            ));
        }
        _ => {}
    }
    Ok(ResultOfTurn::Decision(reply.judgment))
}

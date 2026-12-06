use super::Workspace;
use crate::{
    application::{Definition, Service, VersionedTask, require},
    runner::agent::ModelOverrides,
    storage::{Error, Result},
};

/// Applies the remediator's model changes. A task owns only its executor: the other roles
/// use the project defaults, so a revision never changes them.
pub fn apply_role_models(definition: &mut Definition, changes: &ModelOverrides) -> Result<()> {
    for (role, model) in changes.effective() {
        if role != crate::application::ROLES[0] {
            return Err(Error::Conflict(format!(
                "The {role} model uses the project default and cannot be revised"
            )));
        }
        model.validate_for_role(role)?;
        definition.models[0] = Some(model.clone());
    }
    Ok(())
}

pub(super) fn preserve(
    service: &mut Service,
    workspace: &Workspace,
    target: VersionedTask,
) -> Result<()> {
    let task = service
        .current_task()?
        .ok_or_else(|| Error::Conflict("Current task disappeared".into()))?;
    require(
        task.id == target.id && task.version == target.version,
        "Current task changed while its failure was being judged",
    )?;
    require(
        matches!(task.status.as_str(), "failed" | "ready" | "cancelled"),
        "Only failed current can be remediated",
    )?;
    if workspace.clean()? {
        return Ok(());
    }
    let base = service
        .attempt_base(task.id)?
        .ok_or_else(|| Error::Conflict("Cannot identify the unfinished work's baseline".into()))?;
    let attempt = task
        .attempts
        .last()
        .ok_or_else(|| Error::Conflict("No attempt owns the unfinished work".into()))?;
    let head = workspace.preserve(task.id, attempt.id, &base)?;
    if head != base {
        service.record_preserved_commit(task.id, attempt.id, &head)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::{Kind, ModelConfig};

    #[test]
    fn revised_models_reject_empty_effort_and_allow_judge_reuse() {
        let model = |name: &str, effort: &str| ModelConfig {
            provider: "codex".into(),
            model: name.into(),
            effort: Some(effort.into()),
        };
        let mut definition = Definition {
            title: "Task".into(),
            goal: "Goal".into(),
            kind: Kind::Ai,
            category: None,
            lenses: None,
            criteria: vec!["Check".into()],
            models: [
                Some(model("execution", "high")),
                Some(model("review", "high")),
                Some(model("validation", "high")),
                Some(model("remediation", "high")),
            ],
            attempt_limit: Some(3),
            timeout_ms: None,
            stage_timeout_ms: None,
            check_runs: 1,
        };
        let mut changes = std::collections::BTreeMap::new();
        changes.insert("execution".into(), Some(model("execution", "")));
        let mut changes = ModelOverrides(Some(changes));
        assert!(
            apply_role_models(&mut definition, &changes)
                .unwrap_err()
                .to_string()
                .contains("execution effort must be nonempty")
        );
        changes
            .0
            .as_mut()
            .unwrap()
            .insert("execution".into(), Some(model("execution", "low")));
        apply_role_models(&mut definition, &changes).unwrap();
        assert_eq!(definition.models[0], Some(model("execution", "low")));
    }

    #[test]
    fn null_execution_override_preserves_the_existing_models() {
        let model = |name: &str| ModelConfig {
            provider: "codex".into(),
            model: name.into(),
            effort: None,
        };
        let mut definition = Definition {
            title: "Task".into(),
            goal: "Goal".into(),
            kind: Kind::Ai,
            category: None,
            lenses: None,
            criteria: vec!["Proof".into()],
            models: [
                Some(model("worker")),
                Some(model("review")),
                Some(model("validation")),
                Some(model("remediation")),
            ],
            attempt_limit: Some(3),
            timeout_ms: None,
            stage_timeout_ms: None,
            check_runs: 1,
        };
        let original = definition.models.clone();
        let changes = ModelOverrides(Some(std::collections::BTreeMap::from([(
            "execution".into(),
            Some(model("strong-worker")),
        )])));
        apply_role_models(&mut definition, &changes).unwrap();
        assert_eq!(
            definition.models[0].as_ref().unwrap().model,
            "strong-worker"
        );
        assert_eq!(definition.models[1..], original[1..]);
        apply_role_models(&mut definition, &ModelOverrides(None)).unwrap();
        assert_eq!(
            definition.models[0].as_ref().unwrap().model,
            "strong-worker"
        );
    }

    #[test]
    fn oversight_roles_are_never_revised_per_task() {
        let model = ModelConfig {
            provider: "codex".into(),
            model: "strong".into(),
            effort: None,
        };
        let mut definition = Definition {
            title: "Task".into(),
            goal: "Goal".into(),
            kind: Kind::Ai,
            category: None,
            lenses: None,
            criteria: vec!["Proof".into()],
            models: std::array::from_fn(|_| None),
            attempt_limit: Some(3),
            timeout_ms: None,
            stage_timeout_ms: None,
            check_runs: 1,
        };
        for role in ["review", "validation", "remediation"] {
            let changes = ModelOverrides(Some(std::collections::BTreeMap::from([(
                role.into(),
                Some(model.clone()),
            )])));
            let error = apply_role_models(&mut definition, &changes).unwrap_err();
            assert!(error.to_string().contains("project default"), "{error}");
        }
        assert!(definition.models.iter().all(Option::is_none));
    }
}

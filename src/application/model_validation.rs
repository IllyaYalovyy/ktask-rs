//! Structural model validation only: ktask never judges a model's fitness or existence.
//! Any nonempty model string for a supported provider is the owner's choice and reaches the
//! provider CLI unchanged; the provider reports names it does not accept when it runs.
use super::*;

/// Provider is codex, claude or opencode; provider and model are nonempty; an explicit
/// effort uses a spelling the provider accepts.
pub(super) fn check_model(role: &str, model: &ModelConfig) -> Result<()> {
    model.validate_for_role(role)?;
    if let Some(effort) = &model.effort {
        let accepted = ModelConfig::accepted_efforts(&model.provider).unwrap_or_default();
        require(
            accepted.contains(&effort.as_str()),
            &format!(
                "{role} effort {effort:?} is invalid\naccepted values: {}\nModel {}/{}",
                accepted.join(", "),
                model.provider,
                model.model,
            ),
        )?;
    }
    Ok(())
}

impl Service {
    pub fn validate_model(&self, role: &str, model: &ModelConfig) -> Result<()> {
        check_model(role, model)
    }

    pub(super) fn validate_executor(&self, definition: &Definition) -> Result<()> {
        definition
            .executor
            .as_ref()
            .map_or(Ok(()), |model| self.validate_model("execution", model))
    }

    pub(crate) fn configured_run_models(
        &self,
        definition: &Definition,
    ) -> Result<[ModelConfig; 4]> {
        let [execution, review, validation, remediation] = self.run_models(definition)?;
        let configured = |role, model: Option<ModelConfig>| {
            let model = model.ok_or_else(|| missing_run_model(role))?;
            self.validate_model(role, &model)?;
            Ok::<_, Error>(model)
        };
        Ok([
            configured("execution", execution)?,
            configured("review", review)?,
            configured("validation", validation)?,
            configured("remediation", remediation)?,
        ])
    }
}

pub(crate) fn missing_run_model(role: &str) -> Error {
    let supported = crate::runner::provider::SUPPORTED;
    Error::Conflict(if role == "execution" {
        format!("Configure the {role} model in Models ({supported})")
    } else {
        format!("Configure the default {role} model in Configuration ({supported})")
    })
}

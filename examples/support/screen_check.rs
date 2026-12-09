//! Environment settings shared by both entry points to the golden-screen gate.

use super::gate::{self, Verification};
use std::{
    collections::BTreeSet,
    env,
    path::{Path, PathBuf},
};

pub(super) struct ScreenCheck {
    pub(super) reports: PathBuf,
    pub(super) base: String,
}

impl ScreenCheck {
    pub(super) fn from_env() -> Self {
        Self {
            reports: env::var_os("KTASK_ARTIFACT_DIR")
                .map_or_else(|| PathBuf::from("target"), PathBuf::from),
            base: env::var("KTASK_BASE_COMMIT").unwrap_or_else(|_| "HEAD".into()),
        }
    }

    pub(super) fn verify(
        &self,
        project: &Path,
        recording: &Path,
        ignored: &BTreeSet<String>,
    ) -> Result<Verification, String> {
        gate::check(project, recording, &self.reports, &self.base, ignored)
    }
}

//! The project-to-ktask check result protocol and its durable evidence.
use super::CheckCounts;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;

const MARKER: &str = "KTASK_CHECK_RESULT";
const VERSION: u64 = 1;
const REVIEW_INSTRUCTIONS: &str = "Review instructions: ";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    version: Option<u64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    check: Option<String>,
    pub name: String,
    pub status: Status,
    pub passed: Option<i64>,
    pub failed: Option<i64>,
    pub skipped: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

impl Suite {
    fn review_instruction_lines(&self) -> impl Iterator<Item = &str> {
        self.diagnostics
            .iter()
            .filter(|_| self.version == Some(VERSION))
            .filter_map(|line| line.strip_prefix(REVIEW_INSTRUCTIONS))
    }

    fn valid_review_instructions(&self) -> bool {
        let mut instructions = self.review_instruction_lines();
        instructions
            .next()
            .is_none_or(|first| !first.trim().is_empty() && instructions.next().is_none())
    }

    pub(crate) fn review_artifact(&self) -> Option<&str> {
        let name = self.evidence.as_deref()?.strip_prefix("artifact:")?;
        // The archive accepts regular files directly in KTASK_ARTIFACT_DIR.
        let path = std::path::Path::new(name);
        (path.file_name().and_then(|file| file.to_str()) == Some(name)).then_some(name)
    }
}

fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Failed,
    Crashed,
    Incomplete,
    Unknown,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Crashed => "crashed",
            Self::Incomplete => "incomplete",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Report {
    /// A check identity is present only for the versioned protocol.
    pub check: Option<String>,
    /// The version in use. A legacy report is version 0. An exit-only check has no version.
    pub version: Option<u64>,
    pub complete: bool,
    pub suites: Vec<Suite>,
    pub errors: Vec<String>,
    /// Supervisor metadata. Review evidence may compare the verified tree with this commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review_base: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Record {
    Completion(Completion),
    Suite(Suite),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    version: u64,
    check: String,
    suites: Vec<String>,
}

impl Report {
    pub(crate) fn parse(check: &str, required: bool, stdout: &str, stderr: &str) -> Self {
        let mut report = Self {
            check: None,
            version: None,
            complete: false,
            suites: Vec::new(),
            errors: Vec::new(),
            review_base: None,
        };
        let mut completion = None;
        let lines = stdout
            .lines()
            .enumerate()
            .map(|(index, line)| ("stdout", index, line))
            .chain(
                stderr
                    .lines()
                    .enumerate()
                    .map(|(index, line)| ("stderr", index, line)),
            );
        for (stream, index, line) in lines {
            if stream == "stderr"
                && (required || report.version == Some(VERSION) || completion.is_some())
            {
                break;
            }
            let Some(payload) = line.strip_prefix(MARKER) else {
                continue;
            };
            let payload = match payload.strip_prefix(' ') {
                Some(payload) => payload,
                None if payload.is_empty() || payload.starts_with(char::is_whitespace) => "",
                None => continue,
            };
            let result = if completion.is_some() {
                Err("record follows the completion record".into())
            } else {
                match serde_json::from_str::<Record>(payload) {
                    Ok(Record::Suite(suite)) if stream == "stdout" || suite.version.is_none() => {
                        report.add_suite(check, suite)
                    }
                    Ok(Record::Completion(record)) if stream == "stdout" => {
                        let result =
                            report.identity(check, Some(record.version), Some(&record.check));
                        completion = Some(record.suites);
                        result
                    }
                    Ok(_) => Err("versioned result records belong on stdout".into()),
                    Err(_) => Err("invalid result record".into()),
                }
            };
            if let Err(error) = result {
                report
                    .errors
                    .push(format!("Report {stream} line {}: {error}", index + 1));
            }
        }
        if report.version == Some(VERSION) {
            match completion {
                Some(names) => {
                    let expected: BTreeSet<_> = names.iter().map(String::as_str).collect();
                    let actual: BTreeSet<_> = report
                        .suites
                        .iter()
                        .map(|suite| suite.name.as_str())
                        .collect();
                    if expected.is_empty()
                        || expected.len() != names.len()
                        || actual.len() != report.suites.len()
                        || expected != actual
                    {
                        report.errors.push("Completion must list every reported suite exactly once, with at least one suite".into());
                    }
                }
                None => report.errors.push("Missing check completion record".into()),
            }
        } else if required && report.errors.is_empty() {
            report
                .errors
                .push("Required version 1 check report is missing".into());
        }
        report.complete = report.version.is_some()
            && report.errors.is_empty()
            && report
                .suites
                .iter()
                .all(|suite| matches!(suite.status, Status::Passed | Status::Failed));
        if report.complete && report.totals().is_err() {
            report
                .errors
                .push("Reported suite counts exceed the supported total".into());
            report.complete = false;
        }
        report
    }

    fn identity(
        &mut self,
        check: &str,
        version: Option<u64>,
        claimed: Option<&str>,
    ) -> Result<(), String> {
        let format = match (version, claimed) {
            (None, None) => 0,
            (Some(VERSION), Some(name)) if name == check => VERSION,
            (Some(VERSION), Some(_)) => {
                return Err("check identity does not match KTASK_CHECK_NAME".into());
            }
            (Some(VERSION), None) | (None, Some(_)) => {
                return Err("version and check identity are both required for version 1".into());
            }
            (Some(version), _) => return Err(format!("unsupported report version {version}")),
        };
        if self.version.is_some_and(|previous| previous != format) {
            return Err("legacy and version 1 records cannot be mixed".into());
        }
        self.version = Some(format);
        if format == VERSION {
            self.check.get_or_insert_with(|| check.to_owned());
        }
        Ok(())
    }

    fn add_suite(&mut self, check: &str, suite: Suite) -> Result<(), String> {
        self.identity(check, suite.version, suite.check.as_deref())?;
        if suite.name.trim().is_empty() {
            return Err("suite name is empty".into());
        }
        if !suite.valid_review_instructions() {
            return Err(
                "a suite needs exactly one nonempty review instruction when it opts in".into(),
            );
        }
        let counts = [suite.passed, suite.failed, suite.skipped];
        if counts.iter().flatten().any(|count| *count < 0)
            || (suite.version.is_some()
                && counts.iter().any(Option::is_some)
                && counts.iter().any(Option::is_none))
        {
            return Err("invalid suite counts".into());
        }
        self.suites.push(suite);
        Ok(())
    }

    fn totals(&self) -> Result<Option<CheckCounts>, ()> {
        let (mut total_passed, mut total_failed, mut total_ignored) = (0_i128, 0_i128, 0_i128);
        for suite in &self.suites {
            let (Some(passed), Some(failed), Some(skipped)) =
                (suite.passed, suite.failed, suite.skipped)
            else {
                return Ok(None);
            };
            total_passed += i128::from(passed);
            total_failed += i128::from(failed);
            total_ignored += i128::from(skipped);
        }
        Ok(Some(CheckCounts {
            passed: total_passed.try_into().map_err(|_| ())?,
            failed: total_failed.try_into().map_err(|_| ())?,
            ignored: total_ignored.try_into().map_err(|_| ())?,
        }))
    }

    pub(crate) fn counts(&self) -> Option<CheckCounts> {
        if self.complete {
            self.totals().ok().flatten()
        } else {
            None
        }
    }

    pub(crate) fn blocks(&self) -> bool {
        !self.errors.is_empty()
            || self.suites.iter().any(|suite| {
                suite.status != Status::Passed || suite.failed.is_some_and(|count| count > 0)
            })
    }

    pub(crate) fn bind_review_base(&mut self, base: &str) {
        if self.review_suites().next().is_some() {
            self.review_base = Some(base.to_owned());
        }
    }

    pub(crate) fn matches_review_base(&self, base: &str) -> bool {
        self.review_suites().next().is_none() || self.review_base.as_deref() == Some(base)
    }

    pub(crate) fn review_suites(&self) -> impl Iterator<Item = (&Suite, &str)> {
        self.suites
            .iter()
            .filter_map(|suite| Some((suite, suite.review_instruction_lines().next()?)))
    }

    pub(crate) fn decode(text: String) -> rusqlite::Result<Self> {
        serde_json::from_str(&text).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                text.len(),
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })
    }

    /// Details after the headline and any detail lines already displayed with it.
    pub(crate) fn details_after<'a>(
        &'a self,
        check: &str,
        shown: &'a str,
    ) -> impl Iterator<Item = String> + 'a {
        // A configured check name can itself span lines. Find the headline's end after it.
        let mut offset = 0;
        if check.contains('\n') {
            let prefix = format!("Check {check}");
            if shown.starts_with(&prefix) {
                offset = prefix.len();
            }
        }
        let mut shown_lines = shown[offset..].lines();
        let headline = shown_lines.next().map(|line| &shown[..offset + line.len()]);
        let error_shown = self
            .errors
            .first()
            .is_some_and(|error| headline == Some(format!("Check {check}: {error}").as_str()));
        self.errors
            .iter()
            .skip(usize::from(error_shown))
            .cloned()
            .chain(self.suites.iter().flat_map(|suite| {
                std::iter::once(format!(
                    "Suite {} · {}",
                    suite.name.escape_debug(),
                    suite.status.label()
                ))
                .chain(
                    suite
                        .diagnostics
                        .iter()
                        .map(|line| line.escape_debug().to_string()),
                )
                .chain(
                    suite
                        .evidence
                        .iter()
                        .map(|reference| format!("Evidence: {}", reference.escape_debug())),
                )
            }))
            .skip_while(move |detail| shown_lines.next() == Some(detail.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUITE: &str = r#"KTASK_CHECK_RESULT {"version":1,"check":"verify","name":"unit","status":"passed","passed":5,"failed":0,"skipped":1,"evidence":"transcript"}"#;
    const END: &str = r#"KTASK_CHECK_RESULT {"version":1,"check":"verify","suites":["unit"]}"#;

    #[test]
    fn details_skip_the_error_in_the_check_headline_and_any_shown_details() {
        let report = Report::parse("verify", true, SUITE, "");
        let shown = "Check verify: Missing check completion record\nSuite unit · passed";
        assert_eq!(
            report.details_after("verify", shown).collect::<Vec<_>>(),
            ["Evidence: transcript"]
        );
    }

    #[test]
    fn details_keep_the_error_if_an_unrelated_headline_displays_the_same_text() {
        let report = Report::parse("verify", true, SUITE, "");
        let shown = "Missing check completion record";
        assert_eq!(
            report.details_after("verify", shown).collect::<Vec<_>>(),
            [
                "Missing check completion record",
                "Suite unit · passed",
                "Evidence: transcript",
            ]
        );
    }

    #[test]
    fn details_skip_shown_suite_lines_even_without_errors() {
        let report = Report::parse("verify", true, &format!("{SUITE}\n{END}"), "");
        let shown = "Check verify failed (exit 1)\nSuite unit · passed\nEvidence: transcript";
        assert_eq!(report.details_after("verify", shown).next(), None);
    }

    #[test]
    fn details_recognize_a_headline_with_a_multiline_check_name() {
        let check = "verify\nproject";
        let report = Report::parse(check, true, "", "");
        let shown = "Check verify\nproject: Required version 1 check report is missing";
        assert_eq!(report.details_after(check, shown).next(), None);
    }

    #[test]
    fn versioned_completion_guards_coverage_and_check_identity() {
        let valid = format!("{SUITE}\n{END}");
        let report = Report::parse("verify", true, &valid, "");
        assert!(report.complete && !report.blocks(), "{report:?}");
        assert_eq!(report.counts().unwrap().ignored, 1);

        for text in [
            "".to_owned(),
            SUITE.to_owned(),
            END.to_owned(),
            format!("{valid}\n{END}"),
            format!("{SUITE}\n{SUITE}\n{END}"),
            valid.replace(r#""unit"]"#, r#""unit","missing"]"#),
            valid.replace(r#""unit"]"#, r#""unit","unit"]"#),
            valid.replace(r#""version":1"#, r#""version":2"#),
            valid.replace(r#""version":1"#, r#""version":null"#),
            valid.replace(r#""check":"verify""#, r#""check":"other""#),
            valid.replace(r#","skipped":1"#, ""),
            valid.replace(r#""passed":5"#, r#""passed":-5"#),
            valid.replace(r#""status":"passed""#, r#""status":"incomplete""#),
            valid.replace(
                r#""evidence":"transcript""#,
                r#""diagnostics":["Review instructions: "]"#,
            ),
            valid.replace(
                r#""evidence":"transcript""#,
                r#""diagnostics":["Review instructions: one","Review instructions: two"]"#,
            ),
            format!("{valid}\nKTASK_CHECK_RESULT {{"),
        ] {
            let report = Report::parse("verify", true, &text, "");
            assert!(
                report.blocks() && !report.complete && report.counts().is_none(),
                "{text} → {report:?}"
            );
        }

        let overflow = format!(
            "{SUITE}\n{}\n{}",
            SUITE
                .replace("unit", "integration")
                .replace("5,", "9223372036854775807,"),
            END.replace(r#""unit"]"#, r#""unit","integration"]"#)
        );
        let report = Report::parse("verify", true, &overflow, "");
        assert!(report.blocks() && report.counts().is_none(), "{report:?}");
    }

    #[test]
    fn uncounted_suite_suppresses_totals_even_after_large_counts() {
        let large = SUITE
            .replace("unit", "large")
            .replace("5,", "9223372036854775807,");
        let uncounted = r#"KTASK_CHECK_RESULT {"version":1,"check":"verify","name":"uncounted","status":"passed"}"#;
        let end = END.replace(r#""unit"]"#, r#""unit","large","uncounted"]"#);
        for suites in [[SUITE, &large, uncounted], [uncounted, SUITE, &large]] {
            let text = format!("{}\n{end}", suites.join("\n"));
            let report = Report::parse("verify", true, &text, "");
            assert!(report.complete && !report.blocks(), "{report:?}");
            assert!(report.counts().is_none());
        }
    }

    #[test]
    fn legacy_statuses_still_apply_and_plain_logs_have_no_authority() {
        let old = r#"KTASK_CHECK_RESULT {"name":"legacy","status":"passed","passed":2,"failed":0,"evidence":"legacy text"}"#;
        let report = Report::parse("verify", false, old, "");
        assert!(!report.blocks() && report.complete && report.counts().is_none());
        assert!(Report::parse("verify", true, old, "").blocks());
        let old_failure = old.replace(r#""status":"passed""#, r#""status":"failed""#);
        assert!(Report::parse("verify", false, old, &old_failure).blocks());
        let versioned = format!("{SUITE}\n{END}");
        assert!(!Report::parse("verify", false, &versioned, &old_failure).blocks());
        for status in ["failed", "crashed", "incomplete", "unknown"] {
            assert!(
                Report::parse(
                    "verify",
                    false,
                    &old.replace(r#""status":"passed""#, &format!(r#""status":"{status}""#)),
                    "",
                )
                .blocks()
            );
        }
        let plain =
            "Ran 100 tests in 1s\nFAILED\n[minecraft/GameTestServer]: Game test server crashed";
        let report = Report::parse("verify", false, plain, "");
        assert!(!report.blocks() && report.counts().is_none());
        assert!(Report::parse("verify", false, "KTASK_CHECK_RESULT {bad}", "").blocks());
    }
}

use std::cmp::Ordering;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum VersionBound {
    #[default]
    Minimum,
    Exact,
    Maximum,
}

impl FromSql for VersionBound {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "minimum" => Ok(Self::Minimum),
            "exact" => Ok(Self::Exact),
            "maximum" => Ok(Self::Maximum),
            other => Err(FromSqlError::Other(
                format!("Unknown version bound {other}").into(),
            )),
        }
    }
}

impl VersionBound {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Minimum => "minimum",
            Self::Exact => "exact",
            Self::Maximum => "maximum",
        }
    }

    pub(crate) fn symbol(self) -> &'static str {
        match self {
            Self::Minimum => "≥",
            Self::Exact => "=",
            Self::Maximum => "≤",
        }
    }

    pub(super) fn observe(self, required: &str, output: &str) -> String {
        let tokens = output.split_whitespace().map(|token| {
            token.trim_matches(|c| matches!(c, '(' | ')' | '[' | ']' | ',' | ':' | '"'))
        });
        let required_version = Version::parse(required);
        let found = tokens.clone().find_map(Version::parse_observed);
        let met = match (required_version, found) {
            (Some(required), Some(found)) => Some(match self {
                Self::Minimum => found.compare(&required) != Ordering::Less,
                Self::Exact => found.token == required.token,
                Self::Maximum => found.compare(&required) != Ordering::Greater,
            }),
            (None, _) if tokens.into_iter().any(|token| token == required) => Some(true),
            _ => None,
        };
        match met {
            Some(true) => format!("OK: {output}"),
            Some(false) => format!(
                "VERSION MISMATCH: expected {}{required}; observed {output}",
                self.symbol()
            ),
            None => format!(
                "VERSION UNKNOWN: cannot verify {}{required}; observed {output}",
                self.symbol()
            ),
        }
    }
}

struct Version<'a> {
    token: &'a str,
    core: &'a str,
    pre: Option<&'a str>,
}

impl<'a> Version<'a> {
    fn parse_observed(text: &'a str) -> Option<Self> {
        Self::parse(text).or_else(|| {
            let (name, version) = text.split_once('-')?;
            if !name.starts_with(|c: char| c.is_ascii_alphabetic())
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return None;
            }
            Self::parse(version)
        })
    }

    fn parse(text: &'a str) -> Option<Self> {
        let token = text
            .strip_prefix('v')
            .or_else(|| text.strip_prefix("go"))
            .unwrap_or(text);
        let (base, build) = token
            .split_once('+')
            .map_or((token, None), |(base, build)| (base, Some(build)));
        let (core, pre) = base
            .split_once('-')
            .map_or((base, None), |(core, pre)| (core, Some(pre)));
        let valid_suffix = |suffix: &str| {
            suffix.split('.').all(|part| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        };
        (core.split('.').all(is_numeric)
            && pre.is_none_or(valid_suffix)
            && build.is_none_or(valid_suffix))
        .then_some(Self { token, core, pre })
    }

    fn compare(&self, other: &Self) -> Ordering {
        let (left, right) = (self.core.split('.'), other.core.split('.'));
        let len = left.clone().count().max(right.clone().count());
        let core = left
            .chain(std::iter::repeat("0"))
            .zip(right.chain(std::iter::repeat("0")))
            .take(len)
            .map(|(a, b)| compare_numbers(a, b))
            .find(|order| *order != Ordering::Equal)
            .unwrap_or(Ordering::Equal);
        core.then_with(|| match (self.pre, other.pre) {
            (Some(a), Some(b)) => {
                let (left, right) = (a.split('.'), b.split('.'));
                let length_order = left.clone().count().cmp(&right.clone().count());
                left.zip(right)
                    .map(|(a, b)| compare_identifiers(a, b))
                    .find(|order| *order != Ordering::Equal)
                    .unwrap_or(length_order)
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
    }
}

fn is_numeric(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn compare_numbers(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn compare_identifiers(a: &str, b: &str) -> Ordering {
    match (is_numeric(a), is_numeric(b)) {
        (true, true) => compare_numbers(a, b),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

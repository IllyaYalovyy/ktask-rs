//! Prompts are rendered from files. `Rendered` can only be built here, and an agent accepts
//! nothing else, so no instruction to a model can hide in the code.
use crate::files::{Project, default_text, hash};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;

pub type Vars = BTreeMap<&'static str, String>;

/// A prompt ready to be sent, with the identity of the text it was made from.
#[derive(Clone, Debug)]
pub struct Rendered {
    name: String,
    text: String,
    hash: String,
    source: String,
}

impl Rendered {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    /// Identifies the prompt and every part it includes, but not the values filled in.
    pub fn hash(&self) -> &str {
        &self.hash
    }
    pub fn source(&self) -> &str {
        &self.source
    }
}

pub fn render(project: &Project, name: &str, vars: &Vars) -> Result<Rendered> {
    let source = expand(&|part| project.read(&format!("prompts/{part}.md")), name, 0)?;
    let text = fill(&source, vars).with_context(|| format!("prompts/{name}.md"))?;
    Ok(Rendered {
        name: name.into(),
        text,
        hash: hash(&source),
        source,
    })
}

/// Replaces `{{include part}}` by that file.
fn expand(read: &dyn Fn(&str) -> Result<String>, name: &str, depth: usize) -> Result<String> {
    if depth > 4 {
        bail!("prompts/{name}.md is included too deeply.");
    }
    let text = read(name)?;
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find("{{include ") {
        let end = start
            + rest[start..]
                .find("}}")
                .context("{{include is not closed")?;
        out.push_str(&rest[..start]);
        out.push_str(expand(read, rest[start + 10..end].trim(), depth + 1)?.trim_end());
        rest = &rest[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Fills `{{name}}` and keeps `{{#if name}}…{{/if}}` only when that value is not empty. Values
/// are data: braces inside them are never read as template code.
fn fill(source: &str, vars: &Vars) -> Result<String> {
    let mut out = String::new();
    let mut rest = source;
    let mut open: Vec<bool> = Vec::new();
    while let Some(start) = rest.find("{{") {
        let end = start + rest[start..].find("}}").context("{{ is not closed")?;
        let shown = open.iter().all(|on| *on);
        if shown {
            out.push_str(&rest[..start]);
        }
        let tag = rest[start + 2..end].trim();
        let value = |name: &str| {
            vars.get(name)
                .with_context(|| format!("{{{{{name}}}}} is not available in this prompt"))
        };
        let mut block = true;
        if let Some(name) = tag.strip_prefix("#if ") {
            open.push(!value(name.trim())?.trim().is_empty());
        } else if tag == "/if" {
            open.pop().context("{{/if}} without {{#if}}")?;
        } else {
            block = false;
            let value = value(tag)?;
            if shown {
                out.push_str(value.trim_end());
            }
        }
        rest = &rest[end + 2..];
        // A block tag on a line of its own leaves no empty line behind.
        if block && (out.is_empty() || out.ends_with('\n')) {
            rest = rest.strip_prefix('\n').unwrap_or(rest);
        }
    }
    if !open.is_empty() {
        bail!("{{{{#if}}}} is not closed");
    }
    out.push_str(rest);
    Ok(out)
}

fn tags(source: &str) -> Vec<String> {
    source
        .split("{{")
        .skip(1)
        .filter_map(|part| part.split_once("}}"))
        .map(|(tag, _)| tag.trim().trim_start_matches("#if ").trim().to_owned())
        .filter(|tag| tag != "/if" && !tag.starts_with("include "))
        .collect()
}

/// Values that the default prompts no longer use, each with the one that replaced it. They are
/// still filled in wherever their replacement is, so that a prompt the owner edited before keeps
/// what it had and can be saved again.
const FORMER: [(&str, &str); 7] = [
    ("discussion", "discussion_thread"),
    ("discussion_asked", "discussion_thread"),
    ("discussion_since", "discussion_thread"),
    ("discussion_summary", "discussion_context"),
    ("owner_messages", "owner_thread"),
    ("owner_asked", "owner_thread"),
    ("owner_messages_since", "owner_thread"),
];

/// An edited prompt may use the values its default uses; any other would fail during a task.
pub fn check(file: &str, text: &str) -> Result<()> {
    let name = file
        .strip_prefix("prompts/")
        .and_then(|n| n.strip_suffix(".md"))
        .context("A prompt is a .md file in prompts/.")?;
    let default = |part: &str| default_text(&format!("prompts/{part}.md"));
    let edited = expand(
        &|part| {
            if part == name {
                Ok(text.into())
            } else {
                default(part)
            }
        },
        name,
        0,
    )?;
    if default(name).is_ok() && !name.starts_with("part-") {
        let mut known = tags(&expand(&default, name, 0)?);
        let former = FORMER
            .iter()
            .filter(|(_, now)| known.iter().any(|k| k == now));
        let former: Vec<String> = former.map(|(value, _)| value.to_string()).collect();
        known.extend(former);
        if let Some(tag) = tags(&edited).iter().find(|tag| !known.contains(tag)) {
            bail!(
                "{{{{{tag}}}}} is not available in {file}. Available: {}",
                variables(name)?.join(", ")
            );
        }
    }
    let vars: Vars = all_names().into_iter().map(|n| (n, "x".into())).collect();
    fill(&edited, &vars)?;
    Ok(())
}

/// The values a prompt can use, for the owner editing it.
pub fn variables(name: &str) -> Result<Vec<String>> {
    let read = |part: &str| default_text(&format!("prompts/{part}.md"));
    let mut names = tags(&expand(&read, name, 0)?);
    names.sort();
    names.dedup();
    Ok(names)
}

fn all_names() -> Vec<&'static str> {
    vec![
        "answer",
        "approvals",
        "ask_command",
        "asked",
        "attempts",
        "base",
        "checks",
        "claim",
        "command",
        "commit",
        "demo_dir",
        "design",
        "diffstat",
        "disk",
        "disk_limit",
        "discussed",
        "discussion",
        "discussion_asked",
        "discussion_context",
        "discussion_thread",
        "discussion_since",
        "discussion_summary",
        "earlier",
        "full_check",
        "guidance",
        "history",
        "incoming",
        "lead_notes",
        "leftovers",
        "limits",
        "limits_all",
        "memory",
        "message",
        "messages",
        "minutes",
        "note",
        "other_projects",
        "other_projects_tasks",
        "output",
        "owner_asked",
        "owner_thread",
        "owner_messages",
        "owner_messages_since",
        "problem",
        "problems",
        "processes",
        "protected",
        "question",
        "queue",
        "quiet",
        "rejected",
        "rejected_all",
        "rejections",
        "repair_limit",
        "review",
        "reviewed",
        "round",
        "sentence",
        "settled",
        "state",
        "suggested",
        "suggestions",
        "summary",
        "task",
        "task_id",
        "title",
        "topic",
        "waiting",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&'static str, &str)]) -> Vars {
        pairs.iter().map(|(k, v)| (*k, v.to_string())).collect()
    }

    #[test]
    fn values_are_data_and_empty_blocks_leave_nothing() {
        let source = "A {{x}}\n{{#if y}}\nhidden {{x}}\n{{/if}}\nB\n";
        let text = fill(source, &vars(&[("x", "{{y}}"), ("y", "")])).unwrap();
        assert_eq!(text, "A {{y}}\nB\n");
        let text = fill(source, &vars(&[("x", "1"), ("y", "on")])).unwrap();
        assert_eq!(text, "A 1\nhidden 1\nB\n");
    }

    #[test]
    fn every_default_prompt_is_valid() {
        for name in crate::files::default_names("prompts") {
            check(&name, &default_text(&name).unwrap()).unwrap();
        }
    }

    #[test]
    fn an_edit_that_uses_a_value_of_an_earlier_default_can_still_be_saved() {
        check("prompts/developer-implement.md", "{{owner_messages}}").unwrap();
        check("prompts/lead-reply.md", "{{discussion}} {{owner_messages}}").unwrap();
        assert!(check("prompts/operator-tidy.md", "{{owner_messages}}").is_err());
    }

    #[test]
    fn an_edit_that_uses_an_unknown_value_is_refused() {
        let error = check("prompts/review-task.md", "Look at {{question}}").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("not available in prompts/review-task.md")
        );
        assert!(check("prompts/review.md", "{{#if task}} open").is_err());
    }
}

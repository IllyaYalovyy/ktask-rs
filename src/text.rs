//! How tasks, times and lists are written, for people and for prompts alike.
use crate::db::{Message, Task};
use anyhow::{Result, bail};
use time::{OffsetDateTime, UtcOffset};

fn local(at: i64) -> OffsetDateTime {
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    OffsetDateTime::from_unix_timestamp(at)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
        .to_offset(offset)
}

/// The day and the time, always both: a column of them reads as one table.
pub fn when(at: i64) -> String {
    let t = local(at);
    let month = t.month().to_string();
    format!(
        "{} {:>2} {:02}:{:02}",
        &month[..3],
        t.day(),
        t.hour(),
        t.minute()
    )
}

/// A count as a person reads it: 950, 84k, 1.7M.
pub fn amount(count: i64) -> String {
    match count {
        ..1_000 => count.to_string(),
        1_000..1_000_000 => format!("{}k", count / 1_000),
        _ => format!("{:.1}M", count as f64 / 1e6),
    }
}

/// A sentence that ends as one.
pub fn ended(sentence: &str) -> String {
    match sentence.ends_with(['.', '!', '?']) {
        true => sentence.to_owned(),
        false => format!("{sentence}."),
    }
}

/// Space on a disk, as people say it.
pub fn bytes(count: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut value = count as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 && unit > 0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

pub fn duration(seconds: i64) -> String {
    match seconds.max(0) {
        s @ 0..60 => format!("{s}s"),
        s @ 60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}

const SECTIONS: [(&str, &str); 9] = [
    ("Title", "One line: what the task delivers."),
    ("Goal", "The outcome, and why it matters."),
    ("In scope", "Optional."),
    ("Out of scope", "Optional."),
    (
        "Details",
        "Optional: steps to reproduce, background, examples.",
    ),
    (
        "Acceptance criteria",
        "Optional: behaviour or tests that are required.",
    ),
    (
        "Needs",
        "Optional: tasks that must be done first, such as #12, #15.",
    ),
    ("Complexity", "S, M, L or XL."),
    ("Workflow", "The name of a workflow."),
];

/// The task as a document the owner edits. Empty sections carry a hint.
pub fn to_document(task: &Task) -> String {
    let needs: Vec<String> = task.needs.iter().map(|id| format!("#{id}")).collect();
    let values = [
        task.title.clone(),
        task.goal.clone(),
        task.in_scope.clone(),
        task.out_scope.clone(),
        task.details.clone(),
        task.criteria.clone(),
        needs.join(", "),
        task.complexity.clone(),
        task.workflow.clone(),
    ];
    let mut out = String::new();
    for ((name, hint), value) in SECTIONS.iter().zip(values) {
        out.push_str(&format!("# {name}\n"));
        if value.is_empty() {
            out.push_str(&format!("<!-- {hint} -->\n\n"));
        } else {
            out.push_str(&format!("{}\n\n", value.trim()));
        }
    }
    out
}

/// Reads an edited document back into `task`. Sections that are missing stay as they were.
pub fn from_document(text: &str, task: &mut Task) -> Result<()> {
    let mut current: Option<usize> = None;
    let mut values: Vec<Option<String>> = vec![None; SECTIONS.len()];
    for line in text.lines() {
        let heading = line.strip_prefix("# ").and_then(|name| {
            SECTIONS
                .iter()
                .position(|(section, _)| section.eq_ignore_ascii_case(name.trim()))
        });
        if let Some(index) = heading {
            values[index] = Some(String::new());
            current = Some(index);
        } else if let Some(value) = current.and_then(|index| values[index].as_mut())
            && !(line.starts_with("<!--") && line.trim_end().ends_with("-->"))
        {
            value.push_str(line);
            value.push('\n');
        }
    }
    let mut take = |index: usize| values[index].take().map(|v| v.trim().to_owned());
    let fields = [
        &mut task.title,
        &mut task.goal,
        &mut task.in_scope,
        &mut task.out_scope,
        &mut task.details,
        &mut task.criteria,
    ];
    for (index, field) in fields.into_iter().enumerate() {
        if let Some(value) = take(index) {
            *field = value;
        }
    }
    if let Some(needs) = take(6) {
        task.needs = needs
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .map(str::parse)
            .collect::<Result<_, _>>()?;
    }
    if let Some(complexity) = take(7) {
        task.complexity = complexity.to_uppercase();
    }
    if let Some(workflow) = take(8) {
        task.workflow = workflow;
    }
    task.title = task.title.replace('\n', " ");
    if task.title.is_empty() {
        bail!("The task needs a title.");
    }
    if !matches!(task.complexity.as_str(), "S" | "M" | "L" | "XL") {
        bail!("Complexity is S, M, L or XL, not {:?}.", task.complexity);
    }
    Ok(())
}

/// The known limits a delivered task left, as a Markdown list, or nothing.
pub fn limits(task: &Task) -> String {
    let lines: Vec<String> = task.limits.lines().map(|l| format!("- {l}")).collect();
    lines.join("\n")
}

/// What a task asks for, as Markdown without empty sections.
pub fn brief(task: &Task) -> String {
    let kind = match (task.source_task, task.fault, task.edge_case) {
        (Some(from), true, true) => format!(
            "A rare case in the result of #{from}, which ordinary use does not reach. Only you can approve it."
        ),
        (Some(from), false, true) => format!(
            "A rare case found during #{from}, which ordinary use does not reach. It was there before. Only you can approve it."
        ),
        (Some(from), true, false) => format!("A fault in the result of #{from}."),
        (Some(from), false, false) => {
            format!("Found during #{from}. It was there before, or it is an improvement.")
        }
        (None, ..) => String::new(),
    };
    let parts = [
        ("Kind", &kind),
        ("Goal", &task.goal),
        ("Why", &task.why),
        ("Who runs into it", &task.who),
        ("If it is skipped", &task.if_skipped),
        ("Lead's advice", &task.advice),
        ("In scope", &task.in_scope),
        ("Out of scope", &task.out_scope),
        ("Acceptance criteria", &task.criteria),
        (
            if task.source == "lead" {
                "For the developer"
            } else {
                "Details"
            },
            &task.details,
        ),
    ];
    parts
        .iter()
        .filter(|(_, text)| !text.trim().is_empty())
        .map(|(name, text)| format!("**{name}**\n{}", text.trim()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn message_header(message: &Message) -> String {
    format!("[{} · {}]", message.author, when(message.created))
}

pub fn conversation(messages: &[Message]) -> String {
    messages
        .iter()
        .map(|m| format!("{}\n{}", message_header(m), m.body))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The operator quotes a message with its unique id, even when several messages share a date.
pub fn quote_header(message: &Message) -> String {
    format!(
        "[{} · {} · #{}]",
        message.author,
        when(message.created),
        message.id
    )
}

pub fn summary_conversation(messages: &[Message]) -> String {
    messages
        .iter()
        .map(|m| format!("{}\n{}", quote_header(m), m.body))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Locate a saved quote in its original topic. Older summaries have only a dated header;
/// use those quotes only when the message can be identified unambiguously.
pub fn quote_message<'a>(
    line: &str,
    messages: impl Iterator<Item = &'a Message>,
) -> Option<&'a Message> {
    let (header, quote) = line.split_once("] ")?;
    if quote.trim().is_empty() {
        return None;
    }
    let id = header
        .rsplit_once(" · #")
        .and_then(|(_, id)| id.parse::<i64>().ok());
    let mut matching = messages.filter(|m| {
        m.author == "owner"
            && m.body.contains(quote)
            && match id {
                Some(id) => m.id == id && header.starts_with("[owner · "),
                None => message_header(m).strip_suffix(']') == Some(header),
            }
    });
    let first = matching.next()?;
    matching.next().is_none().then_some(first)
}

/// The last part of a log, cut at a line.
pub fn tail(text: &str, lines: usize, bytes: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    let mut kept = all[all.len().saturating_sub(lines)..].join("\n");
    if kept.len() > bytes {
        let start = kept.ceil_char_boundary(kept.len() - bytes);
        kept = kept[start..]
            .split_once('\n')
            .map_or("", |(_, rest)| rest)
            .to_owned();
    }
    kept
}

pub fn or_none(text: String) -> String {
    if text.trim().is_empty() {
        "None.".into()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_document_survives_a_round_trip() {
        let task = Task {
            title: "Show which archive failed".into(),
            goal: "Two files can have the same name.\n\nTell them apart.".into(),
            needs: vec![3, 14],
            complexity: "M".into(),
            workflow: "end-to-end".into(),
            ..Task::default()
        };
        let mut read = Task::default();
        from_document(&to_document(&task), &mut read).unwrap();
        assert_eq!(read, task);
    }

    #[test]
    fn a_document_without_a_title_is_refused() {
        let text = to_document(&Task {
            complexity: "M".into(),
            ..Task::default()
        });
        assert!(from_document(&text, &mut Task::default()).is_err());
    }
}

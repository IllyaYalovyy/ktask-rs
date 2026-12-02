//! Small excerpts of captured output for diagnosis.
use std::borrow::Cow;

/// The line without terminal colour codes or trailing whitespace.
pub(super) fn plain(line: &str) -> Cow<'_, str> {
    let line = line.trim_end();
    if !line.contains('\x1b') {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c) {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out.trim_end().to_owned())
}

/// Keep a bounded, format-independent tail. The full transcript is recorded separately.
pub(super) fn tail(transcript: &str) -> Vec<String> {
    transcript
        .lines()
        .rev()
        .filter(|line| !line.starts_with("KTASK_CHECK_RESULT "))
        .take(15)
        .map(|line| {
            let line = plain(line);
            line.char_indices()
                .nth(300)
                .map_or_else(|| line.to_string(), |(end, _)| format!("{}…", &line[..end]))
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

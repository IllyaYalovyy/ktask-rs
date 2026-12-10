//! Test synchronisation of the terminal UI.
//!
//! A test that drives the real binary in a pseudo-terminal cannot tell from outside when the
//! UI has handled its input and read what other processes stored: it can only guess from how
//! long the screen stays quiet. With [`VARIABLE`] set, the UI takes no step on a timer, and a
//! bracketed paste that starts with [`REQUEST`] is a request and no input. The UI has by
//! then handled everything sent before it. It reads now everything it otherwise reads on a
//! timer, waits for the inspections it runs itself, draws, and answers with
//! [`acknowledgement`]. The frame before the answer is exactly what the input so far and the
//! stored state lead to.
//!
//! Time passes only as far as a request says. A step is one simulated step of `--demo`; for
//! a stored project it makes every periodic recheck due.
//!
//! The variable changes nothing a run stores or decides, so every instance honours it.

/// Set by a test that synchronises with the UI.
pub(crate) const VARIABLE: &str = "KTASK_TEST_SYNC";
/// Starts a request: `REQUEST`, an id the answer repeats, the steps to take, and whether to
/// wait for the UI's own inspections (`wait`) or leave them running (`leave`).
const REQUEST: &str = "\u{1f}ktask-sync ";

pub(crate) struct Request {
    pub id: String,
    pub time: Time,
    /// This request can be answered before a workspace has loaded.
    pub loading: bool,
}

/// How far a request lets time pass.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Time {
    pub steps: u32,
    /// Whether the answer waits for the inspections this process runs in the background.
    /// A test that holds one of them back leaves them running.
    pub inspected: bool,
}

pub(crate) fn enabled() -> bool {
    std::env::var_os(VARIABLE).is_some()
}

/// The request a pasted text is, if it is one.
pub(crate) fn request(paste: &str) -> Option<Request> {
    let mut words = paste.strip_prefix(REQUEST)?.split(' ');
    let id = words.next()?.to_owned();
    let steps = words.next()?.parse().ok()?;
    let (inspected, loading) = match words.next()? {
        "wait" => (true, false),
        "leave" => (false, false),
        "loading" => (false, true),
        _ => return None,
    };
    words.next().is_none().then_some(Request {
        id,
        time: Time { steps, inspected },
        loading,
    })
}

/// An operating system command no terminal shows, sent after the frame it stands for, with
/// the size that frame was drawn at.
pub(crate) fn acknowledgement(id: &str, (columns, rows): (u16, u16)) -> String {
    format!("\x1b]7770;{id};{columns};{rows}\x07")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_request_is_one() {
        let request = request("\u{1f}ktask-sync 17 2 wait").expect("request");
        assert_eq!(request.id, "17");
        assert_eq!(
            request.time,
            Time {
                steps: 2,
                inspected: true
            }
        );
        assert!(
            !super::request("\u{1f}ktask-sync 17 0 leave")
                .expect("request")
                .time
                .inspected
        );
        for input in [
            "ktask-sync 17 2 wait",
            "\u{1f}ktask-sync 17 2",
            "\u{1f}ktask-sync 17 two wait",
            "\u{1f}ktask-sync 17 2 soon",
            "\u{1f}ktask-sync 17 2 wait 3",
            "pasted text",
        ] {
            assert!(super::request(input).is_none(), "{input:?}");
        }
        assert_eq!(acknowledgement("17", (80, 24)), "\x1b]7770;17;80;24\x07");
    }
}

//! Which screen a wait may return, and so which one a test may record.
use crate::support::{self, Terminal, golden::Input};
use std::sync::mpsc;

#[test]
fn the_pty_reader_publishes_the_screen_at_each_answer_when_one_spans_reads() {
    let mut parser = vt100::Parser::new(24, 80, 0);
    let (send, answers) = mpsc::channel();
    let mut pending = Vec::new();
    for bytes in [
        b"first\x1b".as_slice(),
        b"]7770;4;8",
        b"0;24\x07 second\x1b]7770;5;80;24\x07 unanswered",
    ] {
        pending.extend_from_slice(bytes);
        support::parse_frames(&mut parser, &mut pending, &send);
    }
    let answered: Vec<_> = answers.try_iter().map(support::Answer::parts).collect();
    assert_eq!(
        answered,
        [
            (4, (80, 24), "first".to_owned()),
            (5, (80, 24), "first second".to_owned())
        ]
    );
    assert!(pending.is_empty());
    assert_eq!(parser.screen().contents(), "first second unanswered");
}

#[test]
#[should_panic(expected = "screen \"LOOKED AT\" was only looked at")]
fn a_screen_no_wait_settled_cannot_be_recorded() {
    let terminal = Terminal::open(70, 22).unwrap();
    let seen = support::eventually("a drawn screen", || {
        let screen = terminal.current_screen();
        Ok(screen.contains("Current").then_some(screen))
    })
    .unwrap();
    support::record("LOOKED AT", false, &seen);
}

#[test]
fn an_intermediate_input_observation_cannot_be_recorded() -> support::Result {
    let mut terminal = Terminal::open(100, 28)?;
    terminal.screen("opened", |s| s.contains("Current"))?;
    terminal.send("2")?;
    terminal.observe("queue opened", |s| s.contains("execution order"))?;
    let frame = terminal.current_screen();
    assert!(frame.contains("execution order"));
    assert!(
        support::accepted("QUEUE TRANSITION", Input::Keyboard, &frame)
            .is_err_and(|refusal| refusal.contains("never settled by a wait"))
    );
    terminal.send("\x03")?;
    terminal.finish()
}

#[test]
fn a_keyboard_label_after_mouse_input_is_refused() -> support::Result {
    let mut terminal = Terminal::open(100, 28)?;
    let opened = terminal.screen("opened", |s| s.contains("Current"))?;
    // Before any click, either path may name the frame.
    support::accepted("OPENED", Input::Keyboard, &opened)?;
    support::accepted("OPENED", Input::Mouse, &opened)?;
    terminal.click("2 Queue")?;
    let clicked = terminal.screen("queue", |s| s.contains("execution order"))?;
    support::accepted("CLICKED", Input::Mouse, &clicked)?;
    let refusal = support::accepted("CLICKED", Input::Keyboard, &clicked);
    assert!(
        refusal.as_ref().is_err_and(
            |why| why.starts_with("screen \"CLICKED\" is labelled keyboard after mouse input")
        ),
        "{refusal:?}"
    );
    terminal.send("\x03")?;
    terminal.finish()
}

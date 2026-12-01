//! Exercise the real terminal's project maintenance settings.
use crate::support::{self, Result, Terminal};

const DEV: &str = env!("CARGO_BIN_EXE_ktask-dev");
const COMMAND: &str = "make cache-maintenance";

fn screen(t: &Terminal, mouse: bool, label: &str) -> Result<String> {
    let rendered = t.screen(label, |s| s.contains(label))?;
    support::record(label, mouse, &rendered);
    Ok(rendered)
}

#[test]
fn build_cache_flows_work_from_keyboard_and_mouse() -> Result {
    for (width, height) in [(100, 32), (140, 45)] {
        for mouse in [false, true] {
            let sandbox = support::sandbox()?;
            let root = sandbox.path().join("project");
            std::fs::create_dir(&root)?;
            support::empty_repository(&root)?;
            let mut t = Terminal::open_project(DEV, sandbox.path(), &root, width, height)?;
            let go = |t: &mut Terminal, key: &str, label: &str| -> Result {
                if mouse {
                    t.click_action(label)
                } else {
                    t.send(key)
                }
            };
            screen(&t, mouse, "No current task")?;
            go(&mut t, "4", "4 Config")?;
            screen(&t, mouse, "Storage: task output")?;
            go(&mut t, "b", "b Build cache")?;
            let off = screen(&t, mouse, "Maintenance: Off")?;
            assert!(
                off.contains("Project project") && off.contains("Project command"),
                "{off}"
            );
            if mouse {
                t.click("Project command")?;
            }
            t.send(COMMAND)?;
            go(&mut t, "\x13", "Apply")?;
            let enabling = screen(&t, mouse, "Enable build cache maintenance?")?;
            assert!(
                enabling.contains("Project project") && enabling.contains(COMMAND),
                "{enabling}"
            );
            go(&mut t, "\x13", "Confirm")?;
            screen(&t, mouse, "Build cache maintenance enabled")?;

            go(&mut t, "b", "b Build cache")?;
            let on = screen(&t, mouse, "Maintenance: On")?;
            assert!(on.contains(COMMAND));

            if mouse {
                t.click(COMMAND)?;
            }
            t.send("\x01")?;
            go(&mut t, "\x13", "Apply")?;
            let disabling = screen(&t, mouse, "Disable build cache maintenance?")?;
            assert!(
                disabling.contains("Project project") && disabling.contains(COMMAND),
                "{disabling}"
            );
            go(&mut t, "\x1b", "Cancel")?;
            let cancelled = t.screen("Disable cancelled", |s| {
                !s.contains("Disable build cache maintenance?")
            })?;
            support::record("Disable cancelled", mouse, &cancelled);
            go(&mut t, "b", "b Build cache")?;
            assert!(screen(&t, mouse, "Maintenance: On")?.contains(COMMAND));
            if mouse {
                t.click(COMMAND)?;
            }
            t.send("\x01")?;
            go(&mut t, "\x13", "Apply")?;
            screen(&t, mouse, "Disable build cache maintenance?")?;
            go(&mut t, "\x13", "Confirm")?;
            screen(&t, mouse, "Build cache maintenance disabled")?;
            go(&mut t, "b", "b Build cache")?;
            assert!(!screen(&t, mouse, "Maintenance: Off")?.contains(COMMAND));
            go(&mut t, "\x1b", "Cancel")?;
            t.screen("Build cache form closed", |s| {
                !s.contains("Maintenance: Off")
            })?;
            t.send("q")?;
            t.finish()?;
        }
    }
    Ok(())
}

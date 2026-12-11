//! One terminal for every project of an instance: the Projects screen, switching between
//! projects, starting outside a project, and `ktask projects`.
use crate::support::{self, Result, Terminal};
use ktask_rs_mk3::{
    application::{Definition, Kind, ModelConfig, Service, VersionedTask, overview},
    storage::Database,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const DEV: &str = env!("CARGO_BIN_EXE_ktask-dev");

fn definition(title: &str) -> Definition {
    Definition {
        title: title.into(),
        goal: "Show this project among the others".into(),
        criteria: vec!["Listed on Projects".into()],
        kind: Kind::Ai,
        category: None,
        lenses: None,
        models: std::array::from_fn(|_| None),
        attempt_limit: Some(3),
        timeout_ms: Some(600_000),
        stage_timeout_ms: None,
        check_runs: 1,
    }
}

fn state(root: &Path) -> PathBuf {
    root.join("state/ktask-dev")
}

fn project(root: &Path, name: &str) -> Result<Service> {
    let folder = root.join(name);
    fs::create_dir_all(&folder)?;
    Ok(Service::open(
        Database::open_in(&state(root))?,
        &folder,
        None,
    )?)
}

/// The list row of project `name`, without the details pane beside it.
fn row<'a>(screen: &'a str, name: &str) -> &'a str {
    screen
        .lines()
        .filter_map(|line| line.split("││").next())
        .find(|row| row.starts_with('│') && row.contains(name))
        .unwrap_or("")
}

#[test]
fn projects_reuses_inspections_across_refreshes_with_fifteen_pending_projects() -> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    for index in 0..15 {
        let name = format!("project-{index:02}");
        project(root, &name)?.create(&[definition("Pending work")], None, true)?;
        support::empty_repository(&root.join(name))?;
    }
    let mut last = project(root, "project-14")?;
    fs::create_dir(root.join("bin"))?;
    support::write_executable(
        &root.join("bin/git"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/git-calls"
case "$*" in
  *'/project-14 config --get user.name')
    for stage in first second; do
      if [ ! -f "$HOME/held-$stage" ]; then
        touch "$HOME/held-$stage"
        while [ ! -f "$HOME/release-$stage" ]; do
          kill -0 "$PPID" 2>/dev/null || exit 1
          sleep 0.02
        done
        break
      fi
    done
    ;;
esac
exec /usr/bin/git "$@"
"#,
    )?;

    let mut t = Terminal::open_project(DEV, root, &root.join("project-00"), 120, 36)?;
    // Git holds an inspection back below, and the list must stay usable meanwhile.
    t.leave_inspections_running(true);
    t.observe("project-00 opens and the first inspection starts", |s| {
        s.starts_with(" project-00 : ")
    })?;
    support::eventually("the first inspection is waiting in Git", || {
        Ok(root.join("held-first").exists().then_some(()))
    })?;
    t.send("0")?;
    t.screen("Projects remains usable with Git still running", |s| {
        s.contains("Projects · 15 registered") && row(s, "project-14").contains("Queued")
    })?;
    last.set_check("build", "true", 1000)?;
    last.create(&[definition("Second task")], None, true)?;
    t.screen("the list refreshes while the old inspection is held", |s| {
        row(s, "project-14").contains("2 queued")
    })?;
    fs::write(root.join("release-first"), "")?;
    // The list takes up the released inspection and starts the one of the changed setup.
    t.until("inspection of the changed setup started", || {
        Ok(root.join("held-second").exists().then_some(()))
    })?;
    t.screen("the old check result is superseded", |s| {
        s.contains("14 need you") && row(s, "project-14").contains("Queued")
    })?;
    fs::write(root.join("release-second"), "")?;
    t.leave_inspections_running(false);
    t.screen("all readiness results are available", |s| {
        s.contains("15 need you") && row(s, "project-14").contains("Missing execution model")
    })?;

    let counts = || -> Result<[usize; 14]> {
        let calls = fs::read_to_string(root.join("git-calls"))?;
        // The open project has its own inspection when the store changes.
        Ok(std::array::from_fn(|index| {
            let project = format!("/project-{:02} ", index + 1);
            calls.lines().filter(|line| line.contains(&project)).count()
        }))
    };
    let initial = counts()?;
    assert!(initial.iter().all(|&count| count > 0), "{initial:?}");
    for queued in 3..=5 {
        last.create(&[definition("Another queued task")], None, true)?;
        t.screen("the Projects timer picked up a changed queue count", |s| {
            row(s, "project-14").contains(&format!("{queued} queued"))
        })?;
    }
    let after = counts()?;
    assert!(
        initial
            .iter()
            .zip(after)
            .all(|(&before, after)| after <= 2 * before),
        "three list refreshes permit at most one inspection per idle project: {initial:?} → {after:?}"
    );
    println!(
        "Git calls for idle projects across three Projects refreshes: {initial:?} → {after:?}"
    );
    t.send("q")?;
    t.finish()?;
    Ok(())
}

#[test]
fn projects_keeps_the_last_readiness_while_agent_network_is_rechecked() -> Result {
    for (cols, rows) in [(70, 22), (110, 30)] {
        for mouse in [false, true] {
            let sandbox = support::sandbox()?;
            let root = sandbox.path();
            project(root, "alpha")?;
            let mut beta = project(root, "beta")?;
            support::empty_repository(&root.join("beta"))?;
            beta.set_check("build", "true", 1000)?;
            beta.set_agent_network(false)?;
            let mut task = definition("Pending work");
            task.models = std::array::from_fn(|_| {
                Some(ModelConfig {
                    provider: "claude".into(),
                    model: "sonnet".into(),
                    effort: None,
                })
            });
            beta.create(&[task], None, true)?;
            fs::create_dir(root.join("bin"))?;
            for tool in ["claude", "bwrap"] {
                support::write_executable(&root.join("bin").join(tool), "#!/bin/sh\nexit 0\n")?;
            }
            support::write_executable(
                &root.join("bin/git"),
                r#"#!/bin/sh
case "$*" in
  *'/beta config --get user.name')
    if [ -f "$HOME/hold" ]; then
      touch "$HOME/held"
      until [ -f "$HOME/release" ]; do
        kill -0 "$PPID" 2>/dev/null || exit 1
        sleep 0.02
      done
    fi
    ;;
esac
exec /usr/bin/git "$@"
"#,
            )?;

            let mut t = Terminal::open_project(DEV, root, &root.join("alpha"), cols, rows)?;
            t.screen("alpha opens", |s| s.starts_with(" alpha : "))?;
            if mouse {
                t.click("0 Projects")?;
            } else {
                t.send("0")?;
            }
            t.screen("beta needs setup in Projects", |s| {
                s.contains("1 need you") && row(s, "beta").contains("Writable")
            })?;

            fs::write(root.join("hold"), "")?;
            beta.set_agent_network(true)?;
            // Git holds the replacement inspection back; the list shows the last result.
            t.leave_inspections_running(true);
            let shows_last =
                |s: &str| s.contains("1 need you") && row(s, "beta").contains("Writable");
            t.still("the list starts the replacement inspection", shows_last)?;
            support::eventually("the replacement inspection is held in Git", || {
                Ok(root.join("held").exists().then_some(()))
            })?;
            let held = t.still(
                "beta's last result and the Projects count stay visible",
                shows_last,
            );
            fs::write(root.join("release"), "")?;
            t.leave_inspections_running(false);
            support::record("READINESS WHILE INSPECTION RUNS", mouse, &held?);
            let ready = t.screen("beta is ready after the inspection finishes", |s| {
                s.contains("0 need you") && row(s, "beta").contains("Ready")
            })?;
            support::record("UPDATED READINESS", mouse, &ready);
            t.send("q")?;
            t.finish()?;
        }
    }
    Ok(())
}

/// alpha-app: 110 queued and 110 finished; beta-lib: a draft awaiting approval;
/// gamma-docs: nothing queued; delta-gone: its folder was removed.
fn four_projects(root: &Path) -> Result<Service> {
    let mut alpha = project(root, "alpha-app")?;
    let tasks: Vec<_> = (1..=220)
        .map(|n| definition(&format!("Projects fixture {n}")))
        .collect();
    let ids = alpha.create(&tasks, None, true)?;
    for id in &ids[..110] {
        alpha.mark_done(
            VersionedTask {
                id: *id,
                version: 1,
            },
            "fixture history",
        )?;
    }
    project(root, "beta-lib")?.create(&[definition("Approve the beta plan")], None, false)?;
    let gamma = project(root, "gamma-docs")?;
    project(root, "delta-gone")?;
    fs::remove_dir(root.join("delta-gone"))?;
    Ok(gamma)
}

#[test]
fn projects_screen_lists_live_states_and_switches_projects_by_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let sandbox = support::sandbox()?;
        let root = sandbox.path();
        let mut gamma = four_projects(root)?;
        let mut t = Terminal::open_project(DEV, root, &root.join("alpha-app"), 110, 30)?;
        let current = t.screen("the folder's own project opens on Current", |s| {
            s.starts_with(" alpha-app : ! #111 ")
        })?;
        crate::support::record("STARTUP IN A PROJECT", mouse, &current);

        t.send("2")?;
        t.screen("alpha queue", |s| s.contains("Queue · 1 / 110"))?;
        t.send("jjj")?;
        t.screen("alpha queue selection", |s| s.contains("Queue · 4 / 110"))?;

        if mouse {
            t.click("0 Projects")?;
        } else {
            t.send("0")?;
        }
        let listed = t.screen("projects listed", |s| {
            s.contains("Projects · 4 registered · 0 running · 2 need you")
                && row(s, "gamma-docs").contains("Idle")
        })?;
        crate::support::record("PROJECTS", mouse, &listed);
        assert!(row(&listed, "alpha-app").contains("* alpha-app"));
        assert!(row(&listed, "alpha-app").contains("Missing check and role models"));
        assert!(row(&listed, "alpha-app").contains("110 queued · #111"));
        assert!(row(&listed, "beta-lib").contains("Draft"));
        assert!(row(&listed, "beta-lib").contains("1 queued · #221"));
        assert!(row(&listed, "delta-gone").contains("Missing folder"));
        assert!(!listed.contains("p Pause") && !listed.contains("a Add"));

        // Another process changes a project that is not open: the list follows.
        gamma.create(&[definition("Write the gamma guide")], None, true)?;
        let ready = t.screen("list follows another project's queue", |s| {
            row(s, "gamma-docs").contains("Missing check and role models")
                && row(s, "gamma-docs").contains("#222")
        })?;
        crate::support::record("LIVE CHANGE", mouse, &ready);
        let runners = state(root).join("runners");
        fs::create_dir_all(&runners)?;
        let lease = fs::File::create(runners.join(format!("{}.lock", gamma.project_id)))?;
        lease.lock()?;
        let running = t.screen("list follows a runner lease", |s| {
            row(s, "gamma-docs").contains("Starting") && s.contains("1 running · 2 need you")
        })?;
        crate::support::record("LIVE RUNNER", mouse, &running);
        drop(lease);
        t.screen("runner gone", |s| {
            row(s, "gamma-docs").contains("Missing check and role models")
        })?;

        if mouse {
            t.click("beta-lib")?;
        } else {
            t.send("j\r")?;
        }
        let beta = t.screen("beta opened", |s| {
            s.starts_with(" beta-lib") && s.contains(" : ! #221 ") && s.contains("Opened beta-lib")
        })?;
        crate::support::record("OPENED ANOTHER PROJECT", mouse, &beta);

        if mouse {
            t.click("0 Projects")?;
        } else {
            t.send("0")?;
        }
        t.screen("back on projects", |s| {
            row(s, "beta-lib").contains("* beta-lib")
        })?;
        if mouse {
            t.click("delta-gone")?;
        } else {
            t.send("j")?;
        }
        let mut missing = t.screen("missing selected", |s| {
            s.contains("Restore the folder to open this project")
        })?;
        assert!(!missing.contains("[Enter Open]"), "{missing}");
        if !mouse {
            t.send("\r")?;
        }
        missing = t.screen("opening explains the missing folder", |s| {
            s.contains("delta-gone: folder") && s.contains("is missing")
        })?;
        crate::support::record("MISSING FOLDER", mouse, &missing);
        assert!(missing.starts_with(" beta-lib"));

        if mouse {
            t.click_after("╭ Projects ·", "alpha-app")?;
        } else {
            t.send("kk\r")?;
        }
        let returned = t.screen("alpha reopens where it was left", |s| {
            s.starts_with(" alpha-app") && s.contains("Queue · 4 / 110")
        })?;
        crate::support::record("RETURNED TO THE FIRST PROJECT", mouse, &returned);

        t.send("q")?;
        t.finish()?;
    }
    Ok(())
}

#[test]
fn project_rows_open_but_preview_clicks_and_drags_stay_on_projects() -> Result {
    for (cols, rows) in [(70, 22), (110, 30)] {
        let sandbox = support::sandbox()?;
        let root = sandbox.path();
        project(root, "alpha-app")?;
        project(root, "beta-lib")?;
        let mut t = Terminal::open_project(DEV, root, &root.join("alpha-app"), cols, rows)?;
        t.screen("alpha current", |s| {
            s.starts_with(" alpha-app") && s.contains("╭ Ready")
        })?;
        t.send("0j")?;
        let chosen = t.screen("keyboard selects beta on Projects", |s| {
            s.contains("Projects · 2 / 2") && s.contains("State: Idle")
        })?;
        support::record("PROJECT PREVIEW", false, &chosen);
        t.click("State: Idle")?;
        t.click("╮")?;
        let preview = support::location(&chosen, "State: Idle")?;
        support::drag(&mut t, preview, (preview.0 + 10, preview.1))?;
        let selected = t.still("project preview is selectable", |s| {
            s.contains("Projects · 2 / 2") && t.selected_at(preview.0, preview.1)
        })?;
        support::record("PROJECT PREVIEW SELECTED", true, &selected);
        assert_eq!(support::mouse_copy(&mut t)?, "State: Idle");
        t.click_after("╭ Projects ·", "beta-lib  Idle")?;
        let opened = t.screen("one click opens beta", |s| {
            s.starts_with(" beta-lib") && s.contains("Opened beta-lib")
        })?;
        support::record("PROJECT ROW OPENED", true, &opened);
        t.send("0k\r")?;
        t.screen("keyboard opens alpha again", |s| {
            s.starts_with(" alpha-app") && s.contains("╭ Ready")
        })?;
        t.send("q")?;
        t.finish()?;
    }
    Ok(())
}

#[test]
fn starting_outside_a_project_opens_projects_and_adds_the_folder_only_on_request() -> Result {
    for mouse in [false, true] {
        let sandbox = support::sandbox()?;
        let root = sandbox.path();
        project(root, "alpha-app")?.create(&[definition("Only alpha task")], None, true)?;
        let fresh = root.join("fresh-folder");
        fs::create_dir(&fresh)?;
        let mut t = Terminal::open_project(DEV, root, &fresh, 110, 30)?;
        let started = t.screen("projects at startup", |s| {
            s.contains("Projects · 1 registered · 0 running · 1 need you")
                && s.contains("State: Missing check and role models")
                && s.contains("is not a project · n adds it")
                && s.contains("[n Add this folder]")
        })?;
        crate::support::record("STARTUP OUTSIDE A PROJECT", mouse, &started);
        assert!(started.starts_with(" alpha-app"));
        assert_eq!(
            overview::projects(&Database::open_in(&state(root))?)?.len(),
            1,
            "starting elsewhere registered a project"
        );

        if mouse {
            t.click_action("n Add this folder")?;
        } else {
            t.send("n")?;
        }
        let form = t.screen("register form", |s| {
            s.contains("Add this folder as a project") && s.contains("Project name")
        })?;
        crate::support::record("ADD THIS FOLDER", mouse, &form);
        assert!(form.contains("fresh-folder"));
        if mouse {
            t.click("Apply")?;
        } else {
            t.send("\r")?;
        }
        let opened = t.screen("the new project opens", |s| {
            s.starts_with(" fresh-folder")
                && s.contains("No current task")
                && s.contains("Opened fresh-folder")
        })?;
        crate::support::record("ADDED AND OPENED", mouse, &opened);
        let names: Vec<_> = overview::projects(&Database::open_in(&state(root))?)?
            .into_iter()
            .map(|project| project.name)
            .collect();
        assert_eq!(names, ["alpha-app", "fresh-folder"]);

        t.send("0")?;
        let listed = t.screen("both listed", |s| {
            s.contains("Projects · 2 registered")
                && row(s, "fresh-folder").contains("* fresh-folder")
        })?;
        assert!(!listed.contains("n Add this folder"));
        t.send("q")?;
        t.finish()?;
    }
    Ok(())
}

#[test]
fn projects_command_lists_every_project_without_registering_the_folder() -> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    let run = |args: &[&str]| -> Result<std::process::Output> {
        Ok(Command::new(DEV)
            .args(args)
            .env_clear()
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("runtime"))
            .env("TMPDIR", root)
            .current_dir(root)
            .output()?)
    };
    let empty = run(&["projects"])?;
    assert!(empty.status.success());
    assert_eq!(String::from_utf8(empty.stdout)?, "No projects.\n");
    assert!(!state(root).exists(), "projects created storage");

    drop(four_projects(root)?);
    // The overview names the same current task as the `current_tasks` view.
    let db = Database::open_in(&state(root))?;
    for project in overview::projects(&db)? {
        let viewed: Option<i64> = db
            .connection()
            .query_row(
                "SELECT id FROM current_tasks WHERE project_id = ?1",
                [project.id],
                |row| row.get(0),
            )
            .ok();
        assert_eq!(
            project.current.map(|task| task.id),
            viewed,
            "{}",
            project.name
        );
    }
    drop(db);
    let output = run(&["projects", "--json"])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    println!("PROJECTS JSON\n{reply:#}");
    assert_eq!(reply["schema_version"], 1);
    assert_eq!(reply["data"]["count"], 4);
    let projects = reply["data"]["projects"].as_array().unwrap();
    let field = |name: &str| -> Vec<String> {
        projects
            .iter()
            .map(|project| project[name].to_string())
            .collect()
    };
    assert_eq!(
        field("name"),
        [
            "\"alpha-app\"",
            "\"beta-lib\"",
            "\"delta-gone\"",
            "\"gamma-docs\""
        ]
    );
    assert_eq!(
        field("state"),
        [
            "\"needs_owner\"",
            "\"needs_owner\"",
            "\"missing\"",
            "\"idle\""
        ]
    );
    assert_eq!(field("queued"), ["110", "1", "0", "0"]);
    assert_eq!(field("finished"), ["110", "0", "0", "0"]);
    assert_eq!(projects[0]["current"]["id"], 111);
    assert_eq!(projects[0]["current"]["state"], "pending");
    assert_eq!(
        projects[0]["situation"]["label"],
        "Missing check and role models"
    );
    assert_eq!(projects[1]["current"]["state"], "needs_approval");
    assert_eq!(projects[1]["runner_alive"], false);
    assert!(projects[3]["current"].is_null());

    let text = String::from_utf8(run(&["projects"])?.stdout)?;
    println!("PROJECTS TEXT\n{text}");
    assert!(text.contains("\tneeds_owner\t1\tbeta-lib\t"));
    assert!(text.contains("#221 Draft · Approve the beta plan"));

    let scoped = run(&["projects", "--project", "."])?;
    assert_eq!(scoped.status.code(), Some(2));
    Ok(())
}

/// Every tab in order: its label, which is also its digit key, and text only its screen shows.
const TABS: [(&str, &str); 5] = [
    ("1 Current", "Task brief"),
    ("2 Queue", "Queue · 1 / 1"),
    ("3 History", "History · 1 / 1"),
    ("9 Config", "╭ Config "),
    ("0 Projects", "Projects · 2 registered"),
];

/// The navigation row has two groups and highlights only the active screen.
fn assert_tab_bar(t: &Terminal, screen: &str, cols: u16, active: usize) {
    let bar = screen.lines().nth(1).unwrap_or("");
    let left = " 1 Current  2 Queue  3 History";
    let right = "9 Config  0 Projects";
    let gap = usize::from(cols) - left.len() - right.len() - 1;
    assert_eq!(
        bar.trim_end(),
        format!("{left}{:gap$}{right}", ""),
        "{screen}"
    );
    for (n, (label, _)) in TABS.iter().enumerate() {
        let column = bar.find(label).unwrap();
        // The accent colour marks the active tab.
        assert_eq!(
            t.background_at(column, 1, (94, 218, 210)),
            n == active,
            "{label}\n{screen}"
        );
    }
}

fn record_about(t: &mut Terminal, mouse: bool) -> Result {
    if mouse {
        t.click("h About")?;
    } else {
        t.send("h")?;
    }
    let about = t.screen("About opens from Config", |s| s.contains("╭ About "))?;
    support::record("About from Config", mouse, &about);
    if mouse {
        t.click("Close")?;
    } else {
        t.send("\x1b")?;
    }
    t.screen("About closes back to Config", |s| {
        s.contains("╭ Config ") && !s.contains("╭ About ")
    })?;
    Ok(())
}

fn current_more_actions(t: &mut Terminal, mouse: bool, started: &str) -> Result {
    if !mouse {
        t.send("if")?;
        t.still("former agent shortcuts leave Current open", |s| {
            s == started
        })?;
    }
    if mouse {
        t.click("F8 More")?;
    } else {
        t.send("\x1b[19~")?;
    }
    let more = t.screen("Current More actions", |s| s.contains("╭ More actions "))?;
    assert!(
        !more.contains("Investigate") && !more.contains("f Fix"),
        "{more}"
    );
    let popup = support::dialog_text(&more, "More actions", None);
    assert!(
        popup.starts_with("Current #2 ") && popup.contains("d  Discussion Project a  Add ktask"),
        "{more}"
    );
    crate::support::record("CURRENT MORE ACTIONS", mouse, &more);
    t.send("\x1b")?;
    t.screen("Current More actions closed", |s| {
        !s.contains("╭ More actions ")
    })?;
    Ok(())
}

#[test]
fn five_screens_share_the_two_line_header_by_keyboard_and_mouse() -> Result {
    for (columns, rows) in [(110, 30), (70, 22)] {
        for mouse in [false, true] {
            let sandbox = support::sandbox()?;
            let root = sandbox.path();
            let mut alpha = project(root, "alpha-app")?;
            let title = "Run the test at the cursor and rerun the last action with a longer title";
            let ids = alpha.create(
                &[definition("Finished task"), definition(title)],
                None,
                true,
            )?;
            alpha.mark_done(
                VersionedTask {
                    id: ids[0],
                    version: 1,
                },
                "fixture history",
            )?;
            project(root, "beta-lib")?;
            let mut t = Terminal::open_project(DEV, root, &root.join("alpha-app"), columns, rows)?;
            let started = t.screen("startup opens Current", |s| s.contains(TABS[0].1))?;
            crate::support::record("STARTUP", mouse, &started);
            assert_tab_bar(&t, &started, columns, 0);

            current_more_actions(&mut t, mouse, &started)?;

            for n in [4, 0, 1, 2, 3, 4] {
                let (label, marker) = TABS[n];
                if mouse {
                    t.click(label)?;
                } else {
                    t.send(&label[..1])?;
                }
                let shown = t.screen(label, |s| s.contains(marker))?;
                crate::support::record(label, mouse, &shown);
                assert_tab_bar(&t, &shown, columns, n);
                let prefix = " alpha-app : ! #2 ";
                let identity = shown.lines().next().unwrap().trim_end();
                assert!(identity.starts_with(prefix) && t.bold_at(1, 0), "{shown}");
                if columns == 70 {
                    let available = usize::from(columns) - prefix.chars().count() - 1;
                    assert_eq!(identity, format!("{prefix}{}…", &title[..available]));
                } else {
                    assert_eq!(identity, format!("{prefix}{title}"));
                }
                assert!(!shown.contains("Session: ") && !shown.contains("Current #2 ·"));
                assert!(
                    shown
                        .lines()
                        .last()
                        .unwrap()
                        .contains(env!("CARGO_PKG_VERSION"))
                );
                let bar = shown.lines().nth(usize::from(rows - 3)).unwrap();
                assert!(
                    !bar.contains("Investigate")
                        && !bar.contains("f Fix")
                        && !bar.contains("Report limits")
                );
                assert!(
                    bar.contains("[F8 More]") || bar.contains("[q Quit]"),
                    "{shown}"
                );
                if label == "9 Config" {
                    if !mouse {
                        t.send("i")?;
                        t.still("former limits shortcut leaves Config open", |s| s == shown)?;
                    }
                    record_about(&mut t, mouse)?;
                }
                if !mouse && label == "0 Projects" {
                    t.send("if")?;
                    t.still("former agent shortcuts leave Projects open", |s| s == shown)?;
                }
            }

            if !mouse {
                // A legacy digit before Tab would open the wrong neighbour if it still
                // changed screens. The reverse cycle also covers the wrap at Current.
                for (key, order) in [("\t", [0, 1, 2, 3, 4]), ("\x1b[Z", [3, 2, 1, 0, 4])] {
                    for n in order {
                        let (label, marker) = TABS[n];
                        t.send(&format!("456{key}"))?;
                        let shown = t.screen(&format!("456 then {key:?} to {label}"), |s| {
                            s.contains(marker)
                        })?;
                        assert_tab_bar(&t, &shown, columns, n);
                    }
                }
                t.send("456")?;
                let ignored = t.still("unused digits leave Projects open", |s| {
                    s.contains(TABS[4].1)
                })?;
                crate::support::record("AFTER UNUSED DIGIT KEYS", mouse, &ignored);
                assert_tab_bar(&t, &ignored, columns, 4);
            }
            if mouse {
                t.click_action("? Help")?;
            } else {
                t.send("?")?;
            }
            let help = t.screen("help names the screens", |s| s.contains("Keyboard help"))?;
            crate::support::record("HELP", mouse, &help);
            assert!(help.contains("1 Current  2 Queue  3 History  9 Config  0 Projects"));
            // One page at a time. The lines looked for come into view a page before the
            // last one, so each page is seen to have moved before the next is asked for.
            let top = |screen: &str| {
                let mut help = screen
                    .lines()
                    .skip_while(|line| !line.contains("╭ Keyboard help"));
                help.nth(1).map(str::to_owned)
            };
            let mut form_help = help;
            for page in 1..=3 {
                if mouse {
                    t.click("Down")?;
                } else {
                    t.send("\x1b[6~")?;
                }
                let before = top(&form_help);
                form_help = t.screen(&format!("help scrolled to page {page}"), |s| {
                    top(s).is_some_and(|line| Some(line) != before)
                })?;
            }
            assert!(
                form_help.contains("Ctrl-T switches task text/settings")
                    && form_help.contains("Enter adds a line")
                    && !form_help.contains("agent report"),
                "{form_help}"
            );
            crate::support::record("TASK FORM HELP", mouse, &form_help);
            if mouse {
                t.click("Close")?;
            } else {
                t.send("\x1b")?;
            }
            t.screen("help closed", |s| !s.contains("Keyboard help"))?;
            t.send("q")?;
            t.finish()?;
        }
    }
    Ok(())
}

#[test]
fn projects_fit_the_smallest_terminal_and_the_simulator_lists_no_real_project() -> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    drop(four_projects(root)?);
    project(root, "a-project-with-a-name-longer-than-its-column")?;
    let mut t = Terminal::open_project(DEV, root, &root.join("beta-lib"), 70, 22)?;
    t.screen("beta current", |s| s.starts_with(" beta-lib"))?;
    // Shift-Tab from Current reaches Projects, the first tab.
    t.send("\x1b[Z")?;
    let narrow = t.screen("projects at 70 x 22", |s| {
        s.contains("Projects · 5 registered") && row(s, "gamma-docs").contains("Idle")
    })?;
    crate::support::record("PROJECTS AT 70 x 22", false, &narrow);
    assert!(row(&narrow, "beta-lib").contains("* beta-lib"));
    // Quit and Stats no longer fit beside the selection arrows; More lists them.
    assert!(
        narrow.contains("[Enter Open]")
            && narrow.contains("[? Help]")
            && narrow.contains("[F8 More]")
            && !narrow.contains("[q Quit]"),
        "{narrow}"
    );
    t.click("F8 More")?;
    let more = t.screen("Projects More actions", |s| s.contains("╭ More actions "))?;
    assert!(
        more.contains("q  Quit") && more.contains("S  Stats"),
        "{more}"
    );
    t.send("\x1b")?;
    t.screen("More closes", |s| !s.contains("╭ More actions "))?;
    let (column, line) = support::location(&narrow, "gamma-docs")?;
    // One notch moves three rows: from the third project to the last.
    t.wheel(true, column as u16, line as u16)?;
    t.screen("the wheel moves the selection", |s| {
        s.contains("Projects · 5 / 5")
    })?;
    t.wheel(false, column as u16, line as u16)?;
    t.screen("and back", |s| s.contains("Projects · 2 / 5"))?;
    t.send("\t")?;
    t.screen("Tab returns to Current", |s| {
        s.contains(" : ! #221 ") && s.contains("Pending revision")
    })?;
    t.send("q")?;
    t.finish()?;

    let mut demo = Terminal::open_at(DEV, root, 70, 22)?;
    demo.screen("demo", |s| s.starts_with(" demo workspace : "))?;
    demo.click("0 Projects")?;
    let simulated = demo.screen("demo projects", |s| {
        s.contains("The simulator has one mock workspace")
    })?;
    crate::support::record("PROJECTS IN THE SIMULATOR", true, &simulated);
    assert!(!simulated.contains("alpha-app") && !simulated.contains("Enter Open"));
    demo.send("\r")?;
    demo.send("1")?;
    demo.screen("demo current", |s| {
        !s.contains("The simulator has one mock workspace")
    })?;
    demo.send("0")?;
    demo.screen("demo projects by key", |s| {
        s.contains("The simulator has one mock workspace")
    })?;
    demo.send("q")?;
    demo.finish()?;
    Ok(())
}

/// ktask's own files of project `id`, one of each kind outside the database.
fn ktask_files(root: &Path, id: i64) -> Result<Vec<PathBuf>> {
    let files = vec![
        state(root).join(format!("runner-{id}.log")),
        root.join(format!("config/ktask-dev/project-{id}.json")),
    ];
    for file in &files {
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, "ktask")?;
    }
    Ok(files)
}

#[test]
fn a_project_is_moved_and_deleted_from_projects_by_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let sandbox = support::sandbox()?;
        let root = sandbox.path();
        drop(four_projects(root)?);
        let ids: std::collections::BTreeMap<_, _> =
            overview::projects(&Database::open_in(&state(root))?)?
                .into_iter()
                .map(|project| (project.name, project.id))
                .collect();
        let beta_files = ktask_files(root, ids["beta-lib"])?;
        let gamma_files = ktask_files(root, ids["gamma-docs"])?;
        fs::write(root.join("beta-lib/source.rs"), "kept")?;
        // The owner restored delta-gone's repository elsewhere and starts ktask there.
        let restored = root.join("delta-restored");
        fs::create_dir(&restored)?;
        let mut t = Terminal::open_project(DEV, root, &restored, 110, 30)?;
        t.screen("projects at startup", |s| {
            s.contains("Projects · 4 registered") && s.contains("[n Add this folder]")
        })?;

        if mouse {
            t.click("↓ Select")?;
            t.screen("beta is selected before the next click", |s| {
                s.contains("Projects · 2 / 4")
            })?;
            t.click("↓ Select")?;
        } else {
            t.send("jj")?;
        }
        t.screen("the missing project is selected", |s| {
            s.contains("Projects · 3 / 4") && s.contains("Restore the folder")
        })?;
        if mouse {
            t.click_action("m Move")?;
        } else {
            t.send("m")?;
        }
        let form = t.screen("move form", |s| {
            s.contains("Move project delta-gone") && s.contains("New folder")
        })?;
        crate::support::record("MOVE FORM", mouse, &form);
        assert!(form.contains("ktask moves no files"));
        assert!(form.contains("delta-restored"));
        if mouse {
            t.click("Apply")?;
        } else {
            t.send("\r")?;
        }
        let moved = t.screen("the project follows its folder", |s| {
            s.contains("Project moved to")
                && row(s, "delta-gone").contains("Idle")
                && !s.contains("n Add this folder")
        })?;
        crate::support::record("MOVED", mouse, &moved);
        assert!(moved.contains("delta-restored"));

        // The open project is never deleted from under its own screens.
        t.send("g")?;
        t.screen("the open project is selected", |s| {
            s.contains("Projects · 1 / 4")
        })?;
        t.send("D")?;
        let refused = t.screen("deleting the open project is refused", |s| {
            s.contains("The open project cannot be deleted")
        })?;
        assert!(!refused.contains("DANGER"));

        t.send("j")?;
        t.screen("beta selected", |s| s.contains("Projects · 2 / 4"))?;
        if mouse {
            t.click_action("D Delete")?;
        } else {
            t.send("D")?;
        }
        let danger = t.screen("delete form", |s| {
            s.contains("DANGER · Delete project beta-lib") && s.contains("Type the project name")
        })?;
        crate::support::record("DELETE FORM", mouse, &danger);
        assert!(danger.contains("This cannot be undone"));
        assert!(danger.contains("1 unfinished and 0 finished"));
        assert!(danger.contains("is touched"));

        // A wrong name deletes nothing and keeps the form open.
        t.send("beta")?;
        if mouse {
            t.click("Apply")?;
        } else {
            t.send("\r")?;
        }
        let kept = t.screen("a wrong name is refused", |s| s.contains("exact name"))?;
        crate::support::record("WRONG NAME", mouse, &kept);
        assert!(kept.contains("DANGER · Delete project beta-lib"));
        assert!(beta_files.iter().all(|file| file.exists()));

        t.send("-lib")?;
        if mouse {
            t.click("Apply")?;
        } else {
            t.send("\r")?;
        }
        let deleted = t.screen("the project is gone", |s| {
            s.contains("Projects · 3 registered")
                && s.contains("Deleted project beta-lib: 1 tasks, 0 attempts")
                && row(s, "beta-lib").is_empty()
        })?;
        crate::support::record("DELETED", mouse, &deleted);
        assert!(deleted.contains("1 need you"));
        assert!(beta_files.iter().all(|file| !file.exists()));
        assert!(gamma_files.iter().all(|file| file.exists()));
        assert_eq!(fs::read_to_string(root.join("beta-lib/source.rs"))?, "kept");

        let db = Database::open_in(&state(root))?;
        let left: Vec<_> = overview::projects(&db)?
            .into_iter()
            .map(|project| (project.name, project.queued + project.finished))
            .collect();
        assert_eq!(
            left,
            [
                ("alpha-app".to_string(), 220),
                ("delta-gone".to_string(), 0),
                ("gamma-docs".to_string(), 0)
            ]
        );
        let beta_tasks: i64 = db.connection().query_row(
            "SELECT count(*) FROM tasks WHERE project_id = ?1",
            [ids["beta-lib"]],
            |row| row.get(0),
        )?;
        assert_eq!(beta_tasks, 0);

        // A running project is managed only after its runner is paused.
        let runners = state(root).join("runners");
        fs::create_dir_all(&runners)?;
        let lease = fs::File::create(runners.join(format!("{}.lock", ids["gamma-docs"])))?;
        lease.lock()?;
        t.send("G")?;
        t.screen("gamma runs", |s| {
            s.contains("Projects · 3 / 3") && s.contains("Runner: supervisor alive")
        })?;
        t.send("D")?;
        let running = t.screen("a running project is not deleted", |s| {
            s.contains("gamma-docs is running · pause it before you delete it")
        })?;
        assert!(!running.contains("DANGER"));
        drop(lease);
        t.send("q")?;
        t.finish()?;
    }
    Ok(())
}

#[test]
fn project_commands_move_and_delete_by_id_and_refuse_without_confirmation() -> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    let run = |args: &[&str]| -> Result<std::process::Output> {
        Ok(Command::new(DEV)
            .args(args)
            .env_clear()
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_RUNTIME_DIR", root.join("runtime"))
            .env("TMPDIR", root)
            .current_dir(root)
            .output()?)
    };
    let nothing = run(&["project-delete", "1", "--confirm", "alpha-app"])?;
    assert!(!nothing.status.success());
    assert!(!state(root).exists(), "project-delete created storage");

    drop(four_projects(root)?);
    let id = |name: &str| -> Result<String> {
        Ok(overview::projects(&Database::open_in(&state(root))?)?
            .into_iter()
            .find(|project| project.name == name)
            .ok_or("fixture project")?
            .id
            .to_string())
    };
    let (alpha, delta) = (id("alpha-app")?, id("delta-gone")?);
    let files = ktask_files(root, alpha.parse()?)?;

    fs::create_dir(root.join("delta-back"))?;
    let moved = run(&["--json", "project-move", &delta, "delta-back"])?;
    assert!(
        moved.status.success(),
        "{}",
        String::from_utf8_lossy(&moved.stderr)
    );
    let reply: serde_json::Value = serde_json::from_slice(&moved.stdout)?;
    println!("PROJECT-MOVE JSON\n{reply}");
    assert_eq!(
        reply["data"]["root"],
        root.join("delta-back")
            .canonicalize()?
            .to_string_lossy()
            .as_ref()
    );
    let taken = run(&["project-move", &delta, "alpha-app"])?;
    assert!(!taken.status.success());
    assert!(String::from_utf8_lossy(&taken.stderr).contains("already project alpha-app"));

    for refused in [
        run(&["project-delete", &alpha])?,
        run(&["project-delete", &alpha, "--confirm", "alpha"])?,
        run(&[
            "project-delete",
            &alpha,
            "--confirm",
            "alpha-app",
            "--project",
            ".",
        ])?,
    ] {
        assert!(!refused.status.success());
    }
    assert!(files.iter().all(|file| file.exists()));

    let deleted = run(&["--json", "project-delete", &alpha, "--confirm", "alpha-app"])?;
    assert!(
        deleted.status.success(),
        "{}",
        String::from_utf8_lossy(&deleted.stderr)
    );
    let reply: serde_json::Value = serde_json::from_slice(&deleted.stdout)?;
    println!("PROJECT-DELETE JSON\n{reply}");
    assert_eq!(reply["data"]["name"], "alpha-app");
    assert_eq!(reply["data"]["tasks"], 220);
    assert_eq!(reply["data"]["leftovers"], serde_json::json!([]));
    assert!(files.iter().all(|file| !file.exists()));
    assert!(root.join("alpha-app").is_dir());

    let text = String::from_utf8(run(&["projects"])?.stdout)?;
    println!("PROJECTS AFTER\n{text}");
    assert!(!text.contains("alpha-app"));
    assert!(text.contains("\tidle\t0\tdelta-gone\t"));
    assert!(text.contains("delta-back"));
    Ok(())
}

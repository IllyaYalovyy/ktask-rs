use crate::support::{self, Result, Terminal};
use ktask_rs_mk3::{
    application::{
        ModelConfig, Service,
        configuration::{Defaults, DeliveryConfig, MODEL_ROLES, ProjectCheck},
        preferences::PlannerApproval,
        user_defaults::UserDefaults,
    },
    storage::Database,
};
use std::path::Path;
const BIN: &str = env!("CARGO_BIN_EXE_ktask-dev");

#[test]
fn any_model_name_saves_and_only_structure_is_rejected_atomically() -> Result {
    use ktask_rs_mk3::application::{Definition, Kind, ROLES, VersionedTask};
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut service = service(root)?;
    let defaults = service.project_defaults()?;
    let model = |provider: &str, model: &str, effort: Option<&str>| ModelConfig {
        provider: provider.into(),
        model: model.into(),
        effort: effort.map(Into::into),
    };
    // Names ktask has never heard of are the owner's choice, in every role and provider.
    for (index, role) in MODEL_ROLES.iter().enumerate() {
        for chosen in [
            model("codex", "typo-model", Some("high")),
            model("claude", "fable", Some("xhigh")),
            model("opencode", "any/vendor/model-9", Some("max")),
            model("claude", "claude-whatever-2099", None),
        ] {
            let mut values = defaults.clone();
            values[index] = Some(chosen.clone());
            service.save_project_overrides(&service.project_overrides()?, &values)?;
            assert_eq!(service.project_defaults()?[index], Some(chosen.clone()));
            service.save_new_project_defaults(&values)?;
            assert_eq!(service.new_project_defaults()?[index], Some(chosen.clone()));
            service.set_default(role, &chosen, true)?;
        }
        service.save_project_overrides(&service.project_overrides()?, &defaults)?;
    }
    // Structure is still checked, and a rejected save changes nothing.
    let before = service.project_overrides()?;
    let before_new = service.new_project_defaults()?;
    for (index, role) in MODEL_ROLES.iter().enumerate() {
        for (bad, needle) in [
            (model("gemini", "pro", None), "unsupported provider"),
            (
                model("codex", "  ", None),
                "provider and model are required",
            ),
            (
                model("", "typo-model", None),
                "provider and model are required",
            ),
            (
                model("codex", "typo-model", Some("hight")),
                "accepted values",
            ),
            (model("opencode", "x/y", Some("ultra")), "accepted values"),
            (model("claude", "fable", Some(" ")), "must be nonempty"),
        ] {
            let mut values = before.clone();
            values[index] = Some(bad.clone());
            for error in [
                service
                    .save_project_overrides(&before, &values)
                    .unwrap_err(),
                service.save_new_project_defaults(&values).unwrap_err(),
                service.set_default(role, &bad, true).unwrap_err(),
            ] {
                let message = error.to_string();
                assert!(
                    message.contains(role) && message.contains(needle),
                    "{message}"
                );
            }
            assert_eq!(service.project_overrides()?, before);
            assert_eq!(service.new_project_defaults()?, before_new);
        }
    }
    let mut definition = Definition {
        title: "Atomic models".into(),
        goal: "Validate structure only".into(),
        kind: Kind::Ai,
        category: Some("code".into()),
        lenses: None,
        criteria: vec!["No partial writes".into()],
        models: std::array::from_fn(|_| None),
        attempt_limit: Some(2),
        timeout_ms: None,
        stage_timeout_ms: None,
        check_runs: 1,
    };
    let id = service.create(&[definition.clone()], None, true)?[0];
    for (index, role) in ROLES.iter().enumerate() {
        definition.models[index] = Some(model("codex", "typo-model", Some("hight")));
        let before = service.task(id)?.unwrap();
        let target = VersionedTask {
            id,
            version: before.version,
        };
        let error = service
            .revise(target, &definition, true)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(role) && error.contains("accepted values"),
            "{error}"
        );
        let error = service
            .create(
                &[before.definition().definition.clone(), definition.clone()],
                None,
                true,
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains(role), "{error}");
        let after = service.task(id)?.unwrap();
        assert_eq!(after.version, before.version);
        assert_eq!(after.revisions.len(), before.revisions.len());
        assert_eq!(service.snapshot()?.queue.len(), 1);
        // The same unknown name with a valid effort is accepted as written.
        definition.models[index] = Some(model("codex", "typo-model", Some("high")));
        service.revise(target, &definition, true)?;
        assert_eq!(
            service.task(id)?.unwrap().definition().definition.models[index],
            definition.models[index]
        );
        definition.models[index] = None;
    }
    Ok(())
}

#[test]
fn real_git_delivery_form_supports_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        offline_setup(root)?;
        let mut t = Terminal::open_real(BIN, root, 80, 24)?;
        screen(&t, mouse, "No current task")?;
        open(&mut t, mouse, "9", "9 Config", "Storage: task output")?;
        activate(&mut t, mouse, "g", "g Git delivery")?;
        let opened = t.screen("Git delivery form", |s| s.contains("╭ Git delivery"))?;
        crate::support::record("GIT DELIVERY FORM", mouse, &opened);
        if mouse {
            t.click("< Local >")?;
            t.click("Git remote")?;
            t.send("\x01upstream")?;
            t.click("Base branch")?;
            t.send("\x01trunk")?;
            t.click("Apply")?;
        } else {
            t.send(" \t\x01upstream\t\x01trunk\x13")?;
        }
        let saved = screen_with_text(
            &t,
            mouse,
            "Delivery: direct via upstream/trunk",
            "Delivery: Direct push via upstream/trunk",
        )?;
        crate::support::record("GIT DELIVERY CONFIG", mouse, &saved);
        let config = service(root)?.delivery_config()?;
        assert_eq!(
            (
                config.mode.as_str(),
                config.remote.as_str(),
                config.base_branch.as_str()
            ),
            ("direct", "upstream", "trunk")
        );
        quit(&mut t)?;
    }
    Ok(())
}
fn service(root: &Path) -> Result<Service> {
    Ok(Service::open(
        Database::open_in(&root.join("state/ktask-dev"))?,
        root,
        None,
    )?)
}
/// Exercise setup and inheritance from an explicitly offline, unconfigured model set.
fn offline_setup(root: &Path) -> Result {
    let db = Database::open_in(&root.join("state/ktask-dev"))?;
    db.connection().execute(
        "INSERT INTO user_defaults(id,row_version,agent_network,check_before_task,check_timeout_ms,continuation,planner_approval,delivery_mode,models_configured) VALUES (1,1,0,1,600000,'queue','automatic','local',1)",
        [],
    )?;
    Ok(())
}
fn screen(t: &Terminal, mouse: bool, label: &str) -> Result<String> {
    screen_with_text(t, mouse, label, label)
}
fn screen_with_text(t: &Terminal, mouse: bool, label: &str, wait_text: &str) -> Result<String> {
    let rendered = t.screen(label, |s| s.contains(wait_text))?;
    crate::support::record(label, mouse, &rendered);
    Ok(rendered)
}
/// The value line under a form field's `label`.
fn field<'a>(s: &'a str, label: &str) -> &'a str {
    let mut lines = s.lines().skip_while(|line| !line.contains(label)).skip(1);
    lines.next().unwrap_or_default()
}
fn activate(t: &mut Terminal, mouse: bool, key: &str, label: &str) -> Result {
    if mouse {
        t.click_action(label)?;
    } else {
        t.send(key)?;
    }
    Ok(())
}
fn open(t: &mut Terminal, mouse: bool, key: &str, label: &str, title: &str) -> Result {
    activate(t, mouse, key, label)?;
    screen(t, mouse, title)?;
    Ok(())
}
fn apply(t: &mut Terminal, mouse: bool) -> Result {
    apply_with_message(t, mouse, "Project configuration saved")
}
fn apply_with_message(t: &mut Terminal, mouse: bool, message: &str) -> Result {
    activate(t, mouse, "\x13", "Apply")?;
    let rendered = t.screen("saved", |s| s.contains(message) && !s.contains("[Apply]"))?;
    crate::support::record("Project configuration saved", mouse, &rendered);
    Ok(())
}
fn cancel(t: &mut Terminal, mouse: bool) -> Result {
    open(t, mouse, "\x1b", "Cancel", "Storage: task output")
}
fn quit(t: &mut Terminal) -> Result {
    t.send("\x03")?;
    t.finish()
}

fn model_defaults_accept_any_name_and_reject_bad_structure(
    t: &mut Terminal,
    root: &Path,
    mouse: bool,
) -> Result {
    open(t, mouse, "m", "m Defaults", "Project model defaults")?;
    t.send("invalid\x13")?;
    screen(t, mouse, "Use provider/model")?;
    assert!(
        service(root)?
            .project_overrides()?
            .iter()
            .all(Option::is_none)
    );
    cancel(t, mouse)?;
    open(t, mouse, "m", "m Defaults", "Project model defaults")?;
    if mouse {
        t.click("execution provider/model")?;
    }
    t.send("codex/typo-model")?;
    apply(t, mouse)?;
    let saved = service(root)?.project_defaults()?;
    assert!(
        saved
            .iter()
            .flatten()
            .any(|m| m.provider == "codex" && m.model == "typo-model"),
        "an arbitrary model name saves: {saved:?}"
    );
    open(t, mouse, "m", "m Defaults", "Project model defaults")?;
    if mouse {
        t.click("execution provider/model")?;
        t.send("\x01codex/executor")?;
        t.click("execution effort")?;
        t.send("hight")?;
        t.click("Apply")?;
    } else {
        t.send("\x01codex/executor\thight\x13")?;
    }
    let invalid = t.screen("invalid effort", |s| {
        s.contains(if mouse {
            "command conflict: execution effort"
        } else {
            "command conflict: planning effort"
        }) && s.contains("hight")
            && s.contains("accepted values")
            && s.contains("minimal")
            && s.contains("high")
            && s.contains("ultra")
    })?;
    crate::support::record("INVALID EFFORT FORM", mouse, &invalid);
    assert_eq!(service(root)?.project_defaults()?, saved);
    cancel(t, mouse)?;
    Ok(())
}

#[test]
fn real_configuration_forms_mouse_keyboard_restart_and_validation() -> Result {
    for mouse in [false, true] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        offline_setup(root)?;
        let mut t = Terminal::open_real(BIN, root, 70, 22)?;
        screen(&t, mouse, "No current task")?;
        open(&mut t, mouse, "9", "9 Config", "Storage: task output")?;
        model_defaults_accept_any_name_and_reject_bad_structure(&mut t, root, mouse)?;
        open(&mut t, mouse, "m", "m Defaults", "Project model defaults")?;
        for (i, role) in MODEL_ROLES.iter().enumerate() {
            let label = format!("{role} provider/model");
            if mouse {
                // Mouse paging moves focus by the visible field capacity.
                let rendered = t.screen("form", |s| s.contains("Project model defaults"))?;
                if !rendered.contains(&label) {
                    t.click("Fields +")?;
                    screen(&t, mouse, &label)?;
                }
                t.click(&label)?;
            }
            t.send(&format!("\x01codex/{role}"))?;
            if mouse {
                t.click(&format!("{role} effort"))?;
            } else {
                t.send("\t")?;
            }
            t.send("high")?;
            if !mouse && i + 1 < MODEL_ROLES.len() {
                t.send("\t")?;
            }
            let (model, effort) = (format!("codex/{role}"), format!("{role} effort"));
            // The keyboard's last Tab moves on; the screen is settled once its cursor has.
            let next = MODEL_ROLES
                .get(i + 1)
                .filter(|_| !mouse)
                .map(|role| format!("{role} provider/model"));
            let rendered = t.screen(&effort, |s| {
                field(s, &label).contains(&model)
                    && field(s, &effort).contains("high")
                    && next
                        .as_ref()
                        .is_none_or(|next| field(s, next).contains('▏'))
            })?;
            crate::support::record(&effort.to_string(), mouse, &rendered);
        }
        apply(&mut t, mouse)?;
        let saved = service(root)?.project_defaults()?;
        assert!(
            saved
                .iter()
                .all(|m| m.as_ref().unwrap().effort.as_deref() == Some("high"))
        );
        open(&mut t, mouse, "m", "m Defaults", "Project model defaults")?;
        t.send("\x01codex/cancelled")?;
        cancel(&mut t, mouse)?;
        assert_eq!(saved, service(root)?.project_defaults()?);

        open(&mut t, mouse, "c", "c Checks", "No checks configured")?;
        open(&mut t, mouse, "\r", "Apply", "Edit project check")?;
        t.send("\x13")?;
        screen(&t, mouse, "Check needs a name")?;
        assert!(service(root)?.project_checks()?.is_empty());
        cancel(&mut t, mouse)?;
        activate(&mut t, mouse, "c", "c Checks")?;
        screen_with_text(&t, mouse, "Project checks", "╭ Project checks ")?;
        open(&mut t, mouse, "\r", "Apply", "Edit project check")?;
        t.send("build")?;
        activate(&mut t, mouse, "\t", "Command")?;
        t.send("test -f Cargo.toml")?;
        activate(&mut t, mouse, "\t\t", "Timeout (ms)")?;
        t.send("\x01zero\x13")?;
        screen(&t, mouse, "Timeout must be a positive integer")?;
        t.send("\x011000")?;
        apply(&mut t, mouse)?;
        let checks = service(root)?.project_checks()?;
        assert_eq!(checks.len(), 1);
        for enabled in [false, true] {
            open(&mut t, mouse, "c", "c Checks", "build [")?;
            activate(&mut t, mouse, " ", "Check to open")?;
            open(&mut t, mouse, "\r", "Apply", "Edit project check")?;
            activate(&mut t, mouse, "\t\t\t\t ", "State")?;
            apply(&mut t, mouse)?;
            assert_eq!(service(root)?.project_checks()?[0].enabled, enabled);
        }
        open(&mut t, mouse, "c", "c Checks", "build [enabled]")?;
        activate(&mut t, mouse, " ", "Check to open")?;
        open(&mut t, mouse, "\r", "Apply", "Edit project check")?;
        activate(&mut t, mouse, "\t", "Command")?;
        t.send("\x01cancelled command")?;
        cancel(&mut t, mouse)?;
        assert_eq!(checks, service(root)?.project_checks()?);

        open(&mut t, mouse, "e", "e Preferences", "Project preferences")?;
        if mouse {
            t.click("Planner approval")?;
        } else {
            t.send("\t ")?;
        }
        cancel(&mut t, mouse)?;
        assert_eq!(
            service(root)?
                .preferences(&root.join("config/ktask-dev"))?
                .planner_approval,
            PlannerApproval::Automatic
        );
        open(&mut t, mouse, "e", "e Preferences", "Project preferences")?;
        if mouse {
            t.click("Planner approval")?;
        } else {
            t.send("\t ")?;
        }
        apply(&mut t, mouse)?;
        open(&mut t, mouse, "e", "e Preferences", "Project preferences")?;
        if mouse {
            t.click("Mouse")?;
            t.click("Apply")?;
        } else {
            t.send(" \x13")?;
        }
        screen(&t, mouse, "Mouse: Disabled")?;
        quit(&mut t)?;
        let mut t = Terminal::open_real(BIN, root, 70, 22)?;
        screen(&t, mouse, "No current task")?;
        t.send("9")?;
        let restored = screen(&t, mouse, "Mouse: Disabled")?;
        assert!(restored.contains("Planner approval: Review required"));
        t.send("e")?; // Keyboard re-enables mouse.
        screen(&t, mouse, "Project preferences")?;
        t.send(" \x13")?;
        screen(&t, mouse, "Mouse: Enabled")?;
        assert_eq!(saved, service(root)?.project_defaults()?);
        assert_eq!(checks, service(root)?.project_checks()?);
        quit(&mut t)?;
    }
    Ok(())
}

#[test]
fn configuration_stale_writes_pinned_revisions_and_scope() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut a = service(root)?;
    let mut b = service(root)?;
    let defaults = a.project_overrides()?;
    let configured = std::array::from_fn(|_| {
        Some(ModelConfig {
            provider: "codex".into(),
            model: "old".into(),
            effort: None,
        })
    });
    a.save_project_overrides(&defaults, &configured)?;
    assert!(b.save_project_overrides(&defaults, &defaults).is_err());
    let d = ktask_rs_mk3::application::Definition {
        title: "Pinned".into(),
        goal: "Goal".into(),
        criteria: vec!["Check".into()],
        kind: ktask_rs_mk3::application::Kind::Ai,
        category: Some("code".into()),
        lenses: Some(Vec::new()),
        models: a.defaults()?,
        attempt_limit: Some(3),
        timeout_ms: Some(1000),
        stage_timeout_ms: None,
        check_runs: 1,
    };
    let id = a.create(std::slice::from_ref(&d), None, true)?[0];
    let mut updated = configured.clone();
    updated[1].as_mut().unwrap().model = "new".into();
    b.save_project_overrides(&configured, &updated)?;
    assert_eq!(a.task(id)?.unwrap().definition().definition, d);
    let mut check = ProjectCheck {
        report_required: false,
        quick: false,
        id: None,
        name: "build".into(),
        command: "true".into(),
        directory: ".".into(),
        timeout_ms: 1000,
        enabled: true,
    };
    a.save_check(&[], &check)?;
    assert!(b.save_check(&[], &check).is_err());
    let checks = a.project_checks()?;
    check = checks[0].clone();
    check.directory = "../".into();
    assert!(a.save_check(&checks, &check).is_err());
    check = checks[0].clone();
    let task = a.task(id)?.unwrap();
    let run = a.begin_run(
        ktask_rs_mk3::application::VersionedTask {
            id,
            version: task.version,
        },
        "test-token",
        "base",
        false,
    )?;
    check.enabled = false;
    for state in ["running", "paused", "waiting"] {
        if state != "running" {
            if state == "waiting" {
                let task = a.task(id)?.unwrap();
                let resumed = a.begin_run(
                    ktask_rs_mk3::application::VersionedTask {
                        id,
                        version: task.version,
                    },
                    "resume",
                    "base",
                    false,
                )?;
                a.rate_wait(&resumed, None)?;
            } else {
                a.finish_run(&run, state, None, "test state", None)?;
            }
        }
        assert!(
            b.save_check(&checks, &check)
                .unwrap_err()
                .to_string()
                .contains("live attempt")
        );
        assert!(b.set_check("build", "false", 10).is_err());
    }
    let config = root.join("config/ktask-dev");
    let before = a.preferences(&config)?;
    let mut next = before.clone();
    next.mouse = false;
    next.planner_approval = PlannerApproval::ReviewRequired;
    let saved = a.save_preferences(&config, &before, &next)?;
    assert!(b.save_preferences(&config, &before, &before).is_err());
    assert_eq!(b.preferences(&config)?, saved);
    assert_eq!(a.preferences(&root.join("config/ktask"))?, before);
    let other = root.join("other");
    std::fs::create_dir(&other)?;
    let other = Service::open(
        Database::open_in(&root.join("state/ktask-dev"))?,
        &other,
        None,
    )?;
    assert_eq!(other.preferences(&config)?, before);
    assert!(other.project_checks()?.is_empty());
    assert!(other.project_overrides()?.iter().all(Option::is_none));
    Ok(())
}

#[test]
fn real_configuration_rejects_stale_open_forms() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut t = Terminal::open_real(BIN, root, 70, 22)?;
    screen(&t, false, "No current task")?;
    t.send("9m")?;
    screen(&t, false, "Project model defaults")?;
    let mut other = service(root)?;
    other.set_default(
        "planning",
        &ModelConfig {
            provider: "codex".into(),
            model: "concurrent".into(),
            effort: None,
        },
        false,
    )?;
    t.send("codex/stale\x13")?;
    screen(&t, false, "Defaults changed elsewhere")?;
    cancel(&mut t, false)?;
    t.send("c\r")?;
    screen(&t, false, "Edit project check")?;
    other.set_check("other", "true", 1000)?;
    t.send("stale\tfalse\x13")?;
    screen(&t, false, "Checks changed elsewhere")?;
    cancel(&mut t, false)?;
    t.send("e")?;
    screen(&t, false, "Project preferences")?;
    let config = root.join("config/ktask-dev");
    let original = other.preferences(&config)?;
    let mut next = original.clone();
    next.planner_approval = PlannerApproval::ReviewRequired;
    other.save_preferences(&config, &original, &next)?;
    t.send(" \x13")?;
    screen(&t, false, "Preferences changed elsewhere")?;
    assert!(other.preferences(&config)?.mouse);
    cancel(&mut t, false)?;
    quit(&mut t)
}

#[test]
fn a_new_project_is_set_up_from_readiness_and_later_projects_start_with_its_defaults() -> Result {
    for mouse in [false, true] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        std::fs::create_dir(root.join("bin"))?;
        support::write_executable(&root.join("bin/codex"), "#!/bin/sh\nexit 0\n")?;
        let project = root.join("project");
        std::fs::create_dir(&project)?;
        support::empty_repository(&project)?;
        let at = |path: &Path| -> Result<Service> {
            Ok(Service::open(
                Database::open_in(&root.join("state/ktask-dev"))?,
                path,
                None,
            )?)
        };
        offline_setup(root)?;
        at(&project)?;
        std::fs::write(
            project.join("Makefile"),
            "build:\n\tcc x.c\ncheck:\n\t./t\n",
        )?;
        let mut t = Terminal::open_project(BIN, root, &project, 110, 44)?;
        let startup = screen(&t, mouse, "Project setup is required")?;
        assert!(
            startup
                .lines()
                .nth(41)
                .unwrap()
                .starts_with("[u Readiness]"),
            "{startup}"
        );
        activate(&mut t, mouse, "2", "2 Queue")?;
        let setup_queue = screen(&t, mouse, "Queue · 0 shown")?;
        assert!(
            setup_queue
                .lines()
                .nth(41)
                .unwrap()
                .starts_with("[a Add] [u Readiness]"),
            "{setup_queue}"
        );
        open(&mut t, mouse, "1", "1 Current", "Project setup is required")?;
        open(&mut t, mouse, "u", "u Readiness", "BLOCK · Project check")?;
        // The first check starts from the command the project's Makefile defines.
        open(&mut t, mouse, "c", "c Checks", "No checks configured")?;
        open(
            &mut t,
            mouse,
            "\r",
            "Apply",
            "Command suggested from Makefile",
        )?;
        apply(&mut t, mouse)?;
        assert_eq!(at(&project)?.project_checks()?[0].command, "make check");

        open(&mut t, mouse, "u", "u Readiness", "BLOCK · execution model")?;
        open(&mut t, mouse, "d", "d Defaults", "Project model defaults")?;
        for (role, model) in [
            ("execution", "codex/gpt-6-sol"),
            ("review", "codex/gpt-6-astra"),
            ("validation", "codex/gpt-6-astra"),
            ("remediation", "codex/gpt-6-astra"),
        ] {
            let label = format!("{role} provider/model");
            activate(&mut t, mouse, "\t\t", &label)?;
            t.send(model)?;
            t.screen(&label, |s| field(s, &label).contains(model))?;
        }
        // Clicking a choice's label cycles it; the keyboard moves there and presses Space.
        // Past the remediation effort and the ops fields.
        activate(&mut t, mouse, "\t\t\t\t ", "New projects")?;
        screen(&t, mouse, "< Start with these >")?;
        apply(&mut t, mouse)?;
        let saved = at(&project)?.project_defaults()?;
        open(&mut t, mouse, "u", "u Readiness", "OK · Project setup")?;

        // Agent network and the check before each task are project preferences.
        t.send("\x1b")?;
        let ready = t.screen("ready to add work", |s| {
            s.contains("Add or import work to begin") && !s.contains("Execution readiness")
        })?;
        crate::support::record("READY TO ADD WORK", mouse, &ready);
        assert!(
            ready
                .lines()
                .nth(41)
                .unwrap()
                .starts_with("[a Add] [u Readiness]"),
            "{ready}"
        );
        open(&mut t, mouse, "9", "9 Config", "Storage: task output")?;
        open(&mut t, mouse, "e", "e Preferences", "Project preferences")?;
        assert!(at(&project)?.check_before_task()?, "on by default");
        if mouse {
            t.click_after("Agent network", "< Off >")?;
            t.click_after("Check before task", "< On >")?;
        } else {
            t.send("\t\t \t ")?;
        }
        // A field's value is the line after its own label (help text mentions both names).
        let choice = |s: &str, label: &str| -> String {
            s.lines()
                .skip_while(|line| !line.split('│').any(|cell| cell.trim() == label))
                .nth(1)
                .unwrap_or_default()
                .to_owned()
        };
        t.screen("both switches flipped", |s| {
            choice(s, "Agent network").contains("< On >")
                && choice(s, "Check before task").contains("< Off >")
        })?;
        apply(&mut t, mouse)?;
        assert!(at(&project)?.agent_network()?);
        assert!(!at(&project)?.check_before_task()?);
        quit(&mut t)?;

        // A project registered later starts with the defaults saved for new projects.
        let later = root.join("later");
        std::fs::create_dir(&later)?;
        assert_eq!(at(&later)?.project_defaults()?, saved);
        assert!(!at(&later)?.agent_network()?);
        assert!(at(&later)?.check_before_task()?);
    }
    Ok(())
}

fn claude(model: &str) -> Option<ModelConfig> {
    Some(ModelConfig {
        provider: "claude".into(),
        model: model.into(),
        effort: Some("high".into()),
    })
}

fn open_project(root: &Path, name: &str) -> Result<Service> {
    let path = root.join(name);
    std::fs::create_dir_all(&path)?;
    Ok(Service::open(
        Database::open_in(&root.join("state/ktask-dev"))?,
        &path,
        None,
    )?)
}

fn user_values(from: &UserDefaults) -> UserDefaults {
    UserDefaults {
        agent_network: true,
        check_before_task: false,
        check_timeout_ms: 90_000,
        planner_approval: PlannerApproval::ReviewRequired,
        delivery_mode: "pr".into(),
        ..from.clone()
    }
}

#[test]
fn new_projects_inherit_user_defaults_and_existing_ones_change_only_when_applied() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let config = root.join("config/ktask-dev");
    // The first project uses the built-in defaults.
    let mut early = open_project(root, "early")?;
    assert_eq!(early.user_defaults()?, UserDefaults::default());
    assert!(early.check_before_task()? && early.agent_network()?);
    assert_eq!(early.delivery_config()?.version, 0);
    let early_prefs = early.preferences(&config)?;
    assert_eq!(early_prefs.planner_approval, PlannerApproval::Automatic);
    // One save sets every reusable setting and every role's claude/high model.
    let models: Defaults = std::array::from_fn(|_| claude("opus"));
    let expected = early.user_defaults()?;
    let value = user_values(&expected);
    let saved = early.save_new_project_setup(&expected, &value, &models)?;
    assert_eq!(saved.version, 1);
    assert_eq!(early.new_project_defaults()?, models);
    assert!(early.save_user_defaults(&expected, &value).is_err());
    for bad in [
        UserDefaults {
            delivery_mode: "force".into(),
            ..saved.clone()
        },
        UserDefaults {
            check_timeout_ms: 0,
            ..saved.clone()
        },
    ] {
        assert!(early.save_user_defaults(&saved, &bad).is_err());
    }
    // A project that existed before keeps every setting.
    assert!(early.check_before_task()? && early.agent_network()?);
    assert_eq!(early.delivery_config()?.mode, "direct");
    assert_eq!(early.preferences(&config)?, early_prefs);
    // Models are inherited, not copied: the project overrides nothing and now sees the
    // user defaults, which only tasks defined afterwards use.
    assert!(early.project_overrides()?.iter().all(Option::is_none));
    assert_eq!(early.project_defaults()?, models);

    let late = open_project(root, "late")?;
    assert_inherited(&late, &config, &models)?;
    // Later changes never reach a registered project, even one that saved nothing.
    let again = UserDefaults {
        agent_network: false,
        ..saved.clone()
    };
    early.save_user_defaults(&saved, &again)?;
    assert!(late.agent_network()?);
    assert_eq!(
        late.preferences(&config)?.planner_approval,
        PlannerApproval::ReviewRequired
    );
    apply_to_own_project(late, &config, &models)
}

/// A new project inherits settings, but never a remote, branch or check command.
fn assert_inherited(late: &Service, config: &Path, models: &Defaults) -> Result {
    assert!(!late.check_before_task()? && late.agent_network()?);
    assert_eq!(&late.project_defaults()?, models);
    let delivery = late.delivery_config()?;
    assert_eq!(
        (
            delivery.mode.as_str(),
            delivery.remote.as_str(),
            delivery.base_branch.as_str()
        ),
        ("pr", "", "")
    );
    let prefs = late.preferences(config)?;
    assert_eq!(prefs.planner_approval, PlannerApproval::ReviewRequired);
    assert!(prefs.mouse && prefs.version == 0);
    assert!(late.project_checks()?.is_empty());
    Ok(())
}

fn apply_to_own_project(mut own: Service, config: &Path, models: &Defaults) -> Result {
    // The project's own settings differ from the defaults.
    own.set_agent_network(false)?;
    own.save_check(
        &[],
        &ProjectCheck {
            report_required: false,
            quick: false,
            id: None,
            name: "check".into(),
            command: "make check".into(),
            directory: ".".into(),
            timeout_ms: 1_000,
            enabled: true,
        },
    )?;
    let current = own.delivery_config()?;
    let own_delivery = DeliveryConfig {
        remote: "upstream".into(),
        base_branch: "trunk".into(),
        ..current.clone()
    };
    own.save_delivery_config(&current, &own_delivery)?;
    // A task created before applying keeps its pinned models and limits.
    let definition = ktask_rs_mk3::application::Definition {
        title: "Pinned".into(),
        goal: "Goal".into(),
        criteria: vec!["Check".into()],
        kind: ktask_rs_mk3::application::Kind::Ai,
        category: Some("code".into()),
        lenses: Some(Vec::new()),
        models: own.defaults()?,
        attempt_limit: Some(3),
        timeout_ms: Some(1000),
        stage_timeout_ms: None,
        check_runs: 1,
    };
    let id = own.create(std::slice::from_ref(&definition), None, true)?[0];
    let mut own_models = own.project_overrides()?;
    own_models[1] = Some(ModelConfig {
        provider: "codex".into(),
        model: "project-own".into(),
        effort: None,
    });
    own.save_project_overrides(&own.project_overrides()?, &own_models)?;

    // Preview shows effective values before anything changes; apply then matches it.
    let preview = own.defaults_preview(config)?;
    let row = |name: &str| preview.iter().find(|r| r.setting == name).unwrap().clone();
    assert!(!row("agent network").changes);
    assert_eq!(row("check timeout").current, "1000 ms");
    assert_eq!(row("check timeout").default, "90000 ms");
    assert_eq!(row("delivery mode").current, "pr");
    assert!(
        row("execution model").changes
            && row("execution model")
                .default
                .contains("claude/opus / high")
    );
    assert_eq!(own.project_checks()?[0].timeout_ms, 1_000);
    let mut stale = preview.clone();
    stale[0].current.push('!');
    assert!(own.apply_user_defaults(config, &stale).is_err());
    let applied = own.apply_user_defaults(config, &preview)?;
    assert!(applied.iter().all(|r| !r.changes), "{applied:?}");
    assert_eq!(&own.project_defaults()?, models);
    let check = &own.project_checks()?[0];
    assert_eq!(
        (check.timeout_ms, check.command.as_str()),
        (90_000, "make check")
    );
    assert!(!own.agent_network()? && !own.check_before_task()?);
    let delivery = own.delivery_config()?;
    assert_eq!(
        (delivery.remote.as_str(), delivery.base_branch.as_str()),
        ("upstream", "trunk")
    );
    assert_eq!(own.task(id)?.unwrap().definition().definition, definition);
    Ok(())
}

#[test]
fn real_user_defaults_form_saves_previews_and_applies_with_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        offline_setup(root)?;
        let config = root.join("config/ktask-dev");
        let mut t = Terminal::open_real(BIN, root, 100, 70)?;
        screen(&t, mouse, "No current task")?;
        open(&mut t, mouse, "9", "9 Config", "Storage: task output")?;
        activate(&mut t, mouse, "u", "u User defaults")?;
        let opened = screen(&t, mouse, "User defaults for new projects")?;
        assert!(opened.contains("Never inherited: the check command"));
        for label in [
            "planning provider/model",
            "remediation effort",
            "Agent network",
            "Baseline checks",
            "Timeout (ms)",
            "Planner approval",
            "Mode",
            "After saving",
        ] {
            assert!(opened.contains(label), "{label}\n{opened}");
        }
        let value = |t: &Terminal, label: &str| -> Result<String> {
            Ok(dfield(&t.current_screen(), label).to_owned())
        };
        if mouse {
            for role in MODEL_ROLES {
                t.click(&format!("{role} provider/model"))?;
                t.send("\x01claude/opus")?;
                t.click(&format!("{role} effort"))?;
                t.send("\x01high")?;
            }
            t.click_after("Agent network", "< Off >")?;
            t.click_after("Baseline checks", "< On >")?;
            t.click("Timeout (ms)")?;
            t.send("\x0145000")?;
            t.click_after("Planner approval", "< Automatic >")?;
            t.click_after("Mode", "< Local >")?;
            t.click_after("After saving", "< Only save >")?;
        } else {
            for _ in MODEL_ROLES {
                t.send("\x01claude/opus\t\x01high\t")?;
            }
            t.send(" \t \t\x0145000\t \t \t ")?; // network, baseline, timeout, planner, delivery
            t.send("\t ")?;
        }
        let filled = t.screen("filled", |s| {
            dfield(s, "After saving").contains("Preview applying")
        })?;
        crate::support::record("USER DEFAULTS FORM", mouse, &filled);
        for (label, shown) in [
            ("Agent network", "< On >"),
            ("Baseline checks", "< Off >"),
            ("Planner approval", "< Review required >"),
            ("Mode", "< Direct push >"),
        ] {
            assert!(
                value(&t, label)?.contains(shown),
                "{label}: {}",
                value(&t, label)?
            );
        }
        activate(&mut t, mouse, "\x13", "Apply")?;
        let preview = screen(&t, mouse, "Apply user defaults to this project?")?;
        crate::support::record("USER DEFAULTS PREVIEW", mouse, &preview);
        for line in [
            "agent network: off -> on",
            "baseline checks: on -> off",
            "planner approval: automatic -> review_required",
            "delivery mode: local -> direct",
            "execution model:",
        ] {
            assert!(preview.contains(line), "{line}\n{preview}");
        }
        // Saved for new projects, but this project is untouched until applied.
        let service = service(root)?;
        assert_eq!(service.user_defaults()?.check_timeout_ms, 45_000);
        assert_eq!(service.new_project_defaults()?[1], claude("opus"));
        assert!(!service.agent_network()? && service.check_before_task()?);
        if mouse {
            t.click_after("Project settings", "< Keep project settings >")?;
        } else {
            t.send(" ")?;
        }
        t.screen("choice flipped", |s| {
            dfield(s, "Project settings").contains("< Apply user defaults >")
        })?;
        activate(&mut t, mouse, "\x13", "Apply")?;
        screen(&t, mouse, "User defaults applied to this project")?;
        assert!(service.agent_network()? && !service.check_before_task()?);
        assert_eq!(service.delivery_config()?.mode, "direct");
        assert_eq!(
            service.project_defaults()?,
            std::array::from_fn(|_| claude("opus"))
        );
        assert_eq!(
            service.preferences(&config)?.planner_approval,
            PlannerApproval::ReviewRequired
        );
        screen(&t, mouse, "Planner approval: Review required")?;
        // Reopening shows the saved values.
        open(
            &mut t,
            mouse,
            "u",
            "u User defaults",
            "User defaults for new projects",
        )?;
        assert!(dfield(&t.current_screen(), "planning provider/model").contains("claude/opus"));
        activate(&mut t, mouse, "\x1b", "Cancel")?;
        t.screen("form closed", |s| {
            !s.contains("User defaults for new projects")
        })?;
        // A project's first TUI check starts from the user's default timeout, not a constant.
        open(&mut t, mouse, "c", "c Checks", "No checks configured")?;
        open(&mut t, mouse, "\r", "Apply", "Edit project check")?;
        let form = t.current_screen();
        crate::support::record("FIRST CHECK FORM", mouse, &form);
        assert_eq!(dfield(&form, "Timeout (ms)").trim_matches(['│', ' ']), "");
        if mouse {
            t.click("Name")?;
            t.send("check")?;
            t.click("Command")?;
            t.send("true")?;
        } else {
            t.send("check\ttrue")?;
        }
        apply(&mut t, mouse)?;
        assert_eq!(service.project_checks()?[0].timeout_ms, 45_000);

        verify_quick_check(&mut t, mouse, &service)?;
        quit(&mut t)?;
    }
    Ok(())
}

fn verify_quick_check(t: &mut Terminal, mouse: bool, service: &Service) -> Result {
    activate(t, mouse, "c", "c Checks")?;
    screen_with_text(t, mouse, "Project checks", "╭ Project checks ")?;
    open(t, mouse, "\r", "Apply", "Edit project check")?;
    if mouse {
        t.click("Name")?;
        t.send("version-bump")?;
        t.click("Command")?;
        t.send("true")?;
        t.click_after("Check class", "< Full >")?;
        t.click_after("Result report", "< Optional >")?;
    } else {
        t.send("version-bump\ttrue\t\t\t\t \t ")?;
    }
    // The report choice is the last input: the class is Quick a keystroke before it.
    let preset = |s: &str| {
        dfield(s, "Check class").contains("< Quick >")
            && dfield(s, "Result report").contains("< Required >")
    };
    let quick = t.screen("quick check preset", preset)?;
    crate::support::record("QUICK CHECK PRESET", mouse, &quick);
    t.resize(80, 24)?;
    let compact = t.screen("compact quick check preset", |s| {
        s.contains("Edit project check") && preset(s)
    })?;
    crate::support::record("QUICK CHECK PRESET", mouse, &compact);
    apply(t, mouse)?;
    let checks = service.project_checks()?;
    assert!(checks[1].quick);
    assert!(checks[1].report_required);
    assert_eq!(checks[1].timeout_ms, 600_000);
    Ok(())
}

/// The value line under an exact dialog cell `label`, ignoring the screen behind the dialog.
fn dfield<'a>(s: &'a str, label: &str) -> &'a str {
    let mut lines = s
        .lines()
        .skip_while(|line| !line.split('│').any(|cell| cell.trim() == label))
        .skip(1);
    lines.next().unwrap_or_default()
}

#[test]
fn applying_user_defaults_is_atomic_current_and_refused_during_live_work() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let config = root.join("config/ktask-dev");
    let mut own = open_project(root, "own")?;
    let mut other = open_project(root, "own")?;
    let expected = own.user_defaults()?;
    let models: Defaults = std::array::from_fn(|_| claude("opus"));
    own.save_new_project_setup(&expected, &user_values(&expected), &models)?;
    own.save_check(
        &[],
        &ProjectCheck {
            report_required: false,
            quick: false,
            id: None,
            name: "check".into(),
            command: "true".into(),
            directory: ".".into(),
            timeout_ms: 1_000,
            enabled: true,
        },
    )?;
    own.save_project_overrides(&own.project_overrides()?, &models)?;
    let preview = own.defaults_preview(&config)?;

    // Another handle changes the project after the preview: nothing is applied.
    other.set_check_before_task(false)?;
    other.set_agent_network(false)?;
    let before = (
        own.project_defaults()?,
        own.project_checks()?,
        own.delivery_config()?,
    );
    let error = own
        .apply_user_defaults(&config, &preview)
        .unwrap_err()
        .to_string();
    assert!(error.contains("preview them again"), "{error}");
    assert_eq!(
        (
            own.project_defaults()?,
            own.project_checks()?,
            own.delivery_config()?
        ),
        before
    );
    let preview = own.defaults_preview(&config)?;

    // A live queue session or attempt refuses without changing anything.
    own.start_execution_session()?;
    let error = own
        .apply_user_defaults(&config, &preview)
        .unwrap_err()
        .to_string();
    assert!(error.contains("live queue session"), "{error}");
    assert_eq!(own.project_checks()?[0].timeout_ms, 1_000);
    own.settle_execution_session("stopped", "test")?;
    let definition = ktask_rs_mk3::application::Definition {
        title: "Live".into(),
        goal: "Goal".into(),
        criteria: vec!["Check".into()],
        kind: ktask_rs_mk3::application::Kind::Ai,
        category: Some("code".into()),
        lenses: None,
        models: own.defaults()?,
        attempt_limit: None,
        timeout_ms: None,
        stage_timeout_ms: None,
        check_runs: 1,
    };
    let id = own.create(std::slice::from_ref(&definition), None, true)?[0];
    let task = own.task(id)?.unwrap();
    own.begin_run(
        ktask_rs_mk3::application::VersionedTask {
            id,
            version: task.version,
        },
        "token",
        "base",
        false,
    )?;
    let error = own
        .apply_user_defaults(&config, &preview)
        .unwrap_err()
        .to_string();
    assert!(error.contains("live attempt"), "{error}");
    assert_eq!(own.project_checks()?[0].timeout_ms, 1_000);
    assert_eq!(own.delivery_config()?.mode, "direct");
    Ok(())
}

/// An open User defaults form saves its settings and models together under one version;
/// every other writer of the user-wide models makes it stale, and nothing it held is lost.
#[test]
fn stale_user_defaults_never_overwrite_newer_models_from_any_writer() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let mut form = open_project(root, "own")?;
    let mut other = open_project(root, "own")?;
    let models: Defaults = std::array::from_fn(|_| claude("opus"));
    let start = form.user_defaults()?;
    let saved = form.save_new_project_setup(&start, &user_values(&start), &models)?;
    // A project override no writer below touches, and a task pinned before them all.
    let mut overrides = form.project_overrides()?;
    overrides[3] = claude("project-validation");
    form.save_project_overrides(&form.project_overrides()?, &overrides)?;
    let definition = ktask_rs_mk3::application::Definition {
        title: "Pinned".into(),
        goal: "Goal".into(),
        criteria: vec!["Check".into()],
        kind: ktask_rs_mk3::application::Kind::Ai,
        category: Some("code".into()),
        lenses: Some(Vec::new()),
        models: form.defaults()?,
        attempt_limit: Some(3),
        timeout_ms: Some(1000),
        stage_timeout_ms: None,
        check_runs: 1,
    };
    let id = form.create(std::slice::from_ref(&definition), None, true)?[0];

    let effort = |role: usize, effort: &str| {
        let mut values = models.clone();
        values[role].as_mut().unwrap().effort = Some(effort.into());
        values
    };
    type Writer = fn(&mut Service, &Defaults) -> ktask_rs_mk3::storage::Result<()>;
    let writers: [(&str, Writer, Defaults); 4] = [
        (
            "model-default --new-projects",
            |s, v| s.set_default("review", v[2].as_ref().unwrap(), true),
            effort(2, "low"),
        ),
        (
            "project models: start with these",
            |s, v| s.merge_new_project_defaults(&[None, v[1].clone(), None, None, None, None]),
            {
                let mut values = effort(2, "low");
                values[1] = claude("sonnet");
                values
            },
        ),
        (
            "replace user models",
            |s, v| s.save_new_project_defaults(v),
            effort(4, "medium"),
        ),
        (
            "another User defaults form",
            |s, v| {
                let current = s.user_defaults()?;
                s.save_new_project_setup(&current, &current, v).map(drop)
            },
            effort(0, "xhigh"),
        ),
    ];
    let mut open = saved;
    for (writer, write, newer) in writers {
        let held = form.new_project_defaults()?;
        write(&mut other, &newer)?;
        let after_other = (other.user_defaults()?, other.new_project_defaults()?);
        assert_eq!(after_other.1, newer, "{writer}");
        // The old form changed only the timeout, and its models are what it showed.
        let timeout_only = UserDefaults {
            check_timeout_ms: open.check_timeout_ms + 1,
            ..open.clone()
        };
        let error = form
            .save_new_project_setup(&open, &timeout_only, &held)
            .unwrap_err()
            .to_string();
        assert!(error.contains("changed elsewhere"), "{writer}: {error}");
        assert_eq!(
            (form.user_defaults()?, form.new_project_defaults()?),
            after_other,
            "{writer}"
        );
        // Reopened, the same edit saves with the newer models intact.
        open = form.user_defaults()?;
        let reopened = form.new_project_defaults()?;
        let saved = form.save_new_project_setup(
            &open,
            &UserDefaults {
                check_timeout_ms: open.check_timeout_ms + 1,
                ..open.clone()
            },
            &reopened,
        )?;
        assert_eq!(saved.version, open.version + 1);
        assert_eq!(form.new_project_defaults()?, newer, "{writer}");
        open = saved;
    }

    // A failed save, before or inside the transaction, leaves settings and models alone.
    let before = (form.user_defaults()?, form.new_project_defaults()?);
    let bad_model = {
        let mut values = before.1.clone();
        values[0] = Some(ModelConfig {
            provider: "claude".into(),
            model: "opus".into(),
            effort: Some("hight".into()),
        });
        values
    };
    let changed = UserDefaults {
        agent_network: !open.agent_network,
        ..open.clone()
    };
    assert!(
        form.save_new_project_setup(&open, &changed, &bad_model)
            .is_err()
    );
    let unknown = UserDefaults {
        default_profile: Some("missing".into()),
        ..changed.clone()
    };
    assert!(
        form.save_new_project_setup(&open, &unknown, &models)
            .is_err()
    );
    assert_eq!(
        (form.user_defaults()?, form.new_project_defaults()?),
        before
    );
    // A project-only model default does not touch the user defaults or their version.
    other.set_default("planning", &claude("project-only").unwrap(), false)?;
    assert_eq!(
        (form.user_defaults()?, form.new_project_defaults()?),
        before
    );

    assert_eq!(form.project_overrides()?[3], claude("project-validation"));
    assert_eq!(form.task(id)?.unwrap().definition().definition, definition);
    Ok(())
}

#[test]
fn real_stale_user_defaults_form_keeps_a_newer_model_with_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let scratch = support::sandbox()?;
        let root = scratch.path();
        let mut other = service(root)?;
        let models: Defaults = std::array::from_fn(|_| claude("opus"));
        let start = other.user_defaults()?;
        other.save_new_project_setup(&start, &start, &models)?;
        let mut t = Terminal::open_real(BIN, root, 100, 70)?;
        screen(&t, mouse, "No current task")?;
        open(&mut t, mouse, "9", "9 Config", "Storage: task output")?;
        open(
            &mut t,
            mouse,
            "u",
            "u User defaults",
            "User defaults for new projects",
        )?;
        // The CLI's model-default --new-projects path changes only an effort meanwhile.
        let newer = Some(ModelConfig {
            effort: Some("low".into()),
            ..claude("opus").unwrap()
        });
        other.set_default("review", newer.as_ref().unwrap(), true)?;
        let saved = other.user_defaults()?;
        // The open form changes only its timeout.
        let edit_timeout = |t: &mut Terminal, value: &str| -> Result {
            if mouse {
                t.click("Timeout (ms)")?;
            } else {
                // Past each role's two fields, the network and the baseline checks.
                t.send(&"\t".repeat(2 * MODEL_ROLES.len() + 2))?;
            }
            t.send(&format!("\x01{value}"))?;
            t.screen("timeout edited", |s| {
                dfield(s, "Timeout (ms)").contains(value)
            })?;
            Ok(())
        };
        edit_timeout(&mut t, "77000")?;
        activate(&mut t, mouse, "\x13", "Apply")?;
        let stale = screen(&t, mouse, "User defaults changed elsewhere")?;
        crate::support::record("STALE USER DEFAULTS", mouse, &stale);
        assert_eq!(other.user_defaults()?, saved);
        assert_eq!(other.new_project_defaults()?[2], newer);
        activate(&mut t, mouse, "\x1b", "Cancel")?;
        t.screen("form closed", |s| {
            !s.contains("User defaults for new projects")
        })?;
        // Reopened, the form shows the newer effort and saves the timeout beside it.
        open(
            &mut t,
            mouse,
            "u",
            "u User defaults",
            "User defaults for new projects",
        )?;
        let reopened = t.current_screen();
        crate::support::record("REOPENED USER DEFAULTS", mouse, &reopened);
        assert!(
            dfield(&reopened, "review effort (optional)").contains("low"),
            "{reopened}"
        );
        edit_timeout(&mut t, "77000")?;
        apply_with_message(&mut t, mouse, "User defaults saved")?;
        assert_eq!(other.user_defaults()?.check_timeout_ms, 77_000);
        assert_eq!(other.user_defaults()?.version, saved.version + 1);
        assert_eq!(other.new_project_defaults()?[2], newer);
        quit(&mut t)?;
    }
    Ok(())
}

pub(super) fn select_setting(t: &mut Terminal, mouse: bool, name: &str) -> Result<String> {
    let label = format!("{name}:");
    let selected = format!("› {label}");
    for _ in 0..32 {
        let screen = t.current_screen();
        if screen.contains(&selected) {
            return t.screen(name, |s| s.contains(&selected));
        }
        if mouse && screen.contains(&format!("│  {label}")) {
            t.click(&label)?;
            return t.screen(name, |s| s.contains(&selected));
        }
        let previous = screen.lines().find(|line| line.starts_with("│› "));
        if mouse {
            let (_, row) = support::location(&screen, "│› ")?;
            t.wheel(true, 5, row as u16)?;
        } else {
            t.send("\x1b[B")?;
        }
        t.screen("setting selection advances", |s| {
            s.lines().find(|line| line.starts_with("│› ")) != previous
        })?;
    }
    Err(format!("could not reach {name}").into())
}

#[test]
fn configuration_scope_browser_edits_effective_settings() -> Result {
    use ktask_rs_mk3::application::resource_limits::{LimitChange, LimitScope};

    for (cols, rows) in [(70, 22), (120, 36)] {
        for mouse in [false, true] {
            let scratch = support::sandbox()?;
            let root = scratch.path();
            offline_setup(root)?;
            let model = |name: &str| {
                Some(ModelConfig {
                    provider: "codex".into(),
                    model: name.into(),
                    effort: None,
                })
            };
            let mut saved = service(root)?;
            let mut defaults = saved.new_project_defaults()?;
            defaults[1] = model("inherited");
            saved.save_new_project_defaults(&defaults)?;
            let initial_timeout = saved.user_defaults()?.check_timeout_ms;
            use ktask_rs_mk3::application::categories::Scope;
            let mut code = saved.category("code")?.unwrap().category;
            code.scope = Scope::Project;
            saved.save_category(Scope::Project, None, &code)?;
            let mut security = saved.lens("security")?.unwrap().lens;
            security.scope = Scope::Project;
            saved.save_lens(Scope::Project, None, &security)?;
            let mut simplicity = saved.lens("simplicity")?.unwrap().lens;
            simplicity.scope = Scope::User;
            saved.save_lens(Scope::User, None, &simplicity)?;
            let scratch_limit = saved
                .resource_limits()?
                .into_iter()
                .find(|setting| setting.limit.name() == "scratch_entries")
                .unwrap()
                .limit;
            saved.set_resource_limit(
                LimitScope::Project,
                scratch_limit,
                LimitChange {
                    value: Some(Some(65_000)),
                    ceiling: None,
                },
                None,
            )?;

            let open = |t: &mut Terminal| activate(t, mouse, "\r", "Enter Edit");
            let mut t = Terminal::open_project_with_env(
                BIN,
                root,
                root,
                cols,
                rows,
                &[("KTASK_RUNNER_LOG_BYTES", "45000")],
            )?;
            t.screen("project open", |s| s.contains("No current task"))?;
            activate(&mut t, mouse, "9", "9 Config")?;
            t.screen("scope tabs", |s| {
                s.contains("This project")
                    && s.contains("Defaults for new projects")
                    && s.contains("Shared instance")
                    && s.contains("› Mouse:")
            })?;
            let inherited = select_setting(&mut t, mouse, "Execution model")?;
            assert!(
                inherited.contains("codex/inherited [user defaults]"),
                "{inherited}"
            );
            support::record("Project inherited model", mouse, &inherited);
            open(&mut t)?;
            let editor = t.screen("execution override focused", |s| {
                s.contains("╭ Project model defaults")
                    && field(s, "execution provider/model").contains('▏')
            })?;
            support::record("Project override editor", mouse, &editor);
            t.send("codex/own-model")?;
            t.screen("project override typed", |s| {
                field(s, "execution provider/model").contains("codex/own-model")
            })?;
            activate(&mut t, mouse, "\x13", "Apply")?;
            let project = t.screen("effective project override", |s| {
                s.contains("› Execution model: codex/own-model [project override]")
            })?;
            support::record("Project override saved", mouse, &project);
            assert_eq!(saved.project_overrides()?[1], model("own-model"));
            assert_eq!(saved.new_project_defaults()?[1], model("inherited"));

            activate(&mut t, mouse, "\x1b[C", "Defaults for new projects")?;
            t.screen("new project defaults scope", |s| {
                s.contains("› Agent network:")
            })?;
            let defaults = select_setting(&mut t, mouse, "Check timeout")?;
            support::record("Default check timeout setting", mouse, &defaults);
            open(&mut t)?;
            let editor = t.screen("default timeout focused", |s| {
                s.contains("╭ User defaults for new projects")
                    && field(s, "Timeout (ms)").contains('▏')
            })?;
            support::record("New project default editor", mouse, &editor);
            t.send("\x0145000")?;
            t.screen("default timeout typed", |s| {
                field(s, "Timeout (ms)").contains("45000")
            })?;
            activate(&mut t, mouse, "\x13", "Apply")?;
            let defaults = t.screen("new default saved", |s| {
                s.contains("› Check timeout: 45000 ms") && s.contains("User defaults saved")
            })?;
            support::record("New project default saved", mouse, &defaults);

            activate(&mut t, mouse, "\x1b[C", "Shared instance")?;
            t.screen("shared scope", |s| s.contains("› Model profiles:"))?;
            for (name, title) in [
                ("Work category templates", "Shared work categories"),
                ("Review lens templates", "Shared review lenses"),
            ] {
                select_setting(&mut t, mouse, name)?;
                open(&mut t)?;
                let heading = format!("╭ {title}");
                let editor = t.screen(title, |s| s.contains(&heading))?;
                support::record(title, mouse, &editor);
                if name == "Review lens templates" {
                    activate(&mut t, mouse, " ", "< New lens >")?;
                    t.screen("shared lens selected", |s| {
                        s.contains("< 1. concurrency (built-in) >")
                    })?;
                    activate(&mut t, mouse, "\r", "Apply")?;
                    screen(&t, mouse, "╭ Lens concurrency (built-in)")?;
                }
                activate(&mut t, mouse, "\x1b", "Cancel")?;
                t.screen("back in shared settings", |s| {
                    s.contains("╭ Config · Shared instance")
                        && !s.contains(&heading)
                        && !s.contains("╭ Lens concurrency (built-in)")
                })?;
            }
            edit_shared_limit_after_stale_save(&mut t, mouse, &mut saved)?;
            let original = select_setting(&mut t, mouse, "output_rows")?;
            support::record("Shared output limit setting", mouse, &original);
            open(&mut t)?;
            let editor = t.screen("shared output limit editor", |s| {
                s.contains("╭ Resource limit · output_rows")
                    && s.contains("Instance default value")
                    && !s.contains("Project value (blank")
            })?;
            support::record("Shared output limit editor", mouse, &editor);
            t.send("\x0112346")?;
            t.screen("edited but not applied", |s| {
                field(s, "Instance default value").contains("12346")
            })?;
            activate(&mut t, mouse, "\x1b", "Cancel")?;
            t.screen("edit cancelled", |s| {
                s.contains("› output_rows:") && !s.contains("Instance default value")
            })?;
            assert_eq!(
                saved
                    .resource_limits()?
                    .into_iter()
                    .find(|s| s.limit.name() == "output_rows")
                    .unwrap()
                    .instance
                    .value,
                None
            );
            open(&mut t)?;
            t.screen("shared editor reopened", |s| {
                s.contains("Instance default value")
            })?;
            t.send("\x0112345")?;
            t.screen("shared limit typed", |s| {
                field(s, "Instance default value").contains("12345")
            })?;
            activate(&mut t, mouse, "\x13", "Apply")?;
            let shared = t.screen("shared value saved", |s| {
                s.contains("› output_rows: 12345 rows [instance default]")
                    && s.contains("Ceiling: 49380 rows")
            })?;
            support::record("Shared output limit saved", mouse, &shared);
            let overridden = select_setting(&mut t, mouse, "runner_log_bytes")?;
            assert!(
                overridden.contains("› runner_log_bytes: 45000 bytes [environment]"),
                "{overridden}"
            );
            support::record(
                "Shared limit shows environment override",
                mouse,
                &overridden,
            );

            activate(&mut t, mouse, "\x1b[D", "Defaults for new projects")?;
            t.screen("default selection preserved", |s| {
                s.contains("› Check timeout: 45000 ms")
            })?;
            let inherited_default = select_setting(&mut t, mouse, "Execution model")?;
            assert!(
                inherited_default
                    .contains("Also affects existing projects that inherit user default models.")
            );
            support::record(
                "Inherited model setting explains its reach",
                mouse,
                &inherited_default,
            );
            open(&mut t)?;
            let model_editor = t.screen("default model editor explains its reach", |s| {
                s.contains("╭ User defaults for new projects")
                    && s.contains("Model changes also affect existing projects that inherit those")
                    && field(s, "execution provider/model").contains('▏')
            })?;
            support::record(
                "Inherited model editor explains its reach",
                mouse,
                &model_editor,
            );
            activate(&mut t, mouse, "\x1b", "Cancel")?;
            t.screen("return to selected model", |s| {
                s.contains("╭ Config · Defaults for new projects")
                    && s.contains("› Execution model:")
            })?;
            activate(&mut t, mouse, "\x1b[D", "This project")?;
            t.screen("project selection preserved", |s| {
                s.contains("› Execution model: codex/own-model [project override]")
            })?;
            for (name, expected) in [
                (
                    "Work categories",
                    "1 project override · 0 user · 2 built-in",
                ),
                (
                    "Review lens overrides",
                    "1 project override · 1 user · 5 built-in",
                ),
            ] {
                let templates = select_setting(&mut t, mouse, name)?;
                assert!(
                    templates
                        .lines()
                        .any(|line| line.starts_with(&format!("│{expected}"))),
                    "{templates}"
                );
                support::record(name, mouse, &templates);
            }
            let project_limit = select_setting(&mut t, mouse, "output_rows")?;
            assert!(
                project_limit.contains("12345 rows [instance default]")
                    && project_limit.contains("Ceiling: 49380 rows"),
                "{project_limit}"
            );
            support::record(
                "Project inherits shared output limit",
                mouse,
                &project_limit,
            );
            quit(&mut t)?;
            let persisted = service(root)?.resource_limit(scratch_limit)?;
            assert_eq!(
                (persisted.project.value, persisted.instance.value),
                (Some(65_000), Some(75_000))
            );

            let next_root = root.join("other-project");
            std::fs::create_dir(&next_root)?;
            std::fs::write(next_root.join("Makefile"), "check:\n\ttrue\n")?;
            let next = Service::open(
                Database::open_in(&root.join("state/ktask-dev"))?,
                &next_root,
                None,
            )?;
            assert_ne!(initial_timeout, 45_000);
            assert_eq!(next.project_checks()?[0].timeout_ms, 45_000);
            assert_eq!(next.project_defaults()?[1], model("inherited"));
            for workspace in [&saved, &next] {
                let settings = workspace.resource_limits()?;
                let output = settings
                    .iter()
                    .find(|s| s.limit.name() == "output_rows")
                    .unwrap();
                assert_eq!(
                    (output.value, output.source, output.project.value),
                    (12_345, "instance", None)
                );
            }
        }
    }
    Ok(())
}

fn edit_shared_limit_after_stale_save(
    t: &mut Terminal,
    mouse: bool,
    saved: &mut Service,
) -> Result {
    use ktask_rs_mk3::application::resource_limits::{LimitChange, LimitScope};

    let scratch_limit = saved
        .resource_limits()?
        .into_iter()
        .find(|setting| setting.limit.name() == "scratch_entries")
        .unwrap()
        .limit;
    select_setting(t, mouse, "scratch_entries")?;
    activate(t, mouse, "\r", "Enter Edit")?;
    let editor = t.screen("shared editor leads with instance value", |s| {
        s.contains("Instance value: 200000 entries (built-in)")
            && s.contains("This project: 65000 entries (project override)")
            && s.contains("Instance default value")
            && !s.contains("Project value (blank")
    })?;
    support::record(
        "Shared limit editor distinguishes project override",
        mouse,
        &editor,
    );
    saved.set_resource_limit(
        LimitScope::Instance,
        scratch_limit,
        LimitChange {
            value: Some(Some(70_000)),
            ceiling: None,
        },
        None,
    )?;
    t.send("\x0175000")?;
    activate(t, mouse, "\x13", "Apply")?;
    t.screen("stale shared edit rejected", |s| {
        s.contains("The limit changed; read it again")
    })?;
    let setting = saved.resource_limit(scratch_limit)?;
    assert_eq!(
        (setting.project.value, setting.instance.value),
        (Some(65_000), Some(70_000))
    );
    activate(t, mouse, "\x1b", "Cancel")?;
    t.screen("updated shared default", |s| {
        s.contains("› scratch_entries: 70000 entries [instance default]") && !s.contains("[Apply]")
    })?;
    activate(t, mouse, "\r", "Enter Edit")?;
    t.screen("reopened shared limit editor", |s| {
        field(s, "Instance default value").contains("70000")
    })?;
    t.send("\x0175000")?;
    activate(t, mouse, "\x13", "Apply")?;
    t.screen("retried shared edit saved", |s| {
        s.contains("› scratch_entries: 75000 entries [instance default]") && !s.contains("[Apply]")
    })?;
    Ok(())
}

#[test]
fn configuration_project_rows_explain_saved_and_effective_values() -> Result {
    use ktask_rs_mk3::application::categories::Scope;

    for (cols, rows) in [(70, 22), (120, 36)] {
        for mouse in [false, true] {
            let scratch = support::sandbox()?;
            let root = scratch.path();
            offline_setup(root)?;
            let db = Database::open_in(&root.join("state/ktask-dev"))?;
            db.connection().execute(
                "UPDATE user_defaults SET delivery_mode='direct',planner_approval='review_required'",
                [],
            )?;
            let mut saved = service(root)?;
            let mut other = open_project(root, "other-project")?;
            other.set_storage_policy(other.retention_policy()?, 10, 2_097_152, 900)?;
            let mut models = saved.new_project_defaults()?;
            models[2] = claude("fallback");
            saved.save_new_project_defaults(&models)?;
            models[2] = claude("profile-review");
            saved.create_profile("Preset", &models)?;
            saved.set_default_profile(Some("Preset"))?;
            let repetitions = if cols == 70 { 32 } else { 11 };
            let cache = format!(
                "printf '%s' {} cache-command-tail",
                "keep build cache ".repeat(repetitions)
            );
            db.connection().execute(
                "UPDATE projects SET cache_maintenance_command=?1 WHERE id=?2",
                rusqlite::params![cache, saved.project_id],
            )?;

            let mut t = Terminal::open_real(BIN, root, cols, rows)?;
            t.screen("project open", |s| s.contains("No current task"))?;
            activate(&mut t, mouse, "9", "9 Config")?;
            t.screen("saved project switches", |s| {
                s.contains("Agent network: Off") && s.contains("Check before task: On")
            })?;
            t.send("\x1b[18~")?; // F7
            let paused_mouse = t.screen("session mouse disabled", |s| {
                s.contains("Mouse capture off") && s.contains("› Mouse: Enabled")
            })?;
            support::record("Saved mouse preference after F7", mouse, &paused_mouse);
            t.send("\x1b[18~")?;
            t.screen("capture restored", |s| s.contains("Mouse capture on"))?;

            for (name, text) in [
                ("Delivery", "Direct push · remote or base branch not set"),
                (
                    "Storage",
                    "Effective budget: 2097152 bytes · 900 files/directories",
                ),
            ] {
                let selected = select_setting(&mut t, mouse, name)?;
                assert!(selected.contains(text), "{selected}");
                support::record(name, mouse, &selected);
            }
            let open = |t: &mut Terminal| activate(t, mouse, "\r", "Enter Edit");
            select_setting(&mut t, mouse, "Project profile")?;
            open(&mut t)?;
            screen(&t, mouse, "< No profile for this project >")?;
            activate(&mut t, mouse, "\x1b", "Cancel")?;
            t.screen("profile closed", |s| {
                s.contains("› Project profile: None") && !s.contains("╭ Model profiles")
            })?;

            project_template_scope(
                &mut t,
                mouse,
                "Work categories",
                "New category",
                &["< 1. code (built-in, checks apply) >"],
                "Category code (built-in)",
            )?;
            project_template_scope(
                &mut t,
                mouse,
                "Review lens overrides",
                "New lens",
                &[
                    "< Project default lenses >",
                    "< 1. concurrency (built-in) >",
                ],
                "Lens concurrency (built-in)",
            )?;
            assert_eq!(
                saved.category("code")?.unwrap().category.scope,
                Scope::Project
            );
            assert_eq!(
                saved.lens("concurrency")?.unwrap().lens.scope,
                Scope::Project
            );
            assert_eq!(
                other.category("code")?.unwrap().category.scope,
                Scope::BuiltIn
            );
            assert_eq!(
                other.lens("concurrency")?.unwrap().lens.scope,
                Scope::BuiltIn
            );
            let cache = select_setting(&mut t, mouse, "Build cache")?;
            if cols == 70 {
                let last_detail_line = cache
                    .lines()
                    .skip_while(|line| !line.starts_with("│Build cache "))
                    .skip(1)
                    .take_while(|line| line.starts_with('│'))
                    .last();
                assert!(
                    last_detail_line
                        .is_some_and(|line| line.trim_end_matches('│').trim_end().ends_with('…'))
                        && !cache.contains("cache-command-tail"),
                    "{cache}"
                );
            } else {
                assert!(cache.contains("cache-command-tail"), "{cache}");
            }
            support::record("Build cache", mouse, &cache);
            activate(&mut t, mouse, "\x1b[C", "Defaults for new projects")?;
            t.screen("new project defaults scope", |s| {
                s.contains("› Agent network: Off") && s.contains("Git delivery mode: Direct push")
            })?;
            let profile_model = select_setting(&mut t, mouse, "Review model")?;
            assert!(
                profile_model.contains("claude/profile-review / high [profile Preset]")
                    && profile_model.contains(
                        "The profile supplies this value. The form edits the user fallback."
                    ),
                "{profile_model}"
            );
            support::record("Profile model explains fallback", mouse, &profile_model);
            open(&mut t)?;
            t.screen("fallback model editor", |s| {
                s.contains("╭ User defaults for new projects")
                    && field(s, "review provider/model").contains("claude/fallback")
            })?;
            t.send("\x01claude/new-fallback")?;
            t.screen("fallback model typed", |s| {
                field(s, "review provider/model").contains("claude/new-fallback")
            })?;
            activate(&mut t, mouse, "\x13", "Apply")?;
            t.screen("fallback saved", |s| {
                s.contains("User defaults saved")
                    && s.contains("› Review model: claude/profile-review / high [profile Preset]")
            })?;
            assert_eq!(saved.new_project_defaults()?[2], claude("new-fallback"));
            quit(&mut t)?;
        }
    }
    Ok(())
}

fn project_template_scope(
    t: &mut Terminal,
    mouse: bool,
    setting: &str,
    new: &str,
    choices: &[&str],
    built_in: &str,
) -> Result {
    let new_choice = format!("< {new} >");
    select_setting(t, mouse, setting)?;
    activate(t, mouse, "\r", "Enter Edit")?;
    t.screen("template list", |s| s.contains(&new_choice))?;
    activate(t, mouse, "\r", "Apply")?;
    let title = format!("╭ {new} ");
    let scope_selected = |s: &str| dfield(s, "Save in").contains("< Project scope >");
    let form = t.screen(new, |s| s.contains(&title) && scope_selected(s))?;
    support::record(new, mouse, &form);
    activate(t, mouse, "\x1b", "Cancel")?;
    t.screen("back on template setting", |s| {
        s.contains(&format!("› {setting}:")) && !s.contains(&title)
    })?;
    activate(t, mouse, "\r", "Enter Edit")?;
    t.screen("template list reopened", |s| s.contains(&new_choice))?;
    let mut current = new_choice.as_str();
    for &choice in choices {
        activate(t, mouse, " ", current)?;
        t.screen(choice, |s| s.contains(choice))?;
        current = choice;
    }
    activate(t, mouse, "\r", "Apply")?;
    let form = t.screen(built_in, |s| {
        s.contains(&format!("╭ {built_in}")) && scope_selected(s)
    })?;
    support::record(built_in, mouse, &form);
    activate(t, mouse, "\r", "Apply")?;
    t.screen("project override saved", |s| {
        s.contains(&format!("› {setting}: 1 project override"))
            && !s.contains(&format!("╭ {built_in}"))
    })?;
    Ok(())
}

fn codex(model: &str, effort: Option<&str>) -> Option<ModelConfig> {
    Some(ModelConfig {
        provider: "codex".into(),
        model: model.into(),
        effort: effort.map(Into::into),
    })
}

/// Clicks a form field, first paging to it when the short form does not show it.
fn click_field(t: &mut Terminal, label: &str) -> Result {
    if !t.current_screen().contains(label) {
        t.click("Fields +")?;
        t.screen(label, |s| s.contains(label))?;
    }
    t.click(label)
}

/// The brief's line for `role`, whole: the pane is wide enough for every role line.
fn brief_line<'a>(s: &'a str, role: &str) -> &'a str {
    let prefix = format!("{role}: ");
    s.lines()
        .find_map(|line| line.split('│').find(|cell| cell.starts_with(&prefix)))
        .map(str::trim_end)
        .unwrap_or_else(|| panic!("no {role} line in the brief:\n{s}"))
}

/// Current shows the executor the task pinned and the review, validation and remediation
/// models the project uses now, so a change to the defaults shows without a new revision.
#[test]
fn current_task_brief_shows_the_pinned_executor_and_current_defaults() -> Result {
    for (cols, rows) in [(70, 22), (110, 30)] {
        for mouse in [false, true] {
            let scratch = support::sandbox()?;
            let root = scratch.path();
            offline_setup(root)?;
            let mut setup = service(root)?;
            let blank = setup.project_overrides()?;
            let mut defaults = blank.clone();
            defaults[1] = codex("exec", Some("medium"));
            defaults[2] = codex("rev", Some("high"));
            // Validation has no effort; remediation has no model at all.
            defaults[3] = codex("val", None);
            setup.save_project_overrides(&blank, &defaults)?;
            let id = setup.create(
                &[ktask_rs_mk3::application::Definition {
                    title: "Models shown".into(),
                    goal: "Goal".into(),
                    criteria: vec!["Check".into()],
                    kind: ktask_rs_mk3::application::Kind::Ai,
                    category: None,
                    lenses: None,
                    models: setup.defaults()?,
                    attempt_limit: Some(3),
                    timeout_ms: None,
                    stage_timeout_ms: None,
                    check_runs: 1,
                }],
                None,
                true,
            )?[0];
            let mut t = Terminal::open_real(BIN, root, cols, rows)?;
            let first = screen_with_text(&t, mouse, "CURRENT MODELS", "Remediation: unconfigured")?;
            assert_eq!(
                brief_line(&first, "Execution"),
                "Execution: codex/exec / medium"
            );
            assert_eq!(brief_line(&first, "Review"), "Review: codex/rev / high");
            // An unset effort reads "none", as on every other screen.
            assert_eq!(
                brief_line(&first, "Validation"),
                "Validation: codex/val / none"
            );
            assert_eq!(
                brief_line(&first, "Remediation"),
                "Remediation: unconfigured"
            );

            // The owner changes the defaults in Configuration: the executor stays pinned.
            open(&mut t, mouse, "9", "9 Config", "Storage: task output")?;
            open(&mut t, mouse, "m", "m Defaults", "Project model defaults")?;
            if mouse {
                t.click("execution provider/model")?;
                t.send("\x01codex/newexec")?;
                t.screen("execution set", |s| {
                    field(s, "execution provider/model").contains("codex/newexec")
                })?;
                click_field(&mut t, "remediation provider/model")?;
                t.send("\x01codex/fix")?;
                t.screen("remediation model set", |s| {
                    field(s, "remediation provider/model").contains("codex/fix")
                })?;
                click_field(&mut t, "remediation effort")?;
                t.send("high")?;
            } else {
                // Planning model and effort come first, then two fields for each role.
                t.send("\t\t\x01codex/newexec\t\t\t\t\t\t\x01codex/fix\thigh")?;
            }
            t.screen("remediation set", |s| {
                field(s, "remediation effort").contains("high")
            })?;
            apply(&mut t, mouse)?;
            open(&mut t, mouse, "1", "1 Current", "Task brief")?;
            let changed = screen_with_text(
                &t,
                mouse,
                "DEFAULTS CHANGED",
                "Remediation: codex/fix / high",
            )?;
            assert!(changed.contains("Why: Missing project check"), "{changed}");
            assert_eq!(
                brief_line(&changed, "Execution"),
                "Execution: codex/exec / medium"
            );
            assert_eq!(
                brief_line(&changed, "Remediation"),
                "Remediation: codex/fix / high"
            );
            assert_eq!(service(root)?.task(id)?.unwrap().revisions.len(), 1);

            // Another writer, such as the CLI, changes them too.
            let saved = setup.project_overrides()?;
            let mut elsewhere = saved.clone();
            elsewhere[2] = codex("rev", Some("low"));
            setup.save_project_overrides(&saved, &elsewhere)?;
            screen_with_text(
                &t,
                mouse,
                "DEFAULTS CHANGED ELSEWHERE",
                "Review: codex/rev / low",
            )?;
            assert_eq!(service(root)?.task(id)?.unwrap().revisions.len(), 1);
            quit(&mut t)?;
        }
    }
    Ok(())
}

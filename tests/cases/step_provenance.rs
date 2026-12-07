//! Every attempt step records the ktask release and, for AI turns, the prompt template it
//! ran with, so runs before and after a harness or prompt change can be compared.
use super::*;
use std::collections::BTreeMap;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn run_queue(f: &Fixture) -> Result {
    let run = f.process().args(["run"]).output()?;
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    f.guardian_finished()
}

/// The prompt hash of each AI step of a finished task by role, after checking that every
/// step, checks included, names this release.
fn templates(f: &Fixture, task: &str) -> Result<BTreeMap<String, String>> {
    let shown = f.ok(&["show", task])?;
    assert_eq!(shown["status"], "succeeded", "{shown}");
    let steps = shown["attempts"][0]["steps"].as_array().unwrap();
    assert!(steps.iter().any(|step| step["role"] == "check"), "{shown}");
    let mut templates = BTreeMap::new();
    for step in steps {
        assert_eq!(step["ktask_version"], VERSION, "{step}");
        if step["role"] == "check" {
            assert!(step["prompt_hash"].is_null(), "{step}");
            continue;
        }
        let hash = step["prompt_hash"].as_str().expect("AI step hash");
        assert_eq!(hash.len(), 64, "{step}");
        templates.insert(step["role"].as_str().unwrap().to_owned(), hash.to_owned());
    }
    assert_eq!(
        templates.keys().collect::<Vec<_>>(),
        ["execution", "review", "validation"]
    );
    Ok(templates)
}

#[test]
fn show_reports_the_release_and_prompt_template_of_every_step() -> Result {
    let f = Fixture::new()?;
    f.provider("lens-flow")?;
    f.ok(&["lens", "defaults", "--set", "security"])?;
    f.add("First run")?;
    f.add("Second run")?;
    run_queue(&f)?;
    let first = templates(&f, "1")?;
    // Another task, attempt and session send the same templates.
    assert_eq!(templates(&f, "2")?, first);

    f.ok(&[
        "category",
        "save",
        "code",
        "--scope",
        "project",
        "--execution",
        "Edited execution template: {{title}} {{goal}} {{criteria}}\n{{context}}",
    ])?;
    f.ok(&[
        "lens",
        "save",
        "security",
        "--scope",
        "project",
        "--instructions",
        "Specialist review through the security lens, edited.\n{{context}}",
    ])?;
    f.add("After the template edits")?;
    run_queue(&f)?;
    let edited = templates(&f, "3")?;
    assert_ne!(edited["execution"], first["execution"]);
    assert_ne!(edited["review"], first["review"]);
    assert_eq!(edited["validation"], first["validation"]);

    let output = f.process().args(["show", "1"]).output()?;
    let text = String::from_utf8(output.stdout)?;
    for expected in [
        format!("check build · succeeded · ktask {VERSION}\n"),
        format!(
            "execution · succeeded · ktask {VERSION} · prompt {}\n",
            first["execution"]
        ),
        format!(
            "review (security lens) · succeeded · ktask {VERSION} · prompt {}\n",
            first["review"]
        ),
        format!(
            "validation · succeeded · ktask {VERSION} · prompt {}\n",
            first["validation"]
        ),
    ] {
        assert!(text.contains(&expected), "{expected}: {text}");
    }

    // A step recorded before these values existed has neither.
    f.db()?.connection().execute(
        "UPDATE attempt_steps SET ktask_version=NULL,prompt_hash=NULL WHERE task_id=1",
        [],
    )?;
    let shown = f.ok(&["show", "1"])?;
    for step in shown["attempts"][0]["steps"].as_array().unwrap() {
        assert_eq!(step.get("ktask_version"), Some(&Value::Null), "{step}");
        assert_eq!(step.get("prompt_hash"), Some(&Value::Null), "{step}");
    }
    let output = f.process().args(["show", "1"]).output()?;
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.contains("execution · succeeded · ktask unrecorded · prompt unrecorded\n"),
        "{text}"
    );
    f.no_scratch()?;
    Ok(())
}

//! A project as one file, to move it to another computer or to keep a copy.
use crate::{
    db::Db,
    engine,
    files::{self, Home, Project, Settings},
    git::Repo,
    process::capture,
    shutdown,
};
use anyhow::{Context, Result, bail};
use serde_yaml_ng::Value;
use std::{
    fs::{self, File},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::{Command, Stdio},
};

/// The branches of unfinished tasks.
pub const BUNDLE: &str = "work.bundle";
/// The settings, prompts, workflows and prepared tasks that were in effect without being the
/// project's own files. Archives of earlier versions have no such folder.
const INHERITED: &str = "inherited";
/// Those that were not in effect, because the project has its own: what a reset returns to. They
/// are apart because version 0.10.0 would put everything in `INHERITED` into effect.
const OVERRIDDEN: &str = "overridden";
/// The values read from each of `files::SETTINGS`, with those that the program supplied. Here too
/// `OVERRIDDEN` is a folder of its own.
const EFFECTIVE: &str = "effective";
const KEPT: [&str; 7] = [
    "project.yaml",
    "config.yaml",
    "memory.md",
    "prompts",
    "workflows",
    "tasks",
    // What a developer asked the Lead, and the answers.
    "mailbox",
];
const LOGS: [&str; 2] = ["artifacts", "runner.log"];

/// Writes the archive to a new file, or to standard output for `-`.
pub fn export(project: &Project, file: &str, logs: bool) -> Result<()> {
    let _still = engine::hold_still(project)?;
    let db = Db::open(project)?;
    let staging = project.dir.join("tmp/export");
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    let written = write(project, &db, &staging, file, logs);
    fs::remove_dir_all(&staging)?;
    written
}

fn write(project: &Project, db: &Db, staging: &Path, file: &str, logs: bool) -> Result<()> {
    db.conn.execute(
        "VACUUM INTO ?1",
        [staging.join("project.db").to_string_lossy()],
    )?;
    let repo = Repo::offline(project)?;
    if let Some(task) = db.next()?.filter(|t| t.state == "active") {
        repo.save_if_there(task.id)?;
    }
    repo.bundle(&staging.join(BUNDLE))?;
    for shared in project.shared()? {
        let folder = match shared.overridden {
            true => OVERRIDDEN,
            false => INHERITED,
        };
        let path = staging.join(folder).join(&shared.name);
        put(&path, &shared.text)?;
        if let Some(base) = shared.prompt_base {
            copy_prompt_base(&path, &base);
        }
        // Settings that are not in use here may be broken; then there are no values to tell.
        if shared.overridden
            && files::SETTINGS.contains(&shared.name.as_str())
            && let Ok(values) =
                files::effective(&shared.name, &String::from_utf8_lossy(&shared.text))
        {
            let text = serde_yaml_ng::to_string(&values)?;
            let file = staging.join(EFFECTIVE).join(OVERRIDDEN).join(&shared.name);
            put(&file, text.as_bytes())?;
        }
    }
    for name in files::SETTINGS {
        let values = files::effective(name, &project.read(name)?)
            .with_context(|| format!("The settings in {name} cannot be read"))?;
        let text = serde_yaml_ng::to_string(&values)?;
        put(&staging.join(EFFECTIVE).join(name), text.as_bytes())?;
    }
    let mut command = Command::new("tar");
    command.args(["--create", "--gzip", "--file", "-", "--directory"]);
    command.arg(staging).arg(".").arg("--directory");
    command.arg(&project.dir);
    let logs = LOGS.iter().filter(|_| logs);
    for name in KEPT.iter().chain(logs) {
        if project.dir.join(name).try_exists()? {
            command.arg(name);
        }
    }
    if file != "-" {
        // Logs can hold private things, so only the owner may read the file.
        let target = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(file)
            .with_context(|| format!("{file} cannot be created"))?;
        command.stdout(target);
    }
    let done = shutdown::wait_for(&project.home, &mut command.spawn()?);
    if file != "-" && !done.as_ref().is_ok_and(|status| status.success()) {
        // Half an archive must not pass for a backup.
        fs::remove_file(file)?;
    }
    if !done?.success() {
        bail!("The archive could not be written.");
    }
    Ok(())
}

fn put(file: &Path, text: &[u8]) -> Result<()> {
    fs::create_dir_all(file.parent().context("file has no folder")?)?;
    Ok(fs::write(file, text)?)
}

/// A record is useful when it travels, but a failed copy cannot prevent a transfer.
fn copy_prompt_base(prompt: &Path, base: &str) {
    let path = files::prompt_base_path(prompt);
    if put(&path, base.as_bytes()).is_err() {
        let _ = fs::remove_file(path);
    }
}

/// Adds the project in an archive and says so. `root` is the repository on this computer.
pub fn import(home: &Home, file: &str, root: &Path, name: &str) -> Result<String> {
    let root = root
        .canonicalize()
        .with_context(|| format!("{} does not exist", root.display()))?;
    capture(&root, "git", &["rev-parse", "--git-dir"])
        .with_context(|| format!("{} is not a Git repository", root.display()))?;
    let dir = home.new_project(name)?;
    let staging = home.0.join(format!("import-{}", std::process::id()));
    fs::create_dir_all(&staging)?;
    let added = unpack(home, file, &staging, &root)
        .and_then(|()| keep_values(&staging, &root))
        .and_then(|expected| {
            let kept = keep_settings(home, &staging)?;
            // Read as every run reads them, before the project has its name.
            if let Some(expected) = expected {
                expected.verify(&home.load(staging.clone())?)?;
            }
            Ok(kept)
        })
        .and_then(|kept| Ok((kept, fs::rename(&staging, &dir)?)));
    let kept = match added {
        Ok((kept, ())) => kept,
        Err(error) => {
            fs::remove_dir_all(&staging)?;
            return Err(error);
        }
    };
    home.project(name)?;
    Ok(match kept {
        0 => format!("{name} is imported."),
        n => format!(
            "{name} is imported. Settings files that it keeps, because those for all projects here are different: {n}."
        ),
    })
}

/// What the files in `files::SETTINGS` have to be read as here: as they were where the project
/// was exported, but with the repository on this computer.
struct Expected {
    config: Value,
    project: Value,
}

impl Expected {
    /// Fails unless the imported project will really work with these settings.
    fn verify(&self, project: &Project) -> Result<()> {
        // The project's own models come before those in config.yaml.
        let mut config = self.config.clone();
        if let (Some(models), Some(own)) = (
            config["models"].as_mapping_mut(),
            self.project["models"].as_mapping(),
        ) {
            models.extend(own.clone());
        }
        if serde_yaml_ng::to_value(&project.settings)? != self.project
            || serde_yaml_ng::to_value(project.config()?)? != config
        {
            bail!("The project's settings would be different on this computer.");
        }
        Ok(())
    }
}

/// Makes the settings in an archive say the same to this version as they said to the one that
/// exported them. Archives of earlier versions do not tell what that was.
fn keep_values(dir: &Path, root: &Path) -> Result<Option<Expected>> {
    let effective = dir.join(EFFECTIVE);
    if !effective.exists() {
        return Ok(None);
    }
    let keep = |name: &str, file: &Path, values: &Path| -> Result<Value> {
        let text = fs::read_to_string(file)?;
        let here = files::effective(name, &text)
            .with_context(|| format!("The archive's {name} is not valid"))?;
        let mut there: Value = serde_yaml_ng::from_str(&fs::read_to_string(values)?)?;
        if name == "project.yaml" {
            there["root"] = serde_yaml_ng::to_value(root)?;
        }
        let expected = known_here(&there, &here);
        if here != expected {
            fs::write(file, saying(name, &text, &expected)?)?;
        }
        Ok(expected)
    };
    let in_effect = |name: &str| {
        let own = dir.join(name);
        let file = match own.exists() {
            true => own,
            false => dir.join(INHERITED).join(name),
        };
        keep(name, &file, &effective.join(name))
    };
    let expected = Expected {
        config: in_effect("config.yaml")?,
        project: in_effect("project.yaml")?,
    };
    let overridden = Path::new(OVERRIDDEN).join("config.yaml");
    let values = effective.join(&overridden);
    if values.exists() {
        keep("config.yaml", &dir.join(overridden), &values)?;
    }
    fs::remove_dir_all(effective)?;
    Ok(Some(expected))
}

/// The values from `there` for the settings that this version has. One that only this version
/// has keeps its value from `here`.
fn known_here(there: &Value, here: &Value) -> Value {
    let (Some(old), Some(new)) = (there.as_mapping(), here.as_mapping()) else {
        return there.clone();
    };
    let value = |(key, here): (&Value, &Value)| {
        let value = old
            .get(key)
            .map_or(here.clone(), |old| known_here(old, here));
        (key.clone(), value)
    };
    Value::Mapping(new.iter().map(value).collect())
}

/// The owner's `text`, completed so that it is read as `expected`. Where that is not possible,
/// the expected settings written anew.
fn saying(name: &str, text: &str, expected: &Value) -> Result<String> {
    let mut omitted = Vec::new();
    find_omitted(
        // Only the reader of the settings decides what is valid.
        &serde_yaml_ng::from_str(text).unwrap_or_default(),
        expected,
        &files::effective(name, text)?,
        &mut Vec::new(),
        &mut omitted,
    );
    let mut completed = text.to_owned();
    for (path, value) in &omitted {
        completed = with_line(&completed, path, value)?;
    }
    [completed, serde_yaml_ng::to_string(expected)?]
        .into_iter()
        .find(|text| files::effective(name, text).is_ok_and(|read| read == *expected))
        .with_context(|| format!("The settings in {name} would be different on this computer."))
}

/// Lists, with its place, each setting that is not in `written` and is read here as something
/// else than `expected`.
fn find_omitted(
    written: &Value,
    expected: &Value,
    here: &Value,
    path: &mut Vec<String>,
    omitted: &mut Vec<(Vec<String>, Value)>,
) {
    for (key, value) in expected.as_mapping().into_iter().flatten() {
        let (Some(name), Some(here)) = (key.as_str(), here.get(key)) else {
            continue;
        };
        path.push(name.to_owned());
        if let Some(written) = written.get(key) {
            find_omitted(written, value, here, path, omitted);
        } else if value != here {
            omitted.push((path.clone(), value.clone()));
        }
        path.pop();
    }
}

/// Adds a line for a setting: at the end of the document, or first in the block that it belongs
/// to.
fn with_line(text: &str, path: &[String], value: &Value) -> Result<String> {
    let (name, block) = path.split_last().context("a setting has a name")?;
    let value = serde_json::to_string(value)?;
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let header = block.first().and_then(|block| {
        let header = format!("{block}:");
        lines.iter().position(|line| line.starts_with(&header))
    });
    match header {
        Some(at) => {
            let first = lines[at + 1..].iter().find(|line| {
                let line = line.trim_start();
                !line.is_empty() && !line.starts_with('#')
            });
            let indent = first.map_or(0, |line| line.len() - line.trim_start().len());
            lines.insert(at + 1, format!("{:indent$}{name}: {value}", ""));
        }
        None => {
            let end = lines.iter().position(|line| line.trim_end() == "...");
            let end = end.unwrap_or(lines.len());
            lines.insert(end, format!("{name}: {value}"));
        }
    }
    Ok(lines.join("\n") + "\n")
}

/// Lets the project work here as it did where it was exported, also after a reset. Where a text
/// for all projects is different here, by an edit or another version's default, the project keeps
/// the one it came with; the other projects are left alone. Returns the number of those files.
/// What the project overrides is always kept, since the text here may change before the reset.
fn keep_settings(home: &Home, dir: &Path) -> Result<usize> {
    let folders = [INHERITED, OVERRIDDEN].map(|folder| dir.join(folder));
    let mut shared = Vec::new();
    for folder in &folders {
        for name in files::texts_in(folder)? {
            let text = fs::read(folder.join(&name))?;
            let base = files::prompt_base(&name, Some(&folder.join(&name)));
            shared.push((name, text, base, folder.ends_with(OVERRIDDEN)));
        }
        if folder.exists() {
            fs::remove_dir_all(folder)?;
        }
    }
    let mut kept = 0;
    for (name, text, base, overridden) in shared {
        let here = home.text(&name)?;
        // The same settings can be written in different ways.
        let same = here.as_ref() == Some(&text)
            || files::SETTINGS.contains(&name.as_str())
                && here.is_some_and(|here| {
                    let values = |text| files::effective(&name, &String::from_utf8_lossy(text));
                    values(&here).is_ok_and(|here| values(&text).is_ok_and(|text| text == here))
                });
        let edited = home.0.join(&name);
        let here_base = files::prompt_base(&name, edited.exists().then_some(edited.as_path()));
        if overridden || !same || (base.is_some() && base != here_base) {
            let path = dir.join(files::IMPORTED).join(&name);
            put(&path, &text)?;
            if let Some(base) = base {
                copy_prompt_base(&path, &base);
            }
        }
        kept += usize::from(!same);
    }
    Ok(kept)
}

fn unpack(home: &Home, file: &str, dir: &Path, root: &Path) -> Result<()> {
    let source = if file == "-" {
        Stdio::inherit()
    } else {
        File::open(file)
            .with_context(|| format!("{file} cannot be read"))?
            .into()
    };
    let mut tar = Command::new("tar")
        .args(["--extract", "--gzip", "--no-same-owner", "--file", "-"])
        .arg("--directory")
        .arg(dir)
        .stdin(source)
        .spawn()?;
    let status = shutdown::wait_for(home, &mut tar)?;
    let settings = dir.join("project.yaml");
    if !status.success() || !settings.exists() || !dir.join("project.db").exists() {
        bail!("{file} is not an exported ktask-mk4 project.");
    }
    let root = serde_json::to_string(&root.to_string_lossy())?;
    let text: Vec<String> = fs::read_to_string(&settings)?
        .lines()
        .map(|line| match line.starts_with("root:") {
            true => format!("root: {root}"),
            false => line.to_owned(),
        })
        .collect();
    let text = text.join("\n") + "\n";
    // Refused here, before the project has its name.
    serde_yaml_ng::from_str::<Settings>(&text)
        .context("The archive's project.yaml is not valid")?;
    fs::write(&settings, text)?;
    // The providers keep their sessions on the other computer.
    let db = rusqlite::Connection::open(dir.join("project.db"))?;
    db.execute("UPDATE steps SET session=NULL", [])?;
    db.execute("DELETE FROM meta WHERE key='lead_session'", [])?;
    Ok(())
}

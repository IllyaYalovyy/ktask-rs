//! A project as one file, to move it to another computer or to keep a copy.
use crate::{
    db::Db,
    engine,
    files::{Home, Project, Settings},
    git::Repo,
    process::capture,
};
use anyhow::{Context, Result, bail};
use std::{
    fs::{self, File},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::{Command, Stdio},
};

/// The branches of unfinished tasks.
pub const BUNDLE: &str = "work.bundle";
const KEPT: [&str; 6] = [
    "project.yaml",
    "memory.md",
    "prompts",
    "workflows",
    "tasks",
    "artifacts",
];

/// Writes the archive to a new file, or to standard output for `-`.
pub fn export(project: &Project, file: &str, logs: bool) -> Result<()> {
    if engine::running(project) {
        bail!("Pause {} first.", project.name);
    }
    let _folder = engine::claim(project)?;
    // Tells whoever is refused meanwhile why.
    let exporting = File::create(project.dir.join("export.lock"))?;
    exporting.lock()?;
    let db = Db::open(project)?;
    let staging = project.dir.join("tmp/export");
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    db.conn.execute(
        "VACUUM INTO ?1",
        [staging.join("project.db").to_string_lossy()],
    )?;
    let repo = Repo::open(project)?;
    if let Some(task) = db.next()?.filter(|t| t.state == "active") {
        repo.save(task.id)?;
    }
    repo.bundle(&staging.join(BUNDLE))?;
    let mut command = Command::new("tar");
    command.args(["--create", "--gzip", "--file", "-", "--directory"]);
    command.arg(&staging).arg(".").arg("--directory");
    command.arg(&project.dir);
    for name in KEPT {
        if project.dir.join(name).exists() && (logs || name != "artifacts") {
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
    let done = command.status()?.success();
    fs::remove_dir_all(&staging)?;
    if !done {
        bail!("The archive could not be written.");
    }
    Ok(())
}

/// Adds the project in an archive. `root` is the repository on this computer.
pub fn import(home: &Home, file: &str, root: &Path, name: &str) -> Result<Project> {
    let root = root
        .canonicalize()
        .with_context(|| format!("{} does not exist", root.display()))?;
    capture(&root, "git", &["rev-parse", "--git-dir"])
        .with_context(|| format!("{} is not a Git repository", root.display()))?;
    let dir = home.new_project(name)?;
    let staging = home.0.join(format!("import-{}", std::process::id()));
    fs::create_dir_all(&staging)?;
    let unpacked = unpack(file, &staging, &root);
    if let Err(error) = unpacked.and_then(|()| Ok(fs::rename(&staging, &dir)?)) {
        fs::remove_dir_all(&staging)?;
        return Err(error);
    }
    home.project(name)
}

fn unpack(file: &str, dir: &Path, root: &Path) -> Result<()> {
    let source = if file == "-" {
        Stdio::inherit()
    } else {
        File::open(file)
            .with_context(|| format!("{file} cannot be read"))?
            .into()
    };
    let status = Command::new("tar")
        .args(["--extract", "--gzip", "--no-same-owner", "--file", "-"])
        .arg("--directory")
        .arg(dir)
        .stdin(source)
        .status()?;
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

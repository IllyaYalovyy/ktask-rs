//! Pair once at the terminal. Every screen and runner can then start the same independent
//! listener. Only the process holding telegram.lock may contact Telegram.
use super::{Bot, Settings, database, listen, sender};
use crate::{db::now, files::Home, shutdown};
use anyhow::{Context, Result, bail, ensure};
use crossterm::{
    event::{self, Event, KeyCode, KeyModifiers},
    terminal,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File, TryLockError},
    io::{self, IsTerminal, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const PRIVATE: &str = "telegram-private";

/// Always mounted over inside the sandbox, including for a not yet paired installation.
pub fn private(home: &Home) -> Result<PathBuf> {
    let path = home.0.join(PRIVATE);
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&path)?;
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "The Telegram folder must be a directory."
    );
    Ok(path)
}

#[derive(Serialize, Deserialize)]
struct Connection {
    token: String,
    port: Option<u16>,
}

fn saved(home: &Home) -> PathBuf {
    home.0.join(PRIVATE).join("connection")
}

fn lock(home: &Home) -> Result<Option<File>> {
    let lock = File::create(home.0.join("telegram.lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Do not block a TUI on the network or on another TUI starting the bot.
pub fn autostart(home: &Home) {
    if saved(home).is_file()
        && let Err(error) = start(home)
    {
        eprintln!("Telegram could not start. {error:#}");
    }
}

fn start(home: &Home) -> Result<()> {
    if lock(home)?.is_none() || shutdown::asked(home) {
        return Ok(());
    }
    let log = File::options()
        .mode(0o600)
        .create(true)
        .append(true)
        .open(home.0.join("telegram.log"))?;
    let mut child = Command::new("setsid")
        .arg(std::env::current_exe()?)
        .arg("__telegram")
        .env("KTASK_MK4_HOME", &home.0)
        .current_dir(&home.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()?;
    // Return once shutdown can see the listener. Never wait for a Telegram response.
    shutdown::wait_until(home, || {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "Telegram could not start. Check telegram.log."
            );
            return Ok(Some(()));
        }
        Ok(shutdown::knows(home, child.id()).then_some(()))
    })?;
    thread::spawn(move || child.wait());
    Ok(())
}

pub fn background(home: &Home) -> Result<()> {
    // Concurrent starts are harmless. The losing process exits before even calling getMe.
    let Some(_lock) = lock(home)? else {
        return Ok(());
    };
    let path = saved(home);
    if !path.is_file() {
        return Ok(());
    }
    ensure!(
        path.symlink_metadata()?.is_file() && path.metadata()?.permissions().mode() & 0o077 == 0,
        "The saved Telegram token must be private. Run telegram off, then telegram setup."
    );
    let connection: Connection = serde_json::from_slice(&fs::read(&path)?)
        .ok()
        .context("Cannot read the saved bot token. Run telegram off, then telegram setup.")?;
    while !shutdown::asked(home) && path.is_file() {
        match Bot::connect(&connection.token, connection.port) {
            Ok(bot) => return listen(home, bot, false),
            Err(error) => eprintln!("Telegram could not connect. {error:#}"),
        }
        let start = Instant::now();
        while !shutdown::asked(home) && start.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(200));
        }
    }
    Ok(())
}

pub fn off(home: &Home) -> Result<()> {
    if saved(home).exists() {
        fs::remove_file(saved(home))?;
    }
    shutdown::disconnect_telegram(home)?;
    println!("Telegram is off. The saved token has been removed.");
    Ok(())
}

fn input(home: &Home, prompt: &str) -> Result<String> {
    print!("{prompt} ");
    io::stdout().flush()?;
    let read = thread::spawn(|| {
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        Ok::<_, io::Error>(line.trim().to_owned())
    });
    shutdown::wait_until(home, || Ok(read.is_finished().then_some(())))?;
    Ok(read.join().expect("reading a line")?)
}

fn token(home: &Home) -> Result<String> {
    if !io::stdin().is_terminal() {
        return input(home, "BotFather token:");
    }
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            terminal::disable_raw_mode().ok();
            println!();
        }
    }
    terminal::enable_raw_mode()?;
    let _restore = Restore;
    print!("Paste the token from @BotFather and press Enter (hidden): ");
    io::stdout().flush()?;
    let mut token = String::new();
    while !shutdown::asked(home) {
        if !event::poll(Duration::from_millis(200))? {
            continue;
        }
        if let Event::Key(key) = event::read()? {
            match key.code {
                KeyCode::Esc => break,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                KeyCode::Enter => return Ok(token.trim().into()),
                KeyCode::Backspace => {
                    token.pop();
                }
                KeyCode::Char(c) => token.push(c),
                _ => {}
            }
        }
    }
    bail!("Setup stopped.")
}

fn projects(home: &Home) -> Result<BTreeMap<String, String>> {
    let available = home.projects()?.usable;
    ensure!(
        !available.is_empty(),
        "Register a project with ktask-mk4 init first."
    );
    for (i, p) in available.iter().enumerate() {
        println!("  {}. {}", i + 1, p.name);
    }
    let selected = if available.len() == 1 {
        vec![1]
    } else {
        let answer = input(
            home,
            "Which projects should this chat see? Enter numbers separated by spaces or all:",
        )?;
        if answer == "all" {
            (1..=available.len()).collect()
        } else {
            answer
                .split_whitespace()
                .map(str::parse::<usize>)
                .collect::<Result<Vec<_>, _>>()?
        }
    };
    let mut names = BTreeMap::new();
    for n in selected
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
    {
        ensure!(
            (1..=available.len()).contains(&n),
            "Choose a project number from the list."
        );
        let name = &available[n - 1].name;
        let mut alias: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        while names.contains_key(&alias) {
            alias.push_str(&format!("-{n}"));
        }
        names.insert(alias, name.clone());
    }
    ensure!(!names.is_empty(), "Choose at least one project.");
    Ok(names)
}

/// A fresh challenge ties a specific message to this terminal. Seeing arbitrary chat
/// traffic never grants anyone access. A channel may only be a report destination.
fn pair(home: &Home, bot: &mut Bot, next: &mut i64, channel: bool) -> Result<Value> {
    let mut random = [0; 6];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let code = random
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let command = format!("/pair@{} {code}", bot.name);
    if channel {
        println!("Publish this as a new post in the reports channel within five minutes:");
    } else {
        println!(
            "Send this from your own account in the group or private bot chat within five minutes:"
        );
    }
    println!("{command}");
    io::stdout().flush()?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(300) && !shutdown::asked(home) {
        for update in bot.updates(*next, true)? {
            let id = update["update_id"]
                .as_i64()
                .context("Missing Telegram update ID.")?;
            if id < *next {
                continue;
            }
            *next = id + 1;
            let msg = &update[if channel { "channel_post" } else { "message" }];
            if msg["text"].as_str().map(str::trim) != Some(command.as_str())
                || !msg["forward_origin"].is_null()
            {
                continue;
            }
            if channel && msg["chat"]["type"] == "channel" || !channel && sender(msg).is_some() {
                return Ok(msg.clone());
            }
        }
    }
    bail!("Pairing stopped. Check that the bot is in the chat and try telegram setup again.")
}

fn label(object: &Value) -> String {
    let name = object["title"]
        .as_str()
        .or_else(|| object["first_name"].as_str())
        .unwrap_or("Private chat");
    let username = object["username"]
        .as_str()
        .map(|u| format!(" (@{u})"))
        .unwrap_or_default();
    format!("{name}{username}").escape_debug().to_string()
}

pub fn setup(home: &Home, channel: bool, port: Option<u16>) -> Result<()> {
    ensure!(
        !saved(home).exists(),
        "Telegram is already connected. To replace the connection, run ktask-mk4 telegram off first."
    );
    let guard = lock(home)?.context("Telegram is already running or being set up here.")?;
    let connection = Connection {
        token: token(home)?,
        port,
    };
    let mut bot = Bot::connect(&connection.token, port)?;
    println!(
        "Connected to @{}. Add it to your group if you haven't yet.",
        bot.name
    );
    let projects = projects(home)?;
    let mut next = 0;
    let message = pair(home, &mut bot, &mut next, false)?;
    let chat = message["chat"]["id"].as_i64().context("Missing chat ID.")?;
    let owner = sender(&message).context("Send the pairing message as yourself.")?;
    let reports = if channel {
        let post = pair(home, &mut bot, &mut next, true)?;
        println!("Reports channel: {}", label(&post["chat"]));
        Some(post["chat"]["id"].as_i64().context("Missing channel ID.")?)
    } else {
        None
    };
    println!(
        "{} can direct work in {}.",
        label(&message["from"]),
        label(&message["chat"])
    );
    for (alias, name) in &projects {
        println!("  {alias} → {name}");
    }
    let config = home.0.join("telegram.yaml");
    if config.exists() {
        println!("This replaces the existing telegram.yaml settings.");
    }
    let confirm = input(
        home,
        "Is this your account and the right chat? Type yes to share these projects:",
    )?;
    ensure!(
        confirm.eq_ignore_ascii_case("yes"),
        "Setup canceled. Nothing was shared."
    );
    let settings = Settings {
        bot: bot.name.clone(),
        chat,
        owners: vec![owner],
        projects,
        reports,
    };
    let db = database(home, &bot)?;
    // Ignore commands sent before the owner paired. Old replies belong to the old connection.
    db.execute_batch("DELETE FROM replies; DELETE FROM reports;")?;
    db.execute(
        "INSERT OR REPLACE INTO cursor VALUES (1,?1,?2)",
        [next, now()],
    )?;
    let dir = private(home)?;
    let temporary = dir.join("settings.new");
    fs::write(&temporary, serde_yaml_ng::to_string(&settings)?)?;
    fs::rename(temporary, config)?;
    let path = dir.join("connection.new");
    // A setup interrupted during a previous write may have left its temporary file.
    if path.try_exists()? {
        fs::remove_file(&path)?;
    }
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(&serde_json::to_vec(&connection)?)?;
    file.sync_all()?;
    fs::rename(path, saved(home))?;
    drop(guard);
    start(home)?;
    println!(
        "Telegram is on. Send /projects@{} to see the shared projects.",
        bot.name
    );
    Ok(())
}

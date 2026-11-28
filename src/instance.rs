mod tui_shutdown;

pub(crate) use tui_shutdown::{TuiSession, TuiShutdown};

use std::{env, io, path::PathBuf};

/// Fixed by the executable's entry point, never by cwd, filename, profile, or environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instance {
    Development,
    Production,
}

impl Instance {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Development => "ktask-dev",
            Self::Production => "ktask",
        }
    }

    /// Package version followed by the instance, e.g. `0.1.1 (ktask-dev)`.
    pub const fn version(self) -> &'static str {
        match self {
            Self::Development => concat!(env!("CARGO_PKG_VERSION"), " (ktask-dev)"),
            Self::Production => concat!(env!("CARGO_PKG_VERSION"), " (ktask)"),
        }
    }

    pub fn paths(self) -> io::Result<Paths> {
        let home = || {
            absolute_env("HOME")?
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))
        };
        let base = |variable, fallback: &str| -> io::Result<PathBuf> {
            absolute_env(variable)?.map_or_else(|| Ok(home()?.join(fallback)), Ok)
        };
        let state = base("XDG_STATE_HOME", ".local/state")?.join(self.name());
        Ok(Paths {
            config: base("XDG_CONFIG_HOME", ".config")?.join(self.name()),
            cache: base("XDG_CACHE_HOME", ".cache")?.join(self.name()),
            data: base("XDG_DATA_HOME", ".local/share")?.join(self.name()),
            runtime: absolute_env("XDG_RUNTIME_DIR")?
                .map_or_else(|| state.join("run"), |dir| dir.join(self.name())),
            state,
            executable: env::current_exe()?,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub config: PathBuf,
    pub state: PathBuf,
    pub cache: PathBuf,
    pub data: PathBuf,
    pub runtime: PathBuf,
    pub executable: PathBuf,
}

impl Paths {
    /// The `--paths` listing: one tab-separated `label<TAB>value` line each.
    pub fn text(&self, instance: Instance) -> String {
        let mut text = format!("instance\t{}\n", instance.name());
        for (label, path) in [
            ("executable", &self.executable),
            ("config", &self.config),
            ("state", &self.state),
            ("cache", &self.cache),
            ("data", &self.data),
            ("runtime", &self.runtime),
        ] {
            text.push_str(&format!("{label}\t{}\n", path.display()));
        }
        text
    }
}

fn absolute_env(variable: &str) -> io::Result<Option<PathBuf>> {
    match env::var_os(variable).filter(|value| !value.is_empty()) {
        Some(value) => {
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{variable} must be an absolute path"),
                ));
            }
            Ok(Some(path))
        }
        None => Ok(None),
    }
}

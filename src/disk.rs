//! How full a disk is, counted as `df` counts it.
use crate::text;
use anyhow::{Context, Result};
use std::{fmt, path::Path};

pub struct Disk {
    /// The share in use of the space that can be used, rounded up.
    pub used_percent: u64,
    free: u64,
    size: u64,
}

/// The disk that `path` is on.
pub fn of(path: &Path) -> Result<Disk> {
    let found = nix::sys::statvfs::statvfs(path)
        .with_context(|| format!("The disk with {} cannot be looked at", path.display()))?;
    let unit = found.fragment_size();
    let used = found.blocks() - found.blocks_free();
    let usable = used + found.blocks_available();
    Ok(Disk {
        used_percent: (used * 100).div_ceil(usable.max(1)),
        free: found.blocks_available() * unit,
        size: found.blocks() * unit,
    })
}

impl fmt::Display for Disk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}% full, {} free of {}",
            self.used_percent,
            text::bytes(self.free),
            text::bytes(self.size)
        )
    }
}

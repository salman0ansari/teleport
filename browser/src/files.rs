//! Limit the single-file path to an explicit, regular file. Avoid following
//! symlinks at any component and reserve the link file via create_new.
use anyhow::{Context, Result, bail, ensure};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use std::{
    ffi::OsString,
    io::{Read, Write},
    path::{Path, PathBuf},
};

fn parent(path: &Path) -> Result<(Dir, OsString)> {
    use std::path::Component::*;
    let absolute = std::path::absolute(path)?;
    let mut parts = absolute.components().peekable();
    let Some(Normal(base)) = parts.next_back() else {
        bail!("a file path is required")
    };
    let mut anchor = PathBuf::new();
    while let Some(part @ (RootDir | Prefix(_))) = parts.peek().copied() {
        anchor.push(part);
        parts.next();
    }
    ensure!(anchor.has_root(), "expected an absolute path");
    let mut dir = Dir::open_ambient_dir(anchor, ambient_authority())?;
    let mut parents = Vec::new();
    for part in parts {
        match part {
            Normal(name) => {
                let sub = dir.open_dir_nofollow(name)?;
                parents.push(dir);
                dir = sub;
            }
            ParentDir => {
                if let Some(up) = parents.pop() {
                    dir = up;
                }
            }
            CurDir => {}
            _ => bail!("unexpected root in path"),
        }
    }
    Ok((dir, base.to_owned()))
}

pub fn read(path: &Path, limit: usize, private: bool) -> Result<Vec<u8>> {
    let (dir, base) = parent(path)?;
    ensure!(
        dir.symlink_metadata(&base)?.is_file(),
        "expected a regular, non-link file"
    );
    let file = dir.open_with(
        &base,
        OpenOptions::new().read(true).follow(FollowSymlinks::No),
    )?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= limit as u64,
        "not a file or exceeds byte budget"
    );
    if private {
        #[cfg(unix)]
        {
            use cap_std::fs::PermissionsExt;
            ensure!(
                meta.permissions().mode() & 0o077 == 0,
                "TLS key must be private (chmod 600)"
            );
        }
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len(),
        "file changed while preparing"
    );
    Ok(bytes)
}

pub fn write_link(path: &Path, url: &str) -> Result<()> {
    let (dir, base) = parent(path)?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = dir
        .open_with(base, &opts)
        .context("choose an unused --link-file in a private folder")?;
    writeln!(file, "{url}")?;
    file.sync_all()?;
    Ok(())
}

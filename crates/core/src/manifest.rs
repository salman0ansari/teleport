//! A manifest pins the exact bytes selected before the ticket was issued.
//! Requests are numeric indexes only; peers can never request arbitrary paths.
use crate::Summary;
use anyhow::{Context, Result, ensure};
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, File, OpenOptions},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) const CHUNK: usize = 1024 * 1024;
pub(crate) const MAX_MANIFEST: usize = 16 * 1024 * 1024;
pub(crate) const CACHE: &str = ".teleport-partials";
const MAX_ENTRIES: usize = 65536;
const MAX_DEPTH: usize = 64;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub name: String,
    /// Directories have no byte length, even when empty.
    pub size: Option<u64>,
    pub hashes: Vec<String>,
}
impl Entry {
    pub fn chunk(&self, n: usize) -> Result<(&str, usize)> {
        let hash = self.hashes.get(n).context("unknown chunk")?;
        let remaining = self
            .size
            .context("not a file")?
            .checked_sub(n as u64 * CHUNK as u64)
            .context("invalid chunk offset")?;
        Ok((hash, remaining.min(CHUNK as u64) as usize))
    }
}

pub(crate) struct Export {
    pub entries: Vec<Entry>,
    roots: Vec<Arc<Dir>>,
    estimate: usize,
}
impl Export {
    pub fn prepare(paths: Vec<PathBuf>) -> Result<Self> {
        let mut export = Self {
            entries: vec![],
            roots: vec![],
            estimate: 0,
        };
        for path in paths {
            let path = std::path::absolute(path)?;
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("choose a named, UTF-8 file or directory")?;
            let parent = path.parent().context("cannot share a filesystem root")?;
            let root = Arc::new(ambient_dir(parent, false)?);
            export.walk(root.clone(), &root, name, name.to_owned())?;
        }
        Ok(export)
    }
    fn walk(&mut self, root: Arc<Dir>, parent: &Dir, base: &str, name: String) -> Result<()> {
        validate_name(&name)?;
        ensure!(self.entries.len() < MAX_ENTRIES, "too many entries");
        let meta = parent.symlink_metadata(base)?;
        ensure!(
            meta.is_dir() || meta.is_file(),
            "only regular files and directories can be sent: {name}"
        );
        let size = meta.is_file().then_some(meta.len());
        let count = size.unwrap_or(0).div_ceil(CHUNK as u64);
        let estimate = name.len() as u64 + 64 + 67 * count;
        ensure!(
            estimate + self.estimate as u64 <= MAX_MANIFEST as u64,
            "share exceeds manifest size budget"
        );
        self.estimate += estimate as usize;
        let mut hashes = Vec::with_capacity(count as usize);
        if let Some(size) = size {
            let mut src = open_regular(parent, base)?;
            let mut buf = vec![0; size.min(CHUNK as u64) as usize];
            let mut left = size;
            while left > 0 {
                let take = left.min(CHUNK as u64) as usize;
                src.read_exact(&mut buf[..take])?;
                hashes.push(blake3::hash(&buf[..take]).to_hex().to_string());
                left -= take as u64;
            }
            ensure!(src.read(&mut [0])? == 0, "file changed while preparing");
        }
        self.entries.push(Entry {
            name: name.clone(),
            size,
            hashes,
        });
        self.roots.push(root.clone());
        if meta.is_dir() {
            let sub = parent.open_dir_nofollow(base)?;
            let mut children = sub
                .entries()?
                .take(MAX_ENTRIES + 1)
                .map(|f| {
                    f?.file_name()
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("non-UTF-8 filename"))
                })
                .collect::<Result<Vec<_>>>()?;
            ensure!(children.len() <= MAX_ENTRIES, "too many entries");
            children.sort_unstable();
            for child in children {
                self.walk(root.clone(), &sub, &child, format!("{name}/{child}"))?;
            }
        }
        Ok(())
    }
    pub fn read(&self, index: usize, n: usize) -> Result<Vec<u8>> {
        let entry = self.entries.get(index).context("unknown entry")?;
        let (expected, len) = entry.chunk(n)?;
        let (dir, base) = parent_of(&self.roots[index], &entry.name)?;
        let mut file = open_regular(&dir, base)?;
        file.seek(SeekFrom::Start(n as u64 * CHUNK as u64))?;
        let mut buf = vec![0; len];
        file.read_exact(&mut buf)?;
        // Never release bytes from a replacement file, even under a rename race.
        ensure!(matches_hash(&buf, expected), "source data changed");
        Ok(buf)
    }
}

pub(crate) fn matches_hash(data: &[u8], expected: &str) -> bool {
    blake3::hash(data).to_hex().as_str() == expected
}

pub(crate) fn summarize(entries: &[Entry]) -> Result<Summary> {
    ensure!(
        (1..=MAX_ENTRIES).contains(&entries.len()),
        "invalid manifest size"
    );
    let mut seen = HashSet::new();
    let mut dirs = HashSet::new();
    let mut summary = Summary {
        files: 0,
        bytes: 0,
        names: Vec::new(),
    };
    for e in entries {
        validate_name(&e.name)?;
        ensure!(
            seen.insert(e.name.to_lowercase()),
            "duplicate or case-conflicting name"
        );
        if let Some((parent, _)) = e.name.rsplit_once('/') {
            ensure!(dirs.contains(parent), "missing parent directory");
        } else {
            summary.names.push(e.name.clone());
        }
        if let Some(size) = e.size {
            ensure!(
                size.div_ceil(CHUNK as u64) == e.hashes.len() as u64,
                "invalid chunk count"
            );
            for hash in &e.hashes {
                ensure!(
                    hash.len() == 64
                        && hash
                            .bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                    "invalid BLAKE3 digest"
                );
            }
            summary.files += 1;
            summary.bytes = summary.bytes.checked_add(size).context("size overflow")?;
        } else {
            ensure!(e.hashes.is_empty(), "directories cannot contain chunk data");
            dirs.insert(e.name.as_str());
        }
    }
    Ok(summary)
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        name.len() <= 4096 && name.split('/').count() <= MAX_DEPTH,
        "path too long"
    );
    for component in name.split('/') {
        ensure!(
            !component.is_empty()
                && component.len() <= 255
                && !component.ends_with(['.', ' '])
                && !component.eq_ignore_ascii_case(CACHE),
            "invalid path component"
        );
        ensure!(
            !component
                .chars()
                .any(|c| c.is_control() || "\\:*?\"<>|".contains(c)),
            "unsafe filename"
        );
        let base = component
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        ensure!(
            !matches!(
                base.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ),
            "reserved filename"
        );
        if let Some(suffix) = base
            .strip_prefix("COM")
            .or_else(|| base.strip_prefix("LPT"))
        {
            ensure!(
                !matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                ),
                "reserved filename"
            );
        }
    }
    Ok(())
}

/// Local user-selected base. Open each directory component without following
/// links; subsequent operations are relative to capabilities, never joined
/// to a remote-controlled absolute path.
pub(crate) fn ambient_dir(path: &Path, create: bool) -> Result<Dir> {
    let absolute = std::path::absolute(path)?;
    use std::path::Component::*;
    let mut parts = absolute.components().peekable();
    let mut anchor = PathBuf::new();
    while let Some(part @ (RootDir | Prefix(_))) = parts.peek().copied() {
        anchor.push(part);
        parts.next();
    }
    ensure!(anchor.has_root(), "expected an absolute directory");
    let mut dir = Dir::open_ambient_dir(anchor, ambient_authority())?;
    let mut ancestors = vec![];
    for part in parts {
        match part {
            CurDir => {}
            ParentDir => {
                if let Some(up) = ancestors.pop() {
                    dir = up;
                }
            }
            Normal(s) => {
                if create
                    && let Err(e) = dir.create_dir(s)
                    && e.kind() != std::io::ErrorKind::AlreadyExists
                {
                    return Err(e.into());
                }
                let child = dir.open_dir_nofollow(s).with_context(|| {
                    format!(
                        "not an accessible, non-link directory: {}",
                        s.to_string_lossy()
                    )
                })?;
                ancestors.push(dir);
                dir = child;
            }
            RootDir | Prefix(_) => anyhow::bail!("unexpected root in local path"),
        }
    }
    Ok(dir)
}
pub(crate) fn parent_of<'a>(root: &Dir, name: &'a str) -> Result<(Dir, &'a str)> {
    let mut parent = root.try_clone()?;
    let mut components = name.split('/');
    let base = components.next_back().context("empty name")?;
    for part in components {
        parent = parent.open_dir_nofollow(part)?;
    }
    Ok((parent, base))
}
pub(crate) fn open_regular(dir: &Dir, base: &str) -> Result<File> {
    ensure!(
        dir.symlink_metadata(base)?.is_file(),
        "expected regular file"
    );
    let file = dir.open_with(
        base,
        OpenOptions::new().read(true).follow(FollowSymlinks::No),
    )?;
    ensure!(file.metadata()?.is_file(), "expected regular file");
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_nonportable_and_escaping_paths() {
        for bad in [
            "",
            "/etc",
            "..",
            "./name",
            "a/../b",
            "a//b",
            "a/",
            "a\\b",
            "x:y",
            "CON.txt",
            "com1.TXT",
            "lpt²",
            "x.",
            "x ",
            ".TELEPORT-PARTIALS",
            "nul",
            "x\0y",
            "x\ny",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_name("फ़ोल्डर/प्रपत्र 1.pdf").is_ok());
    }
    #[test]
    fn validates_tree_order_digests_and_count() {
        let entry = |name: &str, size: Option<u64>| Entry {
            name: name.into(),
            size,
            hashes: vec![],
        };
        assert!(summarize(&[entry("a/b", Some(0))]).is_err());
        assert!(summarize(&[entry("a", None), entry("A", Some(0))]).is_err());
        assert!(summarize(&[entry("huge", Some(u64::MAX))]).is_err());
        assert!(
            summarize(&[Entry {
                name: "a".into(),
                size: Some(1),
                hashes: vec!["../".into()]
            }])
            .is_err()
        );
    }
}

use crate::{
    Options, Progress, Summary,
    manifest::{CACHE, Entry, ambient_dir, matches_hash, open_regular, parent_of, summarize},
    transport::{Pacer, Peer, random_key},
};
use anyhow::{Context, Result, bail, ensure};
use cap_fs_ext::DirExt;
use cap_std::fs::{Dir, DirBuilder, OpenOptions};
use std::{
    io::{ErrorKind, Read, Write},
    path::PathBuf,
    sync::Arc,
};
use tokio::task::{JoinSet, spawn_blocking};

fn private_dir(parent: &Dir, name: &str) -> Result<Dir> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use cap_std::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match parent.create_dir_with(name, &builder) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    Ok(parent.open_dir_nofollow(name)?)
}
fn preflight(dir: &Dir, names: &[String]) -> Result<()> {
    for name in names {
        match dir.symlink_metadata(name) {
            Ok(_) => bail!("destination already exists: {name}"),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
/// The cache consists solely of verified data chunks. Each successful
/// publication is a new hard link, never a truncate/replace operation.
fn publish(
    dir: &Dir,
    base: &str,
    mut write: impl FnMut(&mut cap_std::fs::File) -> Result<()>,
) -> Result<()> {
    let tmp = format!(".teleport-{}.tmp", blake3::hash(&random_key()?).to_hex());
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = dir.open_with(&tmp, &opts)?;
    let result = (|| {
        write(&mut f)?;
        f.sync_all()?;
        drop(f);
        dir.hard_link(&tmp, dir, base)?;
        Ok(())
    })();
    let _ = dir.remove_file(&tmp);
    result
}
fn read_chunk(cache: &Dir, hash: &str, len: usize) -> Result<Option<Vec<u8>>> {
    let meta = match cache.symlink_metadata(hash) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(meta.is_file(), "refusing non-file cache entry");
    if meta.len() != len as u64 {
        return Ok(None);
    }
    let mut data = Vec::with_capacity(len);
    open_regular(cache, hash)?
        .take(len as u64 + 1)
        .read_to_end(&mut data)?;
    Ok((data.len() == len && matches_hash(&data, hash)).then_some(data))
}
struct Job {
    peer: Peer,
    cache: Arc<Dir>,
    entries: Vec<Entry>,
    pace: Pacer,
}
impl Job {
    async fn transfer(self: Arc<Self>, i: usize, n: usize) -> Result<(u64, bool)> {
        let (hash, len) = self.entries[i].chunk(n)?;
        let check = self.clone();
        let reused = spawn_blocking(move || -> Result<_> {
            let hash = &check.entries[i].hashes[n];
            Ok(read_chunk(&check.cache, hash, len)?.is_some())
        })
        .await??;
        if !reused {
            self.pace.charge(len).await;
            let bytes = self
                .peer
                .fetch(i as u32, n as u32, len)
                .await
                .context("chunk transfer failed; resume to reuse verified chunks")?;
            ensure!(
                bytes.len() == len && matches_hash(&bytes, hash),
                "chunk integrity check failed"
            );
            let save = self.clone();
            spawn_blocking(move || -> Result<()> {
                let hash = &save.entries[i].hashes[n];
                // Identical chunks may be requested concurrently. If another
                // worker won publication, verify its result rather than replace.
                if let Err(e) = publish(&save.cache, hash, |file| Ok(file.write_all(&bytes)?))
                    && read_chunk(&save.cache, hash, len)?.is_none()
                {
                    return Err(e.context("cache collision; check the partial directory"));
                }
                Ok(())
            })
            .await??;
        }
        Ok((len as u64, reused))
    }
}
fn assemble(job: &Job, dir: &Dir, names: &[String]) -> Result<()> {
    preflight(dir, names)?;
    for entry in &job.entries {
        let (parent, base) = parent_of(dir, &entry.name)?;
        if entry.size.is_none() {
            parent.create_dir(base)?;
            continue;
        }
        publish(&parent, base, |out| {
            for n in 0..entry.hashes.len() {
                let (hash, len) = entry.chunk(n)?;
                let data = read_chunk(&job.cache, hash, len)?
                    .context("cached chunk missing or corrupt")?;
                out.write_all(&data)?;
            }
            Ok(())
        })?;
    }
    // Keep the cache on interruption, but don't permanently duplicate files.
    for entry in &job.entries {
        for hash in &entry.hashes {
            let _ = job.cache.remove_file(hash);
        }
    }
    Ok(())
}
/// Download into a directory, emitting cumulative verified chunk progress.
/// A returned Ok means all files are assembled. No existing target is replaced.
/// Cancellation while fetching leaves already verified chunks for another run.
pub async fn receive(
    ticket: &str,
    destination: PathBuf,
    options: Options,
    progress: impl Fn(Progress) + Send + Sync + 'static,
) -> Result<Summary> {
    options.validate()?;
    let (peer, bytes) = Peer::connect(ticket, options.local_only).await?;
    receive_from(peer, bytes, destination, options, progress).await
}

pub(crate) async fn receive_from(
    peer: Peer,
    bytes: Vec<u8>,
    destination: PathBuf,
    options: Options,
    progress: impl Fn(Progress) + Send + Sync + 'static,
) -> Result<Summary> {
    let (entries, summary, dir, cache, cache_id) = spawn_blocking(move || -> Result<_> {
        let entries: Vec<Entry> = serde_json::from_slice(&bytes)?;
        let summary = summarize(&entries)?;
        let dir = ambient_dir(&destination, true)?;
        preflight(&dir, &summary.names)?;
        let cache_id = blake3::hash(&bytes).to_hex().to_string();
        let cache = private_dir(&private_dir(&dir, CACHE)?, &cache_id)?;
        Ok((entries, summary, dir, Arc::new(cache), cache_id))
    })
    .await??;
    let job = Arc::new(Job {
        peer,
        cache,
        entries,
        pace: Pacer::new(options.limit_bps),
    });
    let mut state = Progress {
        total: summary.bytes,
        ..Default::default()
    };
    progress(state);
    let mut chunks = job
        .entries
        .iter()
        .enumerate()
        .flat_map(|(i, e)| (0..e.hashes.len()).map(move |n| (i, n)));
    let mut pending = JoinSet::new();
    loop {
        while pending.len() < options.parallelism {
            let Some((i, n)) = chunks.next() else { break };
            pending.spawn(job.clone().transfer(i, n));
        }
        let Some(done) = pending.join_next().await else {
            break;
        };
        let (bytes, reused) = done??;
        state.completed += bytes;
        if reused {
            state.reused += bytes;
        }
        progress(state);
    }
    job.peer.ep.close().await;
    spawn_blocking(move || -> Result<_> {
        assemble(&job, &dir, &summary.names)?;
        drop(job);
        if let Ok(partials) = dir.open_dir_nofollow(CACHE) {
            let _ = partials.remove_dir(cache_id);
            drop(partials);
            let _ = dir.remove_dir(CACHE);
        }
        Ok(summary)
    })
    .await?
}

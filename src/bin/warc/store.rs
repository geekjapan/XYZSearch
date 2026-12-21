// SPDX-License-Identifier: AGPL-3.0-or-later
//! The handle binds the deadline and checksum. The directory belongs to one
//! local UID. Nothing in an archive controls a path.
use super::{Manifest, Result, bounded, format, now};
use rustxng::crawl::body_digest;
use std::{
    fs::{self, File},
    io::{ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const STORE: &str = "expected a private archive directory and file owned by the caller";
const UNKNOWN: &str = "unknown or expired archive";
const DAMAGED: &str = "invalid, modified or unsupported WARC archive";
const PREFIX: &str = "xyz-warc-";
const SUFFIX: &str = ".warc.gz";

pub(super) struct Vault<'a> {
    root: &'a Path,
    owner: u32,
    _lock: File,
}

fn handle(deadline: i64, bytes: &[u8]) -> String {
    format!("{deadline}-{}", &body_digest(bytes)[7..])
}

fn expiry(id: &str) -> Result<i64> {
    let (stamp, digest) = id.split_once('-').ok_or(UNKNOWN)?;
    let ms = stamp.parse::<i64>().map_err(|_| UNKNOWN)?;
    if ms.to_string() != stamp
        || digest.len() != 64
        || !digest.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f'))
    {
        return Err(UNKNOWN);
    }
    Ok(ms)
}

impl<'a> Vault<'a> {
    pub fn open(root: &'a Path, owner: u32, create: bool) -> Result<Self> {
        if create
            && let Err(e) = fs::DirBuilder::new().mode(0o700).create(root)
            && e.kind() != ErrorKind::AlreadyExists
        {
            return Err(STORE);
        }
        let lock = File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root)
            .map_err(|_| STORE)?;
        let meta = lock.metadata().map_err(|_| STORE)?;
        if meta.uid() != owner || meta.mode() & 0o777 != 0o700 {
            return Err(STORE);
        }
        lock.try_lock().map_err(|_| "archive directory busy")?;
        Ok(Self {
            root,
            owner,
            _lock: lock,
        })
    }

    fn path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{PREFIX}{id}{SUFFIX}"))
    }

    fn file(&self, id: &str) -> Result<Option<File>> {
        expiry(id)?;
        let file = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(id))
        {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(STORE),
        };
        let meta = file.metadata().map_err(|_| STORE)?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.uid() != self.owner
            || meta.mode() & 0o777 != 0o600
        {
            return Err(STORE);
        }
        Ok(Some(file))
    }

    pub fn save(&self, deadline: i64, bytes: &[u8]) -> Result<String> {
        let id = handle(deadline, bytes);
        let mut temp = tempfile::NamedTempFile::new_in(self.root).map_err(|_| STORE)?;
        temp.write_all(bytes).map_err(|_| STORE)?;
        temp.as_file().sync_all().map_err(|_| STORE)?;
        if deadline <= now() {
            return Err(UNKNOWN);
        }
        temp.persist_noclobber(self.path(&id)).map_err(|_| STORE)?;
        Ok(id)
    }

    pub fn load(&self, id: &str) -> Result<(Manifest, Vec<String>)> {
        let file = self.file(id)?.ok_or(UNKNOWN)?;
        let deadline = expiry(id)?;
        if deadline <= now() {
            self.delete(id)?;
            return Err(UNKNOWN);
        }
        let bytes = bounded(&file).map_err(|_| DAMAGED)?;
        if handle(deadline, &bytes) != id {
            return Err(DAMAGED);
        }
        let (data, bodies) = format::decode(&bytes)?;
        if data.owner != self.owner
            || data.expires_at_ms != deadline
            || data.created_ms > now()
            || data.expires_at_ms != super::policy::check(&data.records, &bodies, data.created_ms)?
        {
            return Err(DAMAGED);
        }
        Ok((data, bodies))
    }

    pub fn delete(&self, id: &str) -> Result<bool> {
        if self.file(id)?.is_none() {
            return Ok(false);
        }
        fs::remove_file(self.path(id)).map_err(|_| STORE)?;
        Ok(true)
    }

    pub fn prune(&self) -> Result<usize> {
        let mut count = 0;
        for entry in fs::read_dir(self.root).map_err(|_| STORE)? {
            let name = entry.map_err(|_| STORE)?.file_name();
            if let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_prefix(PREFIX))
                .and_then(|s| s.strip_suffix(SUFFIX))
                && expiry(id).is_ok_and(|deadline| deadline <= now())
                && self.delete(id)?
            {
                count += 1;
            }
        }
        Ok(count)
    }
}

#[test]
fn a_different_local_owner_cannot_open_the_archive_directory() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let owner = dir.path().metadata().unwrap().uid();
    assert!(Vault::open(dir.path(), owner.wrapping_add(1), false).is_err());
    assert!(Vault::open(dir.path(), owner, false).is_ok());
}

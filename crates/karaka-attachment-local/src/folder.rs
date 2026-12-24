//! The files: `<root>/<chat>/<hash>`, and beside each photo the lasting
//! store has, an empty `<hash>.saved`. (dsh: `store.ts`'
//! `publishImmutableObject` and `readImageFile`.)
//!
//! A photo is written under `<root>/.tmp`, synced, then renamed, so one with
//! its name is whole. Everything here blocks: call it from Tokio's blocking
//! pool.
//!
//! Two runtimes may share a folder. Each file is written once under a name
//! nobody else uses, a photo's name always means the same bytes, and a
//! marker always tells the truth, so neither needs to know of the other.

use std::collections::HashSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ring::digest::{SHA256, digest};

/// Where files are written first. No chat's folder has a dot in its name.
const TEMPORARY: &str = ".tmp";
/// What a marker's name ends with.
const MARKER: &str = ".saved";
/// How often reading a photo renews its time, at most.
const TOUCH_AFTER: Duration = Duration::from_secs(60 * 60);
/// How old a temporary file is when its writer is surely gone.
const ABANDONED: Duration = Duration::from_secs(24 * 60 * 60);

/// A photo on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    pub key: String,
    pub bytes: u64,
    /// When it was last saved or read, to the hour.
    pub used: SystemTime,
    /// Whether the lasting store has it.
    pub saved: bool,
}

/// What reading a photo from disk gave.
#[derive(Debug)]
pub enum Found {
    Photo(Vec<u8>),
    Missing,
    /// The file isn't the photo its name says.
    Corrupt,
}

#[derive(Debug)]
pub struct Folder {
    root: PathBuf,
}

/// The bytes' SHA-256, in lower-case hex.
pub fn hash(data: &[u8]) -> String {
    digest(&SHA256, data)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Folder {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Puts `data` under `key`, over whatever was there. When it returns the
    /// photo survives a crash.
    pub fn write(&self, key: &str, data: &[u8]) -> io::Result<()> {
        let temporary = self.root.join(TEMPORARY);
        create_private(&temporary)?;
        let temporary = temporary.join(karaka_jws::random_uuid());
        let written = private_file(&temporary)
            .and_then(|mut file| {
                file.write_all(data)?;
                file.sync_all()
            })
            .and_then(|()| self.publish(&temporary, &self.root.join(key)));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }

    fn publish(&self, temporary: &Path, photo: &Path) -> io::Result<()> {
        let chat = photo.parent().unwrap_or(&self.root);
        create_private(chat)?;
        if let Err(error) = fs::rename(temporary, photo) {
            if error.kind() != ErrorKind::NotFound {
                return Err(error);
            }
            // Clearing took the chat's empty folder away in between.
            create_private(chat)?;
            fs::rename(temporary, photo)?;
        }
        // The names are on disk too, before anything refers to them.
        File::open(chat)?.sync_all()?;
        File::open(&self.root)?.sync_all()
    }

    /// The photo under `key`, of `bytes` bytes when that is known, its
    /// digest checked. Reading one marks it as used.
    pub fn read(&self, key: &str, bytes: Option<u64>) -> io::Result<Found> {
        let file = match File::open(self.root.join(key)) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Found::Missing),
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        if bytes.is_some_and(|bytes| bytes != metadata.len()) {
            return Ok(Found::Corrupt);
        }
        let mut data = Vec::new();
        (&file).take(metadata.len()).read_to_end(&mut data)?;
        if !key.ends_with(&hash(&data)) {
            return Ok(Found::Corrupt);
        }
        if age(metadata.modified()?) >= TOUCH_AFTER {
            // Only clearing reads it, so a failure costs a copy at most.
            let _ = file.set_modified(SystemTime::now());
        }
        Ok(Found::Photo(data))
    }

    /// Notes that the lasting store has `key`. Not synced: a marker lost in
    /// a crash costs one more copy.
    pub fn mark(&self, key: &str) -> io::Result<()> {
        match private_file(&self.marker(key)) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(error),
            _ => Ok(()),
        }
    }

    pub fn is_marked(&self, key: &str) -> bool {
        self.marker(key).exists()
    }

    fn marker(&self, key: &str) -> PathBuf {
        self.root.join(format!("{key}{MARKER}"))
    }

    /// Every photo here. dsh's own folders, which its default root shares,
    /// have none by these names.
    pub fn photos(&self) -> io::Result<Vec<Stored>> {
        let mut photos = Vec::new();
        for chat in entries(&self.root)? {
            let Some(name) = chat.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name == TEMPORARY || !chat.file_type()?.is_dir() {
                continue;
            }
            let files = entries(&chat.path())?;
            let names: HashSet<_> = files.iter().map(|file| file.file_name()).collect();
            for file in &files {
                let hash = file.file_name();
                let Some(hash) = hash.to_str().filter(|name| is_hash(name)) else {
                    continue;
                };
                // Another runtime may be clearing the same folder.
                let Ok(metadata) = file.metadata() else {
                    continue;
                };
                if metadata.is_file() {
                    photos.push(Stored {
                        key: format!("{name}/{hash}"),
                        bytes: metadata.len(),
                        used: metadata.modified()?,
                        saved: names.contains(std::ffi::OsStr::new(&format!("{hash}{MARKER}"))),
                    });
                }
            }
        }
        Ok(photos)
    }

    /// Deletes a photo, its marker, and its chat's folder once empty.
    pub fn remove(&self, key: &str) -> io::Result<()> {
        let photo = self.root.join(key);
        for path in [&photo, &self.marker(key)] {
            match fs::remove_file(path) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        if let Some(chat) = photo.parent() {
            let _ = fs::remove_dir(chat);
        }
        Ok(())
    }

    /// Deletes what a writer that died left behind.
    pub fn remove_abandoned(&self) -> io::Result<()> {
        for file in entries(&self.root.join(TEMPORARY))? {
            if file
                .metadata()
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|modified| age(modified) > ABANDONED)
            {
                let _ = fs::remove_file(file.path());
            }
        }
        Ok(())
    }
}

/// Which photos to delete, given that the lasting store has them: those not
/// used for `max_age`, then the least recently used until all that is left,
/// unsaved photos included, fits `max_bytes`.
pub fn clearable(photos: Vec<Stored>, max_age: Duration, max_bytes: u64) -> Vec<String> {
    let mut left: u64 = photos.iter().map(|photo| photo.bytes).sum();
    let mut saved: Vec<Stored> = photos.into_iter().filter(|photo| photo.saved).collect();
    saved.sort_by_key(|photo| photo.used);
    saved
        .into_iter()
        .take_while(|photo| {
            let clear = age(photo.used) > max_age || left > max_bytes;
            left -= if clear { photo.bytes } else { 0 };
            clear
        })
        .map(|photo| photo.key)
        .collect()
}

/// How long ago `time` was; none for one in the future.
fn age(time: SystemTime) -> Duration {
    time.elapsed().unwrap_or_default()
}

fn is_hash(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A folder's entries; none when it isn't there.
fn entries(folder: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match fs::read_dir(folder) {
        Ok(entries) => entries.collect(),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// Creates a folder only this user can open, and those above it.
fn create_private(folder: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(folder)
}

/// A new file only this user can read.
fn private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

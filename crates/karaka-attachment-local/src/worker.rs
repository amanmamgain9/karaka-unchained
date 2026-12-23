//! The one background task: it copies photos to the lasting store, and
//! deletes those that store has. (Karaka's own.)
//!
//! Nothing waits for it. The folder itself is the list of what to do, since
//! a photo without a marker still needs copying, whoever saved it and
//! whenever: this runtime, one that stopped before it was done, or one from
//! before there was a lasting store.

use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use karaka_attachment::{AttachmentBackup, ImageMediaType};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};

use crate::Quiet;
use crate::folder::{Folder, Found, clearable};

/// How often the folder is searched for photos to copy.
const SCAN: Duration = Duration::from_secs(5 * 60);
/// How often it is cleared.
const CLEAR: Duration = Duration::from_secs(60 * 60);
/// How many photos are copied at once.
const COPIES: usize = 2;
/// How long the lasting store may take over one.
const COPY_TIMEOUT: Duration = Duration::from_secs(60);
/// The wait after a photo's first failure, doubled after each one more.
const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(5 * 60);

pub struct Worker {
    pub folder: Arc<Folder>,
    pub backup: Option<Arc<dyn AttachmentBackup>>,
    pub max_age: Duration,
    pub max_bytes: u64,
    pub log: Arc<Quiet>,
}

impl Worker {
    /// Runs until `saved` closes. The copies under way stop with it.
    pub async fn run(self, mut saved: mpsc::UnboundedReceiver<String>) {
        let turns = Arc::new(Semaphore::new(COPIES));
        let mut copies = JoinSet::new();
        let mut copying = HashSet::new();
        let mut scan = interval(SCAN);
        let mut clear = interval(CLEAR);
        for ticks in [&mut scan, &mut clear] {
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        }
        loop {
            let found = tokio::select! {
                key = saved.recv() => match key {
                    Some(key) => vec![key],
                    None => return,
                },
                _ = scan.tick(), if self.backup.is_some() => self.uncopied().await,
                _ = clear.tick() => {
                    self.clear().await;
                    continue;
                }
                Some(copied) = copies.join_next() => {
                    match copied {
                        Ok(key) => copying.remove(&key),
                        // One that panicked can't say which it was. Copying
                        // another twice is harmless.
                        Err(_) => { copying.clear(); false }
                    };
                    continue;
                }
            };
            let Some(backup) = &self.backup else {
                continue;
            };
            for key in found {
                if copying.insert(key.clone()) {
                    copies.spawn(copy(
                        Arc::clone(&self.folder),
                        Arc::clone(backup),
                        Arc::clone(&turns),
                        Arc::clone(&self.log),
                        key,
                    ));
                }
            }
        }
    }

    async fn uncopied(&self) -> Vec<String> {
        let folder = Arc::clone(&self.folder);
        let photos = self.on_disk(move || folder.photos()).await;
        photos
            .into_iter()
            .filter(|photo| !photo.saved)
            .map(|photo| photo.key)
            .collect()
    }

    /// Deletes what the lasting store has and this disk needn't keep, and
    /// abandoned temporary files. Without a lasting store no photo is
    /// marked, so none is deleted.
    async fn clear(&self) {
        let folder = Arc::clone(&self.folder);
        let (backed, max_age, max_bytes) = (self.backup.is_some(), self.max_age, self.max_bytes);
        self.on_disk(move || {
            folder.remove_abandoned()?;
            // Markers may be there from when there was a lasting store.
            if backed {
                for key in clearable(folder.photos()?, max_age, max_bytes) {
                    folder.remove(&key)?;
                }
            }
            Ok(())
        })
        .await;
    }

    /// `work` on the blocking pool; a failure is logged, and gives nothing.
    async fn on_disk<T: Default + Send + 'static>(
        &self,
        work: impl FnOnce() -> io::Result<T> + Send + 'static,
    ) -> T {
        let done = spawn_blocking(work).await.unwrap_or_else(|e| Err(e.into()));
        done.unwrap_or_else(|error| {
            let folder = self.folder.root().display();
            self.log.say(&format!(
                "attachment-local: couldn't tend {folder}: {error}"
            ));
            T::default()
        })
    }
}

/// Copies one photo, trying until it works. Its key, when done.
async fn copy(
    folder: Arc<Folder>,
    backup: Arc<dyn AttachmentBackup>,
    turns: Arc<Semaphore>,
    log: Arc<Quiet>,
    key: String,
) -> String {
    let mut wait = FIRST_WAIT;
    loop {
        // A turn is given up during the wait, so photos that can't be
        // copied don't hold up others.
        let copied = {
            let _turn = turns.acquire().await;
            try_copy(&folder, backup.as_ref(), &key).await
        };
        let Err(problem) = copied else {
            return key;
        };
        log.say(&format!(
            "attachment-local: couldn't copy an image to the lasting store, and will keep \
             trying: {problem}"
        ));
        sleep(wait).await;
        wait = (wait * 2).min(LONGEST_WAIT);
    }
}

/// One attempt. A photo that is gone, or that another runtime copied
/// meanwhile, needs none.
async fn try_copy(
    folder: &Arc<Folder>,
    backup: &dyn AttachmentBackup,
    key: &str,
) -> Result<(), String> {
    let photo = {
        let (folder, key) = (Arc::clone(folder), key.to_owned());
        spawn_blocking(move || {
            if folder.is_marked(&key) {
                return Ok(Found::Missing);
            }
            folder.read(&key, None)
        })
    };
    let data = match photo.await.map_err(|e| e.to_string())? {
        Ok(Found::Photo(data)) => data,
        Ok(Found::Missing) => return Ok(()),
        // Never copied: the lasting store must hold what the name says.
        Ok(Found::Corrupt) => return Err("the file on this machine is damaged".into()),
        Err(error) => return Err(error.to_string()),
    };
    let media_type = ImageMediaType::detect(&data).ok_or("the file isn't an image")?;
    timeout(COPY_TIMEOUT, backup.put(key, media_type, &data))
        .await
        .map_err(|_| "it took too long".to_owned())?
        .map_err(|error| format!("{error} ({})", error.code()))?;
    let (folder, key) = (Arc::clone(folder), key.to_owned());
    spawn_blocking(move || folder.mark(&key))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

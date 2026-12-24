//! Photos on disk: checking, saving, reading, copying to a lasting store in
//! memory, and clearing. Tokio's clock is paused where the background task
//! waits; the files' times are set by hand.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use karaka_attachment::{
    AttachmentBackup, AttachmentError, AttachmentErrorKind, AttachmentFuture, Attachments,
    ImageLimits, ImageMediaType, ImageRef, SaveImage, attachment_key,
};
use karaka_attachment_local::{AttachmentLocalConfig, LocalAttachments, Log};
use tokio::time::{Instant, sleep};

const CHAT: &str = "user:1";
const PNG: &[u8] = include_bytes!("samples/3x2.png");
const JPEG: &[u8] = include_bytes!("samples/3x2.jpg");
const GIF: &[u8] = include_bytes!("samples/animated.gif");

/// A folder of the test's own, not created yet, and deleted at the end.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "karaka-attachment-local-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let folder = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&folder);
        Self(folder)
    }

    fn photo(&self, reference: &ImageRef) -> PathBuf {
        self.0.join(key(reference))
    }

    fn marker(&self, reference: &ImageRef) -> PathBuf {
        self.0.join(format!("{}.saved", key(reference)))
    }

    /// Every file, by its path in the folder.
    fn files(&self) -> Vec<String> {
        fn walk(root: &Path, folder: &Path, files: &mut Vec<String>) {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                if entry.path().is_dir() {
                    walk(root, &entry.path(), files);
                } else {
                    let path = entry.path();
                    let path = path.strip_prefix(root).unwrap();
                    files.push(path.to_str().unwrap().to_owned());
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.0, &self.0, &mut files);
        files.sort();
        files
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn key(reference: &ImageRef) -> String {
    attachment_key(CHAT, &reference.attachment_id).unwrap()
}

/// How the lasting store answers.
#[derive(Clone, Copy, PartialEq)]
enum Mood {
    Fine,
    Failing(AttachmentErrorKind),
    Silent,
}

/// A lasting store in memory.
struct Lasting {
    photos: Mutex<HashMap<String, Vec<u8>>>,
    mood: Mutex<Mood>,
    /// When each copy began.
    puts: Mutex<Vec<Instant>>,
    gets: AtomicUsize,
    /// Copies under way, now and at most.
    copying: AtomicUsize,
    most: AtomicUsize,
}

impl Lasting {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            photos: Mutex::default(),
            mood: Mutex::new(Mood::Fine),
            puts: Mutex::default(),
            gets: AtomicUsize::new(0),
            copying: AtomicUsize::new(0),
            most: AtomicUsize::new(0),
        })
    }

    fn feels(&self, mood: Mood) {
        *self.mood.lock().unwrap() = mood;
    }

    fn has(&self, reference: &ImageRef) -> bool {
        self.photos.lock().unwrap().contains_key(&key(reference))
    }

    async fn answer(&self) -> Result<(), AttachmentError> {
        let mood = *self.mood.lock().unwrap();
        match mood {
            Mood::Fine => Ok(()),
            Mood::Failing(kind) => Err(AttachmentError::new(kind, "the store is down")),
            Mood::Silent => std::future::pending().await,
        }
    }
}

impl AttachmentBackup for Lasting {
    fn put<'a>(
        &'a self,
        key: &'a str,
        media_type: ImageMediaType,
        data: &'a [u8],
    ) -> AttachmentFuture<'a, ()> {
        Box::pin(async move {
            self.puts.lock().unwrap().push(Instant::now());
            let now = self.copying.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
            sleep(Duration::from_millis(10)).await;
            let answer = self.answer().await;
            self.copying.fetch_sub(1, Ordering::SeqCst);
            answer?;
            assert_eq!(ImageMediaType::detect(data), Some(media_type));
            self.photos.lock().unwrap().insert(key.into(), data.into());
            Ok(())
        })
    }

    fn get<'a>(&'a self, key: &'a str, max_bytes: u64) -> AttachmentFuture<'a, Vec<u8>> {
        Box::pin(async move {
            self.gets.fetch_add(1, Ordering::SeqCst);
            self.answer().await?;
            let photos = self.photos.lock().unwrap();
            let photo = photos.get(key).cloned();
            let photo = photo.ok_or(AttachmentError::new(AttachmentErrorKind::NotFound, "gone"))?;
            assert!(photo.len() as u64 <= max_bytes);
            Ok(photo)
        })
    }
}

/// Lines the store logged.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl Lines {
    fn log(&self) -> Log {
        let lines = Arc::clone(&self.0);
        Arc::new(move |line: &str| lines.lock().unwrap().push(line.to_owned()))
    }

    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

fn open(scratch: &Scratch, backup: Option<&Arc<Lasting>>) -> LocalAttachments {
    open_with(
        scratch,
        backup,
        AttachmentLocalConfig::default(),
        &Lines::default(),
    )
}

fn open_with(
    scratch: &Scratch,
    backup: Option<&Arc<Lasting>>,
    config: AttachmentLocalConfig,
    lines: &Lines,
) -> LocalAttachments {
    let backup = backup.map(|backup| Arc::clone(backup) as Arc<dyn AttachmentBackup>);
    LocalAttachments::open(&scratch.0, &config, backup, lines.log())
}

fn image(data: &[u8]) -> SaveImage {
    SaveImage {
        media_type: ImageMediaType::detect(data).unwrap_or(ImageMediaType::Png),
        data: data.to_vec().into(),
        name: None,
    }
}

/// Another whole photo for each `tag`: bytes after the end are allowed.
fn another(tag: u8) -> Vec<u8> {
    [PNG, &[tag]].concat()
}

/// Waits for what the background task does.
async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..2_000 {
        if done() {
            return;
        }
        sleep(Duration::from_millis(5)).await;
    }
    panic!("never: {what}");
}

fn age(path: &Path, days: u64) {
    let time = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
    let file = std::fs::File::open(path).unwrap();
    file.set_modified(time).unwrap();
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn a_photo_is_saved_once_under_its_key_for_this_user_alone() {
    let scratch = Scratch::new();
    let photos = open(&scratch, None);
    let named = SaveImage {
        name: Some("C:\\holiday\\wall.png".into()),
        ..image(PNG)
    };
    let checked = photos.check(&named).await.unwrap();
    assert_eq!(scratch.files(), Vec::<String>::new());
    let saved = photos.save(CHAT, named).await.unwrap();
    assert_eq!(saved, checked);
    assert_eq!(saved.name.as_deref(), Some("wall.png"));
    assert_eq!(
        (saved.media_type, saved.bytes, saved.width, saved.height),
        (ImageMediaType::Png, PNG.len() as u64, 3, 2)
    );
    // The hash `sha256sum` gives the file.
    assert_eq!(saved.attachment_id, format!("sha256:{HASH}"));
    assert_eq!(scratch.files(), [format!("user=3A1/{HASH}")]);
    assert_eq!(mode(&scratch.photo(&saved)), 0o600);
    assert_eq!(mode(scratch.photo(&saved).parent().unwrap()), 0o700);
    assert_eq!(mode(&scratch.0), 0o700);

    let again = photos.save(CHAT, image(PNG)).await.unwrap();
    assert_eq!(again.attachment_id, saved.attachment_id);
    assert_eq!(scratch.files().len(), 1);
    let read = photos.read(CHAT, &saved).await.unwrap();
    assert_eq!(
        (read.media_type, read.data),
        (ImageMediaType::Png, PNG.to_vec())
    );
    // Another chat doesn't have it.
    assert!(photos.read("user:2", &saved).await.unwrap_err().is_gone());
}

const HASH: &str = "eee42a7dcf3e6ce5ea32bc53b8e1c25d43db6878e7494e6098b3dd1daffc3e92";

#[tokio::test]
async fn a_photo_out_of_bounds_isnt_saved() {
    let scratch = Scratch::new();
    let config = AttachmentLocalConfig {
        limits: ImageLimits {
            max_image_bytes: JPEG.len() as u64,
            max_image_dimension: 3,
            ..ImageLimits::default()
        },
        ..AttachmentLocalConfig::default()
    };
    let photos = open_with(&scratch, None, config, &Lines::default());
    let mislabelled = SaveImage {
        media_type: ImageMediaType::Gif,
        ..image(PNG)
    };
    let mut wide = PNG.to_vec();
    wide[19] = 4;
    use AttachmentErrorKind::*;
    for (image, kind) in [
        (image(b""), InvalidImage),
        (image(b"<svg xmlns="), InvalidImage),
        (image(&PNG[..PNG.len() - 1]), InvalidImage),
        (mislabelled, TypeMismatch),
        (image(&[JPEG, b"x"].concat()), TooLarge),
        (image(&wide), DimensionTooLarge),
    ] {
        let checked = photos.check(&image).await.unwrap_err();
        assert_eq!(checked.kind, kind);
        assert_eq!(photos.save(CHAT, image).await.unwrap_err(), checked);
    }
    let error = photos.save("", image(PNG)).await.unwrap_err();
    assert_eq!(error.kind, InvalidRef);
    assert_eq!(scratch.files(), Vec::<String>::new());
    // At the limits exactly.
    photos.save(CHAT, image(JPEG)).await.unwrap();
}

#[tokio::test]
async fn a_damaged_file_is_never_used() {
    let scratch = Scratch::new();
    let lines = Lines::default();
    let photos = open_with(&scratch, None, AttachmentLocalConfig::default(), &lines);
    let saved = photos.save(CHAT, image(PNG)).await.unwrap();
    let mut changed = PNG.to_vec();
    changed[50] ^= 1;
    for damaged in [&changed[..], &PNG[..40], b""] {
        std::fs::write(scratch.photo(&saved), damaged).unwrap();
        let error = photos.read(CHAT, &saved).await.unwrap_err();
        assert_eq!(error.code(), "ATTACHMENT_CORRUPT");
    }
    // Said once, not at every request.
    assert_eq!(
        lines.all(),
        [
            "attachment-local: couldn't read an image (ATTACHMENT_CORRUPT): The stored image isn't the one that was sent."
        ]
    );
    // Sent again, it is whole again.
    photos.save(CHAT, image(PNG)).await.unwrap();
    photos.read(CHAT, &saved).await.unwrap();

    // A reference that says otherwise, or names nothing.
    let gif = ImageRef {
        media_type: ImageMediaType::Gif,
        ..saved.clone()
    };
    let error = photos.read(CHAT, &gif).await.unwrap_err();
    assert_eq!(error.kind, AttachmentErrorKind::Corrupt);
    let old = ImageRef::new("photo-1", ImageMediaType::Png, 1, 1, 1);
    let error = photos.read(CHAT, &old).await.unwrap_err();
    assert_eq!(error.kind, AttachmentErrorKind::InvalidRef);
}

#[tokio::test]
async fn a_folder_that_cant_be_used_fails_saves_and_says_so() {
    let scratch = Scratch::new();
    std::fs::write(&scratch.0, "a file").unwrap();
    let lines = Lines::default();
    let photos = open_with(&scratch, None, AttachmentLocalConfig::default(), &lines);
    let error = photos.save(CHAT, image(PNG)).await.unwrap_err();
    assert_eq!(error.code(), "ATTACHMENT_WRITE_FAILED");
    let folder = scratch.0.display().to_string();
    let said = lines.all();
    let said = said.iter().find(|line| line.contains("couldn't save"));
    let said = said.unwrap_or_else(|| panic!("{:?}", lines.all()));
    assert!(said.contains(&folder), "{said}");
    assert!(!error.message.contains(&folder));
    // It is used as soon as it can be.
    std::fs::remove_file(&scratch.0).unwrap();
    photos.save(CHAT, image(PNG)).await.unwrap();
}

#[tokio::test]
async fn a_saved_photo_is_copied_then_marked() {
    let scratch = Scratch::new();
    let lasting = Lasting::new();
    let photos = open(&scratch, Some(&lasting));
    let mut saved = Vec::new();
    for tag in 0..6 {
        saved.push(photos.save(CHAT, image(&another(tag))).await.unwrap());
    }
    until("all are marked", || {
        saved.iter().all(|photo| scratch.marker(photo).exists())
    })
    .await;
    assert!(saved.iter().all(|photo| lasting.has(photo)));
    assert_eq!(lasting.puts.lock().unwrap().len(), 6);
    assert_eq!(lasting.most.load(Ordering::SeqCst), 2);
    assert_eq!(mode(&scratch.marker(&saved[0])), 0o600);
    // Its own file is what it reads.
    photos.read(CHAT, &saved[0]).await.unwrap();
    assert_eq!(lasting.gets.load(Ordering::SeqCst), 0);
}

/// Neither saving nor reading waits for a store that never answers.
#[tokio::test]
async fn nothing_waits_for_the_lasting_store() {
    let scratch = Scratch::new();
    let lasting = Lasting::new();
    lasting.feels(Mood::Silent);
    let photos = open(&scratch, Some(&lasting));
    let work = async {
        for tag in 0..5 {
            let saved = photos.save(CHAT, image(&another(tag))).await.unwrap();
            photos.read(CHAT, &saved).await.unwrap();
            assert!(!scratch.marker(&saved).exists());
        }
    };
    tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .expect("nothing waits");
}

#[tokio::test(start_paused = true)]
async fn a_failing_copy_is_tried_ever_less_often_and_logged_seldom() {
    let scratch = Scratch::new();
    let lasting = Lasting::new();
    lasting.feels(Mood::Failing(AttachmentErrorKind::Unavailable));
    let lines = Lines::default();
    let photos = open_with(
        &scratch,
        Some(&lasting),
        AttachmentLocalConfig::default(),
        &lines,
    );
    let saved = photos.save(CHAT, image(PNG)).await.unwrap();
    sleep(Duration::from_secs(60 * 60)).await;
    let puts = lasting.puts.lock().unwrap().clone();
    let waits: Vec<u64> = puts
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).as_secs())
        .collect();
    assert_eq!(waits[..10], [1, 2, 4, 8, 16, 32, 64, 128, 256, 300]);
    assert!(waits[10..].iter().all(|wait| *wait == 300), "{waits:?}");
    let said = lines.all();
    assert_eq!(
        said[0],
        "attachment-local: couldn't copy an image to the lasting store, and will keep trying: \
         the store is down (ATTACHMENT_READ_FAILED)"
    );
    assert!((8..=13).contains(&said.len()), "{said:?}");

    // One that can't be copied doesn't hold up the next.
    lasting.feels(Mood::Fine);
    let next = photos.save(CHAT, image(GIF)).await.unwrap();
    until("the next is copied", || scratch.marker(&next).exists()).await;
    assert!(!scratch.marker(&saved).exists());
    sleep(Duration::from_secs(300)).await;
    until("the first is too", || scratch.marker(&saved).exists()).await;
}

/// A store that hangs is given up on, and asked again.
#[tokio::test(start_paused = true)]
async fn a_copy_that_hangs_is_tried_again() {
    let scratch = Scratch::new();
    let lasting = Lasting::new();
    lasting.feels(Mood::Silent);
    let photos = open(&scratch, Some(&lasting));
    let saved = photos.save(CHAT, image(PNG)).await.unwrap();
    until("the copy began", || {
        !lasting.puts.lock().unwrap().is_empty()
    })
    .await;
    lasting.feels(Mood::Fine);
    sleep(Duration::from_secs(62)).await;
    until("it is copied", || scratch.marker(&saved).exists()).await;
}

/// A photo saved by a runtime that stopped before copying it, by one with
/// no lasting store, or by another on the same folder.
#[tokio::test(start_paused = true)]
async fn whatever_has_no_marker_is_copied() {
    let scratch = Scratch::new();
    let without = open(&scratch, None);
    let before = without.save(CHAT, image(PNG)).await.unwrap();
    drop(without);

    let lasting = Lasting::new();
    let photos = open(&scratch, Some(&lasting));
    until("it is copied at the start", || {
        scratch.marker(&before).exists()
    })
    .await;

    // Another runtime, which leaves its work behind.
    let other = open(&scratch, None);
    let left = other.save(CHAT, image(JPEG)).await.unwrap();
    assert!(!lasting.has(&left));
    sleep(Duration::from_secs(301)).await;
    until("it is found", || scratch.marker(&left).exists()).await;
    assert_eq!(lasting.puts.lock().unwrap().len(), 2);
    drop(photos);
}

/// A damaged file mustn't take the place of the photo its name promises.
#[tokio::test(start_paused = true)]
async fn a_damaged_file_is_never_copied() {
    let scratch = Scratch::new();
    let without = open(&scratch, None);
    let saved = without.save(CHAT, image(PNG)).await.unwrap();
    std::fs::write(scratch.photo(&saved), GIF).unwrap();
    let lasting = Lasting::new();
    let lines = Lines::default();
    let config = AttachmentLocalConfig::default();
    let _photos = open_with(&scratch, Some(&lasting), config, &lines);
    until("it is said", || !lines.all().is_empty()).await;
    assert!(lines.all()[0].ends_with("the file on this machine is damaged"));
    assert!(lasting.puts.lock().unwrap().is_empty());
    assert!(!scratch.marker(&saved).exists());
}

#[tokio::test]
async fn two_stores_share_a_folder() {
    let scratch = Scratch::new();
    let lasting = Lasting::new();
    let old = open(&scratch, Some(&lasting));
    let new = open(&scratch, Some(&lasting));
    let mut saved = Vec::new();
    for tag in 0..10 {
        let data = another(tag);
        let (one, two) = tokio::join!(old.save(CHAT, image(&data)), new.save(CHAT, image(&data)));
        assert_eq!(one, two);
        saved.push(one.unwrap());
    }
    until("all are marked", || {
        saved.iter().all(|photo| scratch.marker(photo).exists())
    })
    .await;
    assert_eq!(scratch.files().len(), 20);
    for photo in &saved {
        old.read(CHAT, photo).await.unwrap();
        new.read(CHAT, photo).await.unwrap();
    }
}

#[tokio::test]
async fn a_missing_photo_is_fetched_back_and_kept() {
    let scratch = Scratch::new();
    let lasting = Lasting::new();
    let photos = open(&scratch, Some(&lasting));
    let saved = photos.save(CHAT, image(PNG)).await.unwrap();
    until("it is copied", || scratch.marker(&saved).exists()).await;

    // A machine that never had it, then one whose file is damaged.
    std::fs::remove_dir_all(&scratch.0).unwrap();
    assert_eq!(photos.read(CHAT, &saved).await.unwrap().data, PNG);
    assert!(scratch.photo(&saved).exists() && scratch.marker(&saved).exists());
    std::fs::write(scratch.photo(&saved), GIF).unwrap();
    assert_eq!(photos.read(CHAT, &saved).await.unwrap().data, PNG);
    photos.read(CHAT, &saved).await.unwrap();
    assert_eq!(lasting.gets.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn a_photo_neither_has_or_the_store_cant_give_is_an_error() {
    let scratch = Scratch::new();
    let lasting = Lasting::new();
    let lines = Lines::default();
    let config = AttachmentLocalConfig::default();
    let photos = open_with(&scratch, Some(&lasting), config, &lines);
    let saved = photos.check(&image(PNG)).await.unwrap();
    assert!(photos.read(CHAT, &saved).await.unwrap_err().is_gone());
    assert_eq!(lines.all(), Vec::<String>::new());

    use AttachmentErrorKind::*;
    for (mood, kind) in [
        (Mood::Failing(Unavailable), Unavailable),
        (Mood::Failing(ReadFailed), ReadFailed),
        // Given up on, so that a reply doesn't wait for ever.
        (Mood::Silent, Unavailable),
    ] {
        lasting.feels(mood);
        assert_eq!(photos.read(CHAT, &saved).await.unwrap_err().kind, kind);
    }
    // The store's own copy is checked too.
    lasting.feels(Mood::Fine);
    for wrong in [GIF.to_vec(), PNG[..40].to_vec()] {
        lasting.photos.lock().unwrap().insert(key(&saved), wrong);
        // Its size is asked for, so the fake must not send more.
        let asked = ImageRef {
            bytes: 1_000,
            ..saved.clone()
        };
        let error = photos.read(CHAT, &asked).await.unwrap_err();
        assert_eq!(error.kind, Corrupt);
    }
    assert_eq!(scratch.files(), Vec::<String>::new());
    // Neither has it, but the disk has something under its name.
    lasting.photos.lock().unwrap().clear();
    std::fs::create_dir_all(scratch.photo(&saved).parent().unwrap()).unwrap();
    std::fs::write(scratch.photo(&saved), GIF).unwrap();
    let error = photos.read(CHAT, &saved).await.unwrap_err();
    assert_eq!(error.kind, Corrupt);
}

#[tokio::test]
async fn reading_renews_a_photos_time_once_an_hour() {
    let scratch = Scratch::new();
    let photos = open(&scratch, None);
    let saved = photos.save(CHAT, image(PNG)).await.unwrap();
    let file = scratch.photo(&saved);
    let time = || std::fs::metadata(&file).unwrap().modified().unwrap();
    let written = time();
    photos.read(CHAT, &saved).await.unwrap();
    assert_eq!(time(), written);
    age(&file, 1);
    let before = time();
    photos.read(CHAT, &saved).await.unwrap();
    assert!(time() > before);
}

/// Copied photos go once unused for `maxAgeDays`, one that isn't copied
/// never.
#[tokio::test(start_paused = true)]
async fn old_photos_the_lasting_store_has_are_cleared() {
    let scratch = Scratch::new();
    let lasting = Lasting::new();
    let photos = open(&scratch, Some(&lasting));
    let old = photos.save(CHAT, image(PNG)).await.unwrap();
    let recent = photos.save(CHAT, image(GIF)).await.unwrap();
    until("both are copied", || {
        scratch.marker(&old).exists() && scratch.marker(&recent).exists()
    })
    .await;
    lasting.feels(Mood::Failing(AttachmentErrorKind::Unavailable));
    let unsaved = photos.save(CHAT, image(JPEG)).await.unwrap();
    // The whole chat's, so its folder goes too.
    let alone = attachment_key("alone", &old.attachment_id).unwrap();
    std::fs::create_dir_all(scratch.0.join("alone")).unwrap();
    std::fs::write(scratch.0.join(&alone), PNG).unwrap();
    std::fs::write(scratch.0.join(format!("{alone}.saved")), "").unwrap();
    // What a writer that died left.
    std::fs::write(scratch.0.join(".tmp/stale"), "half").unwrap();
    std::fs::write(scratch.0.join(".tmp/fresh"), "half").unwrap();

    age(&scratch.photo(&old), 8);
    age(&scratch.photo(&recent), 6);
    age(&scratch.photo(&unsaved), 400);
    age(&scratch.0.join(&alone), 8);
    age(&scratch.0.join(".tmp/stale"), 2);
    sleep(Duration::from_secs(60 * 60 + 1)).await;
    until("the old one is gone", || !scratch.photo(&old).exists()).await;
    until("the stale file is gone", || {
        !scratch.0.join(".tmp/stale").exists() && !scratch.0.join("alone").exists()
    })
    .await;
    let mut left = [
        ".tmp/fresh".to_owned(),
        key(&recent),
        format!("{}.saved", key(&recent)),
        key(&unsaved),
    ];
    left.sort();
    assert_eq!(scratch.files(), left);
    // It is read back when it is needed.
    lasting.feels(Mood::Fine);
    assert_eq!(photos.read(CHAT, &old).await.unwrap().data, PNG);
}

#[tokio::test(start_paused = true)]
async fn the_least_recently_used_are_cleared_to_fit() {
    let scratch = Scratch::new();
    let lasting = Lasting::new();
    let config = AttachmentLocalConfig {
        // Room for two and a half.
        max_bytes: (PNG.len() + 1) as u64 * 5 / 2,
        ..AttachmentLocalConfig::default()
    };
    let photos = open_with(&scratch, Some(&lasting), config, &Lines::default());
    let mut saved = Vec::new();
    for tag in 0..4 {
        saved.push(photos.save(CHAT, image(&another(tag))).await.unwrap());
    }
    until("all are copied", || {
        saved.iter().all(|photo| scratch.marker(photo).exists())
    })
    .await;
    // The oldest isn't in the lasting store any more, as far as we know. It
    // takes room, and stays.
    std::fs::remove_file(scratch.marker(&saved[0])).unwrap();
    lasting.feels(Mood::Failing(AttachmentErrorKind::Unavailable));
    for (photo, days) in saved.iter().zip([5, 2, 4, 3]) {
        age(&scratch.photo(photo), days);
    }
    // Used again, so it is the most recent.
    photos.read(CHAT, &saved[2]).await.unwrap();
    sleep(Duration::from_secs(60 * 60 + 1)).await;
    until("two are cleared", || scratch.files().len() == 3).await;
    let left: Vec<bool> = saved
        .iter()
        .map(|photo| scratch.photo(photo).exists())
        .collect();
    assert_eq!(left, [true, false, true, false]);
}

/// As in dsh, whose folder this may be. Markers from a time with a lasting
/// store change nothing.
#[tokio::test(start_paused = true)]
async fn without_a_lasting_store_no_photo_is_cleared() {
    let scratch = Scratch::new();
    let config = AttachmentLocalConfig {
        max_bytes: 1,
        ..AttachmentLocalConfig::default()
    };
    let photos = open_with(&scratch, None, config, &Lines::default());
    let saved = photos.save(CHAT, image(PNG)).await.unwrap();
    std::fs::write(scratch.marker(&saved), "").unwrap();
    std::fs::write(scratch.0.join(".tmp/stale"), "half").unwrap();
    age(&scratch.photo(&saved), 400);
    age(&scratch.0.join(".tmp/stale"), 2);
    sleep(Duration::from_secs(60 * 60 + 1)).await;
    until("the stale file is gone", || {
        !scratch.0.join(".tmp/stale").exists()
    })
    .await;
    assert!(scratch.photo(&saved).exists());
}

/// Reads and clearing at once: each read finds the photo, here or in the
/// lasting store.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_photo_cleared_while_it_is_read_is_fetched() {
    let scratch = Scratch::new();
    let lasting = Lasting::new();
    let photos = open(&scratch, Some(&lasting));
    let saved = photos.save(CHAT, image(PNG)).await.unwrap();
    until("it is copied", || scratch.marker(&saved).exists()).await;
    let folder = scratch.photo(&saved).parent().unwrap().to_owned();
    let clearing = tokio::task::spawn_blocking(move || {
        for _ in 0..300 {
            let _ = std::fs::remove_dir_all(&folder);
        }
    });
    while !clearing.is_finished() {
        assert_eq!(photos.read(CHAT, &saved).await.unwrap().data, PNG);
    }
    clearing.await.unwrap();
}

//! Photos kept in a real S3 server, and got back.
//!
//! It needs `KARAKA_TEST_S3_ENDPOINT`, `KARAKA_TEST_S3_REGION`,
//! `KARAKA_TEST_S3_BUCKET`, `KARAKA_TEST_S3_KEY_ID` and
//! `KARAKA_TEST_S3_SECRET`, naming a bucket that exists on a throwaway
//! server. Without them it says it was skipped and passes. It leaves its
//! photos there, under `karaka-test/`: the port has no way to delete one.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use karaka_attachment::{
    AttachmentBackup, AttachmentErrorKind,
    AttachmentErrorKind::{Corrupt, NotFound, ReadFailed},
    ImageMediaType,
};
use karaka_attachment_s3::{AttachmentS3Config, S3Backup};
use karaka_credentials::EnvCredentials;
use serde_json::{Value, json};

const VARIABLES: [&str; 5] = [
    "KARAKA_TEST_S3_ENDPOINT",
    "KARAKA_TEST_S3_REGION",
    "KARAKA_TEST_S3_BUCKET",
    "KARAKA_TEST_S3_KEY_ID",
    "KARAKA_TEST_S3_SECRET",
];

/// The server's row with `key` set to `value`.
fn backup_with(server: &[String], key: &str, value: Value) -> S3Backup {
    let mut row = json!({
        "endpoint": server[0], "region": server[1], "bucket": server[2],
        "prefix": "karaka-test/my photos",
        "accessKeyIdCredential": VARIABLES[3], "secretAccessKeyCredential": VARIABLES[4],
    });
    row[key] = value;
    let config = AttachmentS3Config::from_json(row.as_object().unwrap()).unwrap();
    let credentials = EnvCredentials::with_lookup(Arc::new(|name| match name {
        "WRONG" => Some("wrong".into()),
        name => std::env::var(name).ok(),
    }));
    S3Backup::new(config, Arc::new(credentials)).unwrap()
}

#[tokio::test]
async fn a_real_server_keeps_photos_and_gives_them_back() {
    let server: Vec<String> = VARIABLES
        .iter()
        .filter_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .collect();
    if server.len() < VARIABLES.len() {
        eprintln!(
            "skipped a_real_server_keeps_photos_and_gives_them_back: set {} to a throwaway S3 \
             server's to run it",
            VARIABLES.join(", ")
        );
        return;
    }
    let backup = backup_with(&server, "timeoutMs", json!(30_000));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    // A chat's id in base64, whose `=` must be encoded.
    let chat = format!("Y2hhdA-_{}==", now.as_nanos());
    let key = |name: &str| format!("{chat}/{}", name.repeat(64));
    // Large enough to take many writes.
    let photo: Vec<u8> = b"\x89PNG\r\n\x1a\n"
        .iter()
        .copied()
        .chain((0..3_000_000_u32).map(|n| (n % 251) as u8))
        .collect();
    let size = photo.len() as u64;

    // Twice, as a retry would.
    for _ in 0..2 {
        backup
            .put(&key("a"), ImageMediaType::Png, &photo)
            .await
            .unwrap();
    }
    assert!(backup.get(&key("a"), size).await.unwrap() == photo);
    let oversize = backup.get(&key("a"), size - 1).await.unwrap_err();
    assert_eq!(oversize.kind, Corrupt);

    let missing = backup.get(&key("b"), size).await.unwrap_err();
    assert_eq!(missing.kind, NotFound, "{missing}");

    // What a server says to a wrong row, printed for whoever runs this.
    for (what, wrong) in [
        (
            "bucket",
            backup_with(&server, "bucket", json!("no-such-bucket")),
        ),
        (
            "key id",
            backup_with(&server, "accessKeyIdCredential", json!("WRONG")),
        ),
        (
            "secret",
            backup_with(&server, "secretAccessKeyCredential", json!("WRONG")),
        ),
    ] {
        let put = wrong.put(&key("a"), ImageMediaType::Png, &photo).await;
        let put = put.unwrap_err();
        let get = wrong.get(&key("a"), size).await.unwrap_err();
        eprintln!("wrong {what}: put: {put}; get: {get}");
        assert_eq!(put.kind, ReadFailed, "{put}");
        // Supabase tells a `GET` of a missing bucket that the key is missing.
        if what != "bucket" || get.kind != NotFound {
            assert_eq!(get.kind, ReadFailed, "{get}");
        }
    }

    // A server may not check the time; one that does must say so.
    let hour_ago = || SystemTime::now() - Duration::from_secs(3600);
    let late = backup_with(&server, "timeoutMs", json!(30_000)).with_clock(Arc::new(hour_ago));
    match late.get(&key("a"), size).await {
        Ok(_) => eprintln!("an hour late: accepted"),
        Err(error) => {
            eprintln!("an hour late: {error}");
            assert_eq!(error.kind, AttachmentErrorKind::ReadFailed);
            assert!(error.message.contains("clock"), "{error}");
        }
    }
}

//! The reference's JSON, the errors, the limits and the in-memory photos.

use karaka_attachment::{
    AttachmentError, AttachmentErrorKind, Attachments, ImageBytes, ImageLimits, ImageMediaType,
    ImageRef, InMemoryAttachments,
};
use serde_json::{Value, json};

fn photo(id: &str) -> ImageRef {
    ImageRef::new(id, ImageMediaType::Png, 3, 320, 200)
}

/// A reference as dsh writes one with nothing optional.
fn plain() -> Value {
    json!({ "attachmentId": "photo-1", "mediaType": "image/png", "bytes": 3,
            "width": 320, "height": 200 })
}

fn with(key: &str, value: Value) -> Value {
    let mut json = plain();
    json[key] = value;
    json
}

#[test]
fn a_reference_reads_and_writes_back_the_same_json() {
    let image: ImageRef = serde_json::from_value(plain()).unwrap();
    assert_eq!(image, photo("photo-1"));
    assert_eq!(serde_json::to_string(&image).unwrap(), plain().to_string());

    let full = json!({
        "attachmentId": "photo-2",
        "mediaType": "image/webp",
        "bytes": 7_000_000_000_u64,
        "width": 1024,
        "height": 768,
        "name": "wall.webp",
        "originalDimensions": { "width": 4096, "height": 3072, "unit": "px" },
        "z": null,
        "a": [1, { "b": 2 }],
    });
    let image: ImageRef = serde_json::from_value(full.clone()).unwrap();
    assert_eq!(image.name.as_deref(), Some("wall.webp"));
    assert_eq!(image.original_dimensions.as_ref().unwrap().width, 4096);
    assert_eq!(serde_json::to_string(&image).unwrap(), full.to_string());
}

#[test]
fn every_media_type_has_dshs_name() {
    for (media_type, name) in [
        (ImageMediaType::Png, "image/png"),
        (ImageMediaType::Jpeg, "image/jpeg"),
        (ImageMediaType::Webp, "image/webp"),
        (ImageMediaType::Gif, "image/gif"),
    ] {
        assert_eq!(media_type.as_str(), name);
        assert_eq!(serde_json::to_value(media_type).unwrap(), name);
    }
}

/// Refused, not read as something else that would write back differently.
#[test]
fn a_malformed_reference_is_refused() {
    for malformed in [
        json!({ "attachmentId": "photo-1" }),
        with("attachmentId", json!(1)),
        with("mediaType", json!("image/tiff")),
        with("bytes", json!(1.5)),
        with("width", json!(-1)),
        with("name", json!(null)),
        with("originalDimensions", json!(null)),
        with("originalDimensions", json!({ "width": 1 })),
    ] {
        assert!(
            serde_json::from_value::<ImageRef>(malformed.clone()).is_err(),
            "{malformed}"
        );
    }
}

#[test]
fn a_reference_needs_an_id_and_positive_sizes() {
    assert_eq!(photo("photo-1").check(), Ok(()));
    for (image, message) in [
        (photo(""), "Attachment reference is invalid."),
        (photo("  "), "Attachment reference is invalid."),
        (
            ImageRef::new("a", ImageMediaType::Png, 0, 1, 1),
            "bytes must be a positive integer.",
        ),
        (
            ImageRef::new("a", ImageMediaType::Png, 1, 0, 1),
            "width must be a positive integer.",
        ),
        (
            ImageRef::new("a", ImageMediaType::Png, 1, 1, 0),
            "height must be a positive integer.",
        ),
    ] {
        let error = image.check().unwrap_err();
        assert_eq!(error.kind, AttachmentErrorKind::InvalidRef);
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn an_error_has_dshs_code_and_says_whether_to_try_again() {
    use AttachmentErrorKind::*;
    for (kind, code, gone, temporary) in [
        (NotFound, "ATTACHMENT_NOT_FOUND", true, false),
        (Unavailable, "ATTACHMENT_READ_FAILED", false, true),
        (ReadFailed, "ATTACHMENT_READ_FAILED", false, false),
        (Corrupt, "ATTACHMENT_CORRUPT", false, false),
        (InvalidRef, "INVALID_ATTACHMENT_REF", false, false),
    ] {
        let error = AttachmentError::new(kind, "why");
        assert_eq!(error.code(), code);
        assert_eq!(
            (error.is_gone(), error.is_temporary()),
            (gone, temporary),
            "{kind:?}"
        );
    }
}

/// The two byte limits are set by what they become in base64.
#[test]
fn the_default_limits_fit_the_providers_once_in_base64() {
    let limits = ImageLimits::default();
    let base64 = |bytes: u64| bytes.div_ceil(3) * 4;
    assert_eq!(base64(limits.max_image_bytes), 10_000_000);
    assert_eq!(base64(limits.max_chat_image_bytes), 20 * 1024 * 1024);
    assert_eq!(limits.max_image_dimension, 8000);
    assert_eq!(limits.max_images_per_message, 20);
    assert_eq!(limits.max_images_per_chat, 20);
}

#[test]
fn debug_output_says_how_many_bytes_not_which() {
    let bytes = ImageBytes {
        media_type: ImageMediaType::Gif,
        data: vec![7; 4096],
    };
    assert_eq!(
        format!("{bytes:?}"),
        "ImageBytes { media_type: Gif, data: 4096 bytes }"
    );
}

#[tokio::test]
async fn photos_in_memory_belong_to_one_chat() {
    let limits = ImageLimits {
        max_images_per_chat: 2,
        ..ImageLimits::default()
    };
    let store = InMemoryAttachments::new().with_limits(limits);
    store.insert("chat-1", photo("a"), vec![1]);
    store.insert("chat-1", photo("b"), vec![2]);
    store.insert("chat-2", photo("c"), vec![3]);
    assert_eq!(store.limits(), limits);

    let ids = ["b".to_owned(), "a".to_owned()];
    assert_eq!(
        store.lookup("chat-1", &ids).await.unwrap(),
        [photo("b"), photo("a")]
    );
    assert_eq!(
        store.read("chat-1", &photo("b")).await.unwrap(),
        ImageBytes {
            media_type: ImageMediaType::Png,
            data: vec![2]
        }
    );

    // Another chat's photo looks the same as one that never existed, and
    // fails the ids beside it.
    for id in ["c", "nope"] {
        let ids = ["a".to_owned(), id.to_owned()];
        assert!(store.lookup("chat-1", &ids).await.unwrap_err().is_gone());
        assert!(
            store
                .read("chat-1", &photo(id))
                .await
                .unwrap_err()
                .is_gone()
        );
    }

    assert!(store.remove("chat-1", "a"));
    assert!(!store.remove("chat-1", "a"));
    assert!(
        store
            .read("chat-1", &photo("a"))
            .await
            .unwrap_err()
            .is_gone()
    );
}

#[test]
fn an_images_type_is_read_from_its_signature() {
    let detect = ImageMediaType::detect;
    let webp = b"RIFF\x04\0\0\0WEBPVP8 ";
    for (data, kind) in [
        (&b"\x89PNG\r\n\x1a\n\0"[..], ImageMediaType::Png),
        (&b"\xff\xd8\xff\xe0"[..], ImageMediaType::Jpeg),
        (&webp[..], ImageMediaType::Webp),
        (&b"GIF87a."[..], ImageMediaType::Gif),
        (&b"GIF89a."[..], ImageMediaType::Gif),
    ] {
        assert_eq!(detect(data), Some(kind));
        // Cut short, it says nothing.
        assert_eq!(detect(&data[..2]), None);
    }
    for other in [
        &b""[..],
        b"<svg xmlns=",
        b"RIFF\x04\0\0\0WAVEfmt ",
        b"GIF88a",
        b"BM\0\0",
        b"{\"error\":\"gone\"}",
    ] {
        assert_eq!(detect(other), None);
    }
}

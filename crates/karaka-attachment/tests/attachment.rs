//! The reference's JSON, the errors, the limits and the in-memory photos.

use karaka_attachment::{
    AttachmentError, AttachmentErrorKind, Attachments, ImageBytes, ImageLimits, ImageMediaType,
    ImageRef, InMemoryAttachments, SaveImage, attachment_key,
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
fn an_error_has_dshs_code_and_says_what_can_be_done() {
    use AttachmentErrorKind::*;
    for (kind, code) in [
        (TooMany, "TOO_MANY_IMAGES"),
        (TotalTooLarge, "IMAGES_TOO_LARGE"),
        (InvalidImage, "INVALID_IMAGE"),
        (TypeMismatch, "IMAGE_TYPE_MISMATCH"),
        (TooLarge, "IMAGE_TOO_LARGE"),
        (DimensionTooLarge, "IMAGE_DIMENSION_TOO_LARGE"),
        (InvalidRef, "INVALID_ATTACHMENT_REF"),
        (WriteFailed, "ATTACHMENT_WRITE_FAILED"),
        (NotFound, "ATTACHMENT_NOT_FOUND"),
        (Unavailable, "ATTACHMENT_READ_FAILED"),
        (ReadFailed, "ATTACHMENT_READ_FAILED"),
        (Corrupt, "ATTACHMENT_CORRUPT"),
    ] {
        let error = AttachmentError::new(kind, "why");
        assert_eq!(error.code(), code);
        assert_eq!(error.is_gone(), kind == NotFound);
        assert_eq!(error.is_temporary(), kind == Unavailable);
        let sent = !matches!(
            kind,
            WriteFailed | NotFound | Unavailable | ReadFailed | Corrupt
        );
        assert_eq!(error.is_refusal(), sent, "{kind:?}");
    }
}

/// Applications compute the same keys, so these never change.
#[test]
fn a_photos_key_is_its_chat_and_its_hash() {
    let hash = "0123456789abcdef".repeat(4);
    let id = format!("sha256:{hash}");
    for (chat, folder) in [
        ("3f2a-Main_1", "3f2a-Main_1"),
        ("user:42", "user=3A42"),
        ("a/b c", "a=2Fb=20c"),
        ("..", "=2E=2E"),
        ("é=", "=C3=A9=3D"),
        ("%\0\\", "=25=00=5C"),
        ("x".repeat(255).as_str(), "x".repeat(255).as_str()),
    ] {
        let key = attachment_key(chat, &id).unwrap();
        assert_eq!(key, format!("{folder}/{hash}"), "{chat:?}");
    }
    for chat in ["", &"x".repeat(256), &"é".repeat(43)] {
        let error = attachment_key(chat, &id).unwrap_err();
        assert_eq!(error.kind, AttachmentErrorKind::InvalidRef);
    }
    for id in [
        "",
        "photo-1",
        &hash,
        "sha256:",
        &id[..70],
        &format!("{id}0"),
        &id.to_uppercase(),
        &format!("sha256:{}", "g".repeat(64)),
        &format!("sha256:../{}", &hash[3..]),
    ] {
        assert!(attachment_key("chat", id).is_err(), "{id}");
    }
}

#[test]
fn each_limit_is_checked_and_says_what_it_is() {
    let limits = ImageLimits {
        max_image_bytes: 2_500_000,
        max_image_dimension: 100,
        max_images_per_message: 1,
        max_images_per_chat: 2,
        max_chat_image_bytes: 3_000_000,
    };
    let of = |bytes: u64| ImageRef::new("a", ImageMediaType::Png, bytes, 1, 1);
    let chat = |held: &[ImageRef], added: &[ImageRef]| limits.check_chat(held, added.iter());
    for passes in [
        limits.check_bytes(2_500_000),
        limits.check_dimensions(100, 100),
        limits.check_message(1),
        chat(&[of(1_000_000)], &[of(2_000_000)]),
        chat(&[], &[]),
    ] {
        assert_eq!(passes, Ok(()));
    }
    use AttachmentErrorKind::*;
    let side = "An image can be at most 100 pixels on each side.";
    for (refused, kind, message) in [
        (
            limits.check_bytes(2_500_001),
            TooLarge,
            "An image can be at most 2.5 MB.",
        ),
        (limits.check_dimensions(101, 1), DimensionTooLarge, side),
        (limits.check_dimensions(1, 101), DimensionTooLarge, side),
        (
            limits.check_message(2),
            TooMany,
            "A message can have at most 1 image.",
        ),
        (
            chat(&[of(1), of(1)], &[of(1)]),
            TooMany,
            "A chat can have at most 2 images, and this one has 2. Start a new chat to send more.",
        ),
        (
            chat(&[of(1_000_001)], &[of(2_000_000)]),
            TotalTooLarge,
            "The images in a chat can add up to at most 3 MB. Start a new chat to send more.",
        ),
        (
            chat(&[of(u64::MAX)], &[of(1)]),
            TotalTooLarge,
            "The images in a chat can add up to at most 3 MB. Start a new chat to send more.",
        ),
    ] {
        assert_eq!(refused, Err(AttachmentError::new(kind, message)));
    }
}

/// What bounds the size of a prompt's request.
#[test]
fn a_messages_base64_is_bounded_by_the_strictest_limits() {
    // The chat's bytes, and a 4-character end for each image.
    let default = ImageLimits::default();
    assert_eq!(default.max_message_base64(), 20_971_520 + 80);
    let one = ImageLimits {
        max_images_per_message: 1,
        ..default
    };
    assert_eq!(one.max_message_base64(), 10_000_004);
    assert_eq!(
        one.too_large_message(),
        "The images in a message can add up to at most 7.5 MB."
    );
    let endless = ImageLimits {
        max_image_bytes: u64::MAX,
        max_chat_image_bytes: u64::MAX,
        ..default
    };
    assert_eq!(endless.max_message_base64(), u64::MAX);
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
    let image = SaveImage {
        media_type: ImageMediaType::Gif,
        data: vec![7; 4096].into(),
        name: None,
    };
    assert_eq!(
        format!("{image:?}"),
        "SaveImage { media_type: Gif, data: 4096 bytes, name: None }"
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

    assert_eq!(
        store.read("chat-1", &photo("b")).await.unwrap(),
        ImageBytes {
            media_type: ImageMediaType::Png,
            data: vec![2]
        }
    );

    // Another chat's photo looks the same as one that never existed.
    for id in ["c", "nope"] {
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

    // Its host sets them; nobody saves here.
    let image = SaveImage {
        media_type: ImageMediaType::Png,
        data: vec![1].into(),
        name: None,
    };
    let error = store.save("chat-1", image).await.unwrap_err();
    assert_eq!(error.kind, AttachmentErrorKind::WriteFailed);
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

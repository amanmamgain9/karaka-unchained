//! AWS Signature Version 4 for S3, in the `Authorization` header.
//!
//! The steps, and the examples the tests check:
//! <https://docs.aws.amazon.com/AmazonS3/latest/developerguide/sig-v4-header-based-auth.html>

use std::time::{SystemTime, UNIX_EPOCH};

use ring::{digest, hmac};

/// The access keys that sign a request. No `Debug`: the secret is one.
pub(crate) struct AccessKeys {
    pub id: String,
    pub secret: String,
}

/// The parts of a request that a signature covers. It has no query, since
/// neither of Karaka's requests does.
pub(crate) struct Request<'a> {
    pub method: &'a str,
    /// As it is sent, from [`encode_path`].
    pub path: &'a str,
    /// Lower-case names, in alphabetical order, `host` among them.
    pub headers: &'a [(&'a str, &'a str)],
    /// The body's [`sha256_hex`].
    pub payload_hash: &'a str,
}

/// The `Authorization` header for `request`, sent at `timestamp`.
pub(crate) fn authorization(
    keys: &AccessKeys,
    region: &str,
    timestamp: &str,
    request: &Request<'_>,
) -> String {
    let names: Vec<&str> = request.headers.iter().map(|(name, _)| *name).collect();
    let signed_headers = names.join(";");
    let headers: String = request
        .headers
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect();
    // The empty line is the query.
    let canonical_request = format!(
        "{}\n{}\n\n{headers}\n{signed_headers}\n{}",
        request.method, request.path, request.payload_hash
    );

    let date = &timestamp[..8];
    let scope = format!("{date}/{region}/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{timestamp}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let mut key = hmac_sha256(format!("AWS4{}", keys.secret).as_bytes(), date);
    for part in [region, "s3", "aws4_request"] {
        key = hmac_sha256(key.as_ref(), part);
    }
    let signature = hex(hmac_sha256(key.as_ref(), &string_to_sign).as_ref());

    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, \
         Signature={signature}",
        keys.id
    )
}

/// `time` as `x-amz-date` has it, such as `20130524T000000Z`.
pub(crate) fn timestamp(time: SystemTime) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // `Fri, 24 May 2013 00:00:00 GMT`. It can't write a time before 1970.
    let date = httpdate::fmt_http_date(time.max(UNIX_EPOCH));
    let month = MONTHS.iter().position(|month| *month == &date[8..11]);
    format!(
        "{}{:02}{}T{}Z",
        &date[12..16],
        month.map_or(0, |index| index + 1),
        &date[5..7],
        date[17..25].replace(':', "")
    )
}

/// `path` percent-encoded once, as S3 signs it: every byte but `A-Z a-z 0-9
/// - . _ ~` and the `/` between segments.
pub(crate) fn encode_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte == b'/' || is_unreserved(byte) {
            encoded.push(byte.into());
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub(crate) fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~".contains(&byte)
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, data).as_ref())
}

fn hmac_sha256(key: &[u8], data: &str) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const TIMESTAMP: &str = "20130524T000000Z";
    const HOST: &str = "examplebucket.s3.amazonaws.com";
    const EMPTY_HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    /// The keys of AWS's examples, published to be tested with.
    fn sign(request: &Request<'_>) -> String {
        let keys = AccessKeys {
            id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        };
        authorization(&keys, "us-east-1", TIMESTAMP, request)
    }

    /// "Example: GET Object", from the page in the module docs.
    #[test]
    fn awss_get_object_example_signs_as_published() {
        assert_eq!(sha256_hex(b""), EMPTY_HASH);
        let authorization = sign(&Request {
            method: "GET",
            path: &encode_path("/test.txt"),
            headers: &[
                ("host", HOST),
                ("range", "bytes=0-9"),
                ("x-amz-content-sha256", EMPTY_HASH),
                ("x-amz-date", TIMESTAMP),
            ],
            payload_hash: EMPTY_HASH,
        });
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 \
             Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    /// "Example: PUT Object", from the page in the module docs.
    #[test]
    fn awss_put_object_example_signs_as_published() {
        let hash = sha256_hex(b"Welcome to Amazon S3.");
        assert_eq!(
            hash,
            "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072"
        );
        let authorization = sign(&Request {
            method: "PUT",
            path: &encode_path("/test$file.text"),
            headers: &[
                ("date", "Fri, 24 May 2013 00:00:00 GMT"),
                ("host", HOST),
                ("x-amz-content-sha256", &hash),
                ("x-amz-date", TIMESTAMP),
                ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
            ],
            payload_hash: &hash,
        });
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 \
             Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
             SignedHeaders=date;host;x-amz-content-sha256;x-amz-date;x-amz-storage-class, \
             Signature=98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
        );
    }

    #[test]
    fn a_path_is_encoded_once_byte_by_byte() {
        for (path, encoded) in [
            ("/photos/chat-1/0af9", "/photos/chat-1/0af9"),
            ("/A-Za_z0.9~", "/A-Za_z0.9~"),
            ("/Y2hhdA==/x", "/Y2hhdA%3D%3D/x"),
            ("/a b+c", "/a%20b%2Bc"),
            ("/50%/%3D", "/50%25/%253D"),
            ("/!'()*:@&$,;?#", "/%21%27%28%29%2A%3A%40%26%24%2C%3B%3F%23"),
            ("/é", "/%C3%A9"),
        ] {
            assert_eq!(encode_path(path), encoded);
        }
    }

    #[test]
    fn a_timestamp_is_utc_to_the_second() {
        for (seconds, expected) in [
            (0, "19700101T000000Z"),
            (951_782_400, "20000229T000000Z"),
            (1_369_353_600, TIMESTAMP),
            (1_798_761_599, "20261231T235959Z"),
        ] {
            let time = UNIX_EPOCH + Duration::from_millis(seconds * 1000 + 999);
            assert_eq!(timestamp(time), expected);
        }
        assert_eq!(
            timestamp(UNIX_EPOCH - Duration::from_secs(1)),
            "19700101T000000Z"
        );
    }
}

//! Service tokens, held to `docs/service-tokens.md`: the shared vectors,
//! generated once with test-only keys and verified, never re-signed, and
//! the round trips of the signer.

use std::path::PathBuf;

use karaka_jws::{SigningKey, encode_url, pem};
use karaka_server_auth::token::{
    Grant, Keys, MAX_TOKEN_BYTES, Party, Purpose, Refusal, Signer, Verifier, verify_grant,
};
use serde_json::{Value, json};

const KARAKA_ID: &str = "test";
const APPLICATION_ID: &str = "test-app";
const NOW: u64 = 1_800_000_000;

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/service-tokens.json")
}

fn vectors() -> Value {
    serde_json::from_str(&std::fs::read_to_string(vectors_path()).unwrap()).unwrap()
}

fn purpose(name: &str) -> Purpose {
    Purpose::ALL
        .into_iter()
        .find(|purpose| purpose.name() == name)
        .unwrap_or_else(|| panic!("no purpose {name}"))
}

fn keys(vectors: &Value, of: &str) -> Keys {
    let key = &vectors["keys"][of];
    Keys::new([(
        key["kid"].as_str().unwrap(),
        key["publicKey"].as_str().unwrap(),
    )])
    .unwrap()
}

fn parties(signer: &str) -> (Party, Party) {
    let karaka = Party::Karaka(KARAKA_ID.into());
    let app = Party::App(APPLICATION_ID.into());
    if signer == "karaka" {
        (karaka, app)
    } else {
        (app, karaka)
    }
}

/// Every token vector verifies to what it says, at its `now`.
#[test]
fn the_shared_vectors_verify_as_they_say() {
    let vectors = vectors();
    // One case per refusal code; a repeat stands for REPLAYED.
    let tokens = vectors["tokens"].as_array().unwrap();
    for refusal in [
        Refusal::Missing,
        Refusal::TooLarge,
        Refusal::Malformed,
        Refusal::Header,
        Refusal::Key,
        Refusal::Signature,
        Refusal::Issuer,
        Refusal::Audience,
        Refusal::Time,
        Refusal::Grant,
    ] {
        assert!(
            tokens.iter().any(|case| case["expect"] == refusal.code()),
            "no vector for {refusal}"
        );
    }
    assert!(tokens.iter().any(|case| case["repeat"] == true));
    // And a valid one per purpose.
    for purpose in Purpose::ALL {
        assert!(
            tokens
                .iter()
                .any(|case| case["expect"] == "ok" && case["purpose"] == purpose.name()),
            "no valid vector for {}",
            purpose.name()
        );
    }
    for case in vectors["tokens"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let signer = case["signer"].as_str().unwrap();
        let (from, to) = parties(signer);
        let verifier = Verifier::new(from, to, keys(&vectors, signer));
        let token = case["token"].as_str().unwrap();
        let purpose = purpose(case["purpose"].as_str().unwrap());
        let now = case["now"].as_u64().unwrap();
        let result = verifier.verify(token, purpose, now);
        match case["expect"].as_str().unwrap() {
            "ok" => {
                let verified = result.unwrap_or_else(|refusal| panic!("{name}: {refusal}"));
                assert_eq!(verified.grant.as_deref(), case["grant"].as_str(), "{name}");
                if case["repeat"] == true {
                    assert_eq!(
                        verifier.verify(token, purpose, now),
                        Err(Refusal::Replayed),
                        "{name}"
                    );
                }
            }
            code => assert_eq!(result.map_err(Refusal::code), Err(code), "{name}"),
        }
    }
    for case in vectors["grants"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let result = verify_grant(
            case["token"].as_str().unwrap(),
            APPLICATION_ID,
            &keys(&vectors, "app"),
            case["now"].as_u64().unwrap(),
        );
        match case["expect"].as_str().unwrap() {
            "ok" => {
                let grant = result.unwrap_or_else(|refusal| panic!("{name}: {refusal}"));
                assert_eq!(grant.user_id, case["delegation"]["userId"], "{name}");
                assert_eq!(grant.request_id, case["delegation"]["requestId"], "{name}");
            }
            code => assert_eq!(result.map_err(Refusal::code), Err(code), "{name}"),
        }
    }
}

/// The TypeScript SDK's tokens and grant (`ts-signed.json`, written by
/// `@karaka-ai/sdk`'s `scripts/sign-ts-vectors.mjs` with the shared
/// vectors' test-only keys) verify here, and the parsing edges it signed by
/// hand give the code the TypeScript verifier gives.
#[test]
fn the_typescript_sides_tokens_verify_here() {
    let vectors = vectors();
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/ts-signed.json");
    let signed: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let tokens = signed["tokens"].as_array().unwrap();
    for purpose in Purpose::ALL {
        assert!(
            tokens
                .iter()
                .any(|case| case["expect"] == "ok" && case["purpose"] == purpose.name()),
            "no TypeScript token for {}",
            purpose.name()
        );
    }
    for case in tokens {
        let name = case["name"].as_str().unwrap();
        let signer = case["signer"].as_str().unwrap();
        let (from, to) = parties(signer);
        let verifier = Verifier::new(from, to, keys(&vectors, signer));
        let token = case["token"].as_str().unwrap();
        let purpose = purpose(case["purpose"].as_str().unwrap());
        let result = verifier.verify(token, purpose, case["now"].as_u64().unwrap());
        match case["expect"].as_str().unwrap() {
            "ok" => {
                let verified = result.unwrap_or_else(|refusal| panic!("{name}: {refusal}"));
                assert_eq!(verified.grant.as_deref(), case["grant"].as_str(), "{name}");
                assert_eq!(verified.exp - verified.iat, 60, "{name}");
            }
            code => assert_eq!(result.map_err(Refusal::code), Err(code), "{name}"),
        }
    }
    for case in signed["grants"].as_array().unwrap() {
        let grant = verify_grant(
            case["token"].as_str().unwrap(),
            APPLICATION_ID,
            &keys(&vectors, "app"),
            case["now"].as_u64().unwrap(),
        )
        .unwrap();
        assert_eq!(grant.tenant_id, case["delegation"]["tenantId"]);
        assert_eq!(grant.user_id, case["delegation"]["userId"]);
        assert_eq!(grant.chat_id, case["delegation"]["chatId"]);
        assert_eq!(grant.request_id, case["delegation"]["requestId"]);
    }
}

/// Each side signs every purpose it signs, and the other side's verifier
/// takes it; every attempt is a fresh token, so a retry passes the replay
/// cache.
#[test]
fn signed_tokens_round_trip_and_each_attempt_is_fresh() {
    let vectors = vectors();
    for signer_name in ["karaka", "app"] {
        let key = &vectors["keys"][signer_name];
        let signer = Signer::new(
            key["kid"].as_str().unwrap(),
            SigningKey::from_pkcs8_pem(key["privateKey"].as_str().unwrap()).unwrap(),
        );
        let (from, to) = parties(signer_name);
        let verifier = Verifier::new(from.clone(), to.clone(), keys(&vectors, signer_name));
        for purpose in Purpose::ALL
            .into_iter()
            .filter(|purpose| purpose.signed_by_karaka() == (signer_name == "karaka"))
        {
            for _attempt in 0..2 {
                let token = signer.sign(&from, &to, purpose, None, NOW).unwrap();
                assert!(token.len() < MAX_TOKEN_BYTES);
                verifier.verify(&token, purpose, NOW + 1).unwrap();
            }
            // Signed for one purpose, it opens no other.
            let token = signer.sign(&from, &to, purpose, None, NOW).unwrap();
            for other in Purpose::ALL.into_iter().filter(|other| *other != purpose) {
                assert!(
                    verifier.verify(&token, other, NOW).is_err(),
                    "{purpose:?} as {other:?}"
                );
            }
        }
        // Neither side signs the other's purposes, nor a grant where none goes.
        let wrong = if signer_name == "karaka" {
            Purpose::AssessmentWork
        } else {
            Purpose::Usage
        };
        assert!(signer.sign(&from, &to, wrong, None, NOW).is_err());
        if signer_name == "karaka" {
            assert!(
                signer
                    .sign(&from, &to, Purpose::Usage, Some("g"), NOW)
                    .is_err()
            );
        }
    }
}

/// The application issues a grant; Karaka carries it unopened on a tools
/// call; the application finds its grant again.
#[test]
fn a_grant_rides_a_tools_call_unopened() {
    let vectors = vectors();
    let app_key = &vectors["keys"]["app"];
    let app = Signer::new(
        app_key["kid"].as_str().unwrap(),
        SigningKey::from_pkcs8_pem(app_key["privateKey"].as_str().unwrap()).unwrap(),
    );
    let grant = Grant {
        tenant_id: "tenant".into(),
        user_id: "user".into(),
        chat_id: "chat".into(),
        request_id: "request-1".into(),
    };
    let issued = app.issue_grant(APPLICATION_ID, &grant, NOW, 900).unwrap();
    assert!(app.issue_grant(APPLICATION_ID, &grant, NOW, 901).is_err());
    let karaka_key = &vectors["keys"]["karaka"];
    let karaka = Signer::new(
        karaka_key["kid"].as_str().unwrap(),
        SigningKey::from_pkcs8_pem(karaka_key["privateKey"].as_str().unwrap()).unwrap(),
    );
    let (from, to) = parties("karaka");
    let token = karaka
        .sign(&from, &to, Purpose::Tools, Some(&issued), NOW)
        .unwrap();
    let verified = Verifier::new(from, to, keys(&vectors, "karaka"))
        .verify(&token, Purpose::Tools, NOW)
        .unwrap();
    let carried = verified.grant.unwrap();
    assert_eq!(
        verify_grant(&carried, APPLICATION_ID, &keys(&vectors, "app"), NOW + 600).unwrap(),
        grant
    );
    // Past its 900 s, and the skew, it is refused.
    assert_eq!(
        verify_grant(&carried, APPLICATION_ID, &keys(&vectors, "app"), NOW + 911),
        Err(Refusal::Grant)
    );
}

#[test]
fn a_verifier_without_keys_refuses_everything() {
    let vectors = vectors();
    let (from, to) = parties("karaka");
    let verifier = Verifier::new(from, to, Keys::default());
    let token = vectors["tokens"][0]["token"].as_str().unwrap();
    assert_eq!(
        verifier.verify(token, Purpose::Tools, NOW),
        Err(Refusal::Key)
    );
}

// --- The generator, run once: `KARAKA_WRITE_VECTORS=1 cargo test -p
// karaka-server-auth --test service_tokens -- --ignored`. ---

/// A token with any header and claims, signed with `key`: for the vectors.
fn raw(key: &SigningKey, header: &Value, claims: &Value) -> String {
    let input = format!(
        "{}.{}",
        encode_url(header.to_string().as_bytes()),
        encode_url(claims.to_string().as_bytes())
    );
    let signature = key.sign(input.as_bytes()).unwrap();
    format!("{input}.{}", encode_url(&signature))
}

#[test]
#[ignore = "writes the vector file; run once"]
fn generate_the_vectors() {
    assert_eq!(std::env::var("KARAKA_WRITE_VECTORS").as_deref(), Ok("1"));
    let generate = |kid: &str| {
        let der = SigningKey::generate_pkcs8().unwrap();
        let key = SigningKey::from_pkcs8_der(&der).unwrap();
        let entry = json!({ "kid": kid, "privateKey": pem("PRIVATE KEY", &der), "publicKey": key.public_key_pem() });
        (key, entry)
    };
    let (karaka, karaka_entry) = generate("karaka-test-1");
    let (app, app_entry) = generate("app-test-1");
    let (other, other_entry) = generate("other-test-1");
    let karaka_signer = Signer::new(
        "karaka-test-1",
        SigningKey::from_pkcs8_pem(karaka_entry["privateKey"].as_str().unwrap()).unwrap(),
    );
    let app_signer = Signer::new(
        "app-test-1",
        SigningKey::from_pkcs8_pem(app_entry["privateKey"].as_str().unwrap()).unwrap(),
    );
    let (k, a) = parties("karaka");
    let mut tokens = Vec::new();
    let mut push = |name: &str,
                    token: String,
                    signer: &str,
                    purpose: &str,
                    now: u64,
                    expect: &str| {
        tokens.push(json!({ "name": name, "token": token, "signer": signer, "purpose": purpose, "now": now, "expect": expect }));
    };
    for purpose in Purpose::ALL {
        let (signer, from, to, who) = if purpose.signed_by_karaka() {
            (&karaka_signer, &k, &a, "karaka")
        } else {
            (&app_signer, &a, &k, "app")
        };
        push(
            &format!("valid {}", purpose.name()),
            signer.sign(from, to, purpose, None, NOW).unwrap(),
            who,
            purpose.name(),
            NOW + 1,
            "ok",
        );
    }
    let grant = app_signer
        .issue_grant(
            APPLICATION_ID,
            &Grant {
                tenant_id: "tenant".into(),
                user_id: "user".into(),
                chat_id: "chat".into(),
                request_id: "request-1".into(),
            },
            NOW,
            900,
        )
        .unwrap();
    let base = |purpose: &str| {
        json!({
            "iss": "karaka:test", "sub": "karaka:test", "aud": format!("app:test-app:{purpose}"),
            "purpose": purpose, "iat": NOW, "exp": NOW + 60, "jti": "6d1a7b6e-0c3e-4a8f-9a55-3f1f2c0d9b10",
        })
    };
    let header = json!({ "alg": "ES256", "kid": "karaka-test-1", "typ": "karaka-service+jwt" });
    let mut with_grant = base("tools");
    with_grant["grant"] = json!(grant);
    tokens.push(json!({ "name": "valid tools with a grant", "token": raw(&karaka, &header, &with_grant), "signer": "karaka", "purpose": "tools", "now": NOW, "expect": "ok", "grant": grant, "repeat": true }));
    let mut bad = |name: &str,
                   header: &Value,
                   claims: &Value,
                   key: &SigningKey,
                   now: u64,
                   purpose: &str,
                   expect: &str| {
        tokens.push(json!({ "name": name, "token": raw(key, header, claims), "signer": "karaka", "purpose": purpose, "now": now, "expect": expect }));
    };
    bad(
        "alg HS256",
        &json!({ "alg": "HS256", "kid": "karaka-test-1", "typ": "karaka-service+jwt" }),
        &base("usage"),
        &karaka,
        NOW,
        "usage",
        "SERVICE_TOKEN_HEADER",
    );
    bad(
        "typ JWT",
        &json!({ "alg": "ES256", "kid": "karaka-test-1", "typ": "JWT" }),
        &base("usage"),
        &karaka,
        NOW,
        "usage",
        "SERVICE_TOKEN_HEADER",
    );
    bad(
        "a jku header",
        &json!({ "alg": "ES256", "kid": "karaka-test-1", "typ": "karaka-service+jwt", "jku": "https://example.invalid/keys" }),
        &base("usage"),
        &karaka,
        NOW,
        "usage",
        "SERVICE_TOKEN_HEADER",
    );
    bad(
        "no kid",
        &json!({ "alg": "ES256", "typ": "karaka-service+jwt" }),
        &base("usage"),
        &karaka,
        NOW,
        "usage",
        "SERVICE_TOKEN_HEADER",
    );
    bad(
        "an unknown kid",
        &json!({ "alg": "ES256", "kid": "other-test-1", "typ": "karaka-service+jwt" }),
        &base("usage"),
        &other,
        NOW,
        "usage",
        "SERVICE_TOKEN_KEY",
    );
    bad(
        "another key's signature",
        &header,
        &base("usage"),
        &other,
        NOW,
        "usage",
        "SERVICE_TOKEN_SIGNATURE",
    );
    let mut issuer = base("usage");
    issuer["iss"] = json!("karaka:elsewhere");
    bad(
        "another issuer",
        &header,
        &issuer,
        &karaka,
        NOW,
        "usage",
        "SERVICE_TOKEN_ISSUER",
    );
    bad(
        "another purpose's audience",
        &header,
        &base("usage"),
        &karaka,
        NOW,
        "tools",
        "SERVICE_TOKEN_AUDIENCE",
    );
    let mut purpose_claim = base("usage");
    purpose_claim["purpose"] = json!("tools");
    bad(
        "a purpose that disagrees with aud",
        &header,
        &purpose_claim,
        &karaka,
        NOW,
        "usage",
        "SERVICE_TOKEN_AUDIENCE",
    );
    bad(
        "expired past the skew",
        &header,
        &base("usage"),
        &karaka,
        NOW + 71,
        "usage",
        "SERVICE_TOKEN_TIME",
    );
    bad(
        "expired 10 s ago, inside the skew",
        &header,
        &base("usage"),
        &karaka,
        NOW + 70,
        "usage",
        "ok",
    );
    bad(
        "issued past the skew",
        &header,
        &base("usage"),
        &karaka,
        NOW - 11,
        "usage",
        "SERVICE_TOKEN_TIME",
    );
    bad(
        "issued 10 s ahead, inside the skew",
        &header,
        &base("usage"),
        &karaka,
        NOW - 10,
        "usage",
        "ok",
    );
    let mut long = base("usage");
    long["exp"] = json!(NOW + 61);
    bad(
        "living over 60 s",
        &header,
        &long,
        &karaka,
        NOW,
        "usage",
        "SERVICE_TOKEN_TIME",
    );
    let mut no_jti = base("usage");
    no_jti.as_object_mut().unwrap().remove("jti");
    bad(
        "no jti",
        &header,
        &no_jti,
        &karaka,
        NOW,
        "usage",
        "SERVICE_TOKEN_TIME",
    );
    let mut usage_grant = base("usage");
    usage_grant["grant"] = json!(grant);
    bad(
        "a grant on usage",
        &header,
        &usage_grant,
        &karaka,
        NOW,
        "usage",
        "SERVICE_TOKEN_GRANT",
    );
    let mut number_grant = base("tools");
    number_grant["grant"] = json!(7);
    bad(
        "a grant that isn't a string",
        &header,
        &number_grant,
        &karaka,
        NOW,
        "tools",
        "SERVICE_TOKEN_GRANT",
    );
    tokens.push(json!({ "name": "no token", "token": "", "signer": "karaka", "purpose": "usage", "now": NOW, "expect": "SERVICE_TOKEN_MISSING" }));
    tokens.push(json!({ "name": "two parts", "token": "e30.e30", "signer": "karaka", "purpose": "usage", "now": NOW, "expect": "SERVICE_TOKEN_MALFORMED" }));
    tokens.push(json!({ "name": "over 12,000 bytes", "token": "a".repeat(MAX_TOKEN_BYTES + 1), "signer": "karaka", "purpose": "usage", "now": NOW, "expect": "SERVICE_TOKEN_TOO_LARGE" }));

    let grant_header = json!({ "alg": "ES256", "kid": "app-test-1", "typ": "karaka-grant+jwt" });
    let grant_claims = |exp: u64| {
        json!({
            "iss": "app:test-app", "aud": "app:test-app", "purpose": "grant", "iat": NOW, "exp": exp,
            "jti": "1b4e28ba-2fa1-41d2-883f-0016d3cca427",
            "delegation": { "tenantId": "tenant", "userId": "user", "chatId": "chat", "requestId": "request-1" },
        })
    };
    let delegation = json!({ "tenantId": "tenant", "userId": "user", "chatId": "chat", "requestId": "request-1" });
    let grants = json!([
        { "name": "valid grant", "token": grant, "now": NOW + 600, "expect": "ok", "delegation": delegation },
        { "name": "a grant 10 s past 900 s, inside the skew", "token": grant, "now": NOW + 910, "expect": "ok", "delegation": delegation },
        { "name": "a grant past 900 s", "token": grant, "now": NOW + 911, "expect": "SERVICE_TOKEN_GRANT" },
        { "name": "a grant living over 900 s", "token": raw(&app, &grant_header, &grant_claims(NOW + 901)), "now": NOW, "expect": "SERVICE_TOKEN_GRANT" },
        { "name": "a grant with a service typ", "token": raw(&app, &json!({ "alg": "ES256", "kid": "app-test-1", "typ": "karaka-service+jwt" }), &grant_claims(NOW + 900)), "now": NOW, "expect": "SERVICE_TOKEN_GRANT" },
        { "name": "a grant another key signed", "token": raw(&other, &grant_header, &grant_claims(NOW + 900)), "now": NOW, "expect": "SERVICE_TOKEN_GRANT" },
    ]);
    let file = json!({
        "note": "TEST-ONLY KEYS, generated for these vectors and used nowhere else. They are not secrets. The contract is docs/service-tokens.md.",
        "karakaId": KARAKA_ID,
        "applicationId": APPLICATION_ID,
        "keys": { "karaka": karaka_entry, "app": app_entry, "other": other_entry },
        "tokens": tokens,
        "grants": grants,
    });
    std::fs::write(
        vectors_path(),
        serde_json::to_string_pretty(&file).unwrap() + "\n",
    )
    .unwrap();
}

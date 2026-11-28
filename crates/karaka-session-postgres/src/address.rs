//! The connection URL and the storage identifiers, checked as the plugin's
//! store checks them before it connects. (Play This Life:
//! `karaka/plugins/session-postgres/store.mjs`, the `PostgresSessionStore`
//! constructor.)
//!
//! Node reads the URL with WHATWG's `new URL`. A `postgres:` URL is not one
//! of WHATWG's special schemes, so its host is kept as written, not
//! lowercased or decoded, and that is what the checks compare. The parts
//! are taken from the URL here the same way; what isn't ported is WHATWG's
//! percent-encoding of characters a URL shouldn't hold raw, such as a
//! space in the user name, which only changes the revision source below.

use ring::digest::{SHA256, digest};

/// The hosts on which the plugin allows a connection without TLS.
const LOOPBACK: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

/// A Postgres connection URL, in the parts the checks read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Address {
    /// Lowercased, without the colon.
    pub scheme: String,
    /// Before the first `:` of the user info, as written.
    pub username: String,
    /// As written; an IPv6 address keeps its brackets.
    pub hostname: String,
    pub port: Option<u16>,
    /// From the `/` after the host up to `?` or `#`; empty when there is
    /// none.
    pub pathname: String,
    /// The query and fragment, as written.
    pub rest: String,
}

impl Address {
    /// Reads `url`, refusing what `new URL` refuses with its message.
    pub fn parse(url: &str) -> Result<Self, String> {
        let invalid = || "Invalid URL".to_owned();
        let (scheme, after) = url.split_once(':').ok_or_else(invalid)?;
        let valid_scheme = scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if !valid_scheme {
            return Err(invalid());
        }
        let scheme = scheme.to_ascii_lowercase();
        let Some(after) = after.strip_prefix("//") else {
            // No authority: `postgres:x` has an empty host.
            let (pathname, rest) = split_path(after);
            return Ok(Self {
                scheme,
                username: String::new(),
                hostname: String::new(),
                port: None,
                pathname: pathname.to_owned(),
                rest: rest.to_owned(),
            });
        };
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let (authority, remainder) = after.split_at(end);
        let (userinfo, host_port) = match authority.rfind('@') {
            Some(at) => (&authority[..at], &authority[at + 1..]),
            None => ("", authority),
        };
        let username = userinfo.split(':').next().unwrap_or_default().to_owned();
        let (hostname, port) = if host_port.starts_with('[') {
            let close = host_port.find(']').ok_or_else(invalid)?;
            let (hostname, port) = host_port.split_at(close + 1);
            match port {
                "" => (hostname, None),
                port => (hostname, Some(port.strip_prefix(':').ok_or_else(invalid)?)),
            }
        } else {
            match host_port.rsplit_once(':') {
                Some((hostname, port)) => (hostname, Some(port)),
                None => (host_port, None),
            }
        };
        let port = match port {
            None | Some("") => None,
            Some(port) if port.bytes().all(|b| b.is_ascii_digit()) => {
                Some(port.parse::<u16>().map_err(|_| invalid())?)
            }
            Some(_) => return Err(invalid()),
        };
        if !userinfo.is_empty() && hostname.is_empty() {
            return Err(invalid());
        }
        let (pathname, rest) = split_path(remainder);
        Ok(Self {
            scheme,
            username,
            hostname: hostname.to_owned(),
            port,
            pathname: pathname.to_owned(),
            rest: rest.to_owned(),
        })
    }

    /// The host and its port, as WHATWG's `host` has them.
    pub fn host(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.hostname),
            None => self.hostname.clone(),
        }
    }

    /// The URL again, signed in as `user` with `password`: what
    /// `provision.mjs` writes after setting `username` and `password`.
    pub fn with_login(&self, user: &str, password: &str) -> String {
        format!(
            "{}://{user}:{password}@{}{}{}",
            self.scheme,
            self.host(),
            self.pathname,
            self.rest
        )
    }

    /// Whether the host is one of the loopback names the plugin allows
    /// without TLS.
    pub fn is_loopback(&self) -> bool {
        LOOPBACK.contains(&self.hostname.as_str())
    }
}

/// The path, and the query and fragment after it.
fn split_path(text: &str) -> (&str, &str) {
    let end = text.find(['?', '#']).unwrap_or(text.len());
    text.split_at(end)
}

/// The checks the store's constructor makes, in its order, with its
/// messages: the scheme, TLS outside loopback, Supabase's transaction
/// pooler, and the identifiers.
pub(crate) fn check(address: &Address, tls: bool, identifiers: [&str; 3]) -> Result<(), String> {
    if address.scheme != "postgres" && address.scheme != "postgresql" {
        return Err("Use a Postgres connection URL.".into());
    }
    if !tls && !address.is_loopback() {
        return Err("Karaka requires verified TLS outside loopback.".into());
    }
    if address.hostname.ends_with(".pooler.supabase.com") && address.port == Some(6543) {
        return Err(
            "Karaka requires a direct connection or the Supabase session pooler on port 5432."
                .into(),
        );
    }
    if !identifiers
        .iter()
        .all(|identifier| is_identifier(identifier))
    {
        return Err("Invalid Postgres storage identifier.".into());
    }
    Ok(())
}

/// `/^[a-z][a-z0-9_]{0,39}$/`: a name that needs no quoting, so it is
/// written into SQL as it is.
pub(crate) fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && name.len() <= 40
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// What the store's revisions start with: the SHA-256, in hex, of
/// `host/username` + `pathname/schema/prefix`, so two stores' revisions
/// never match. (store.mjs: `source`.)
pub(crate) fn source(address: &Address, schema: &str, prefix: &str) -> String {
    let text = format!(
        "{}/{}{}/{schema}/{prefix}",
        address.host(),
        address.username,
        address.pathname
    );
    digest(&SHA256, text.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(url: &str) -> Address {
        Address::parse(url).unwrap()
    }

    #[test]
    fn the_parts_are_taken_as_written() {
        let address = parse("postgresql://user.ref:secret@db.example.com:5432/postgres?x=1#f");
        assert_eq!(address.scheme, "postgresql");
        assert_eq!(address.username, "user.ref");
        assert_eq!(address.hostname, "db.example.com");
        assert_eq!(address.port, Some(5432));
        assert_eq!(address.host(), "db.example.com:5432");
        assert_eq!(address.pathname, "/postgres");
        assert_eq!(address.rest, "?x=1#f");
        // A non-special scheme keeps its host's case.
        assert_eq!(parse("POSTGRES://LocalHost/db").hostname, "LocalHost");
        assert_eq!(parse("POSTGRES://LocalHost/db").scheme, "postgres");
        assert_eq!(parse("postgres://[::1]:6000").hostname, "[::1]");
        assert_eq!(parse("postgres://[::1]:6000").pathname, "");
        // A port is a number, so leading zeros go.
        assert_eq!(parse("postgres://h:05432/d").host(), "h:5432");
        for bad in [
            "no scheme",
            "1x://h",
            "postgres://h:port/d",
            "postgres://h:70000",
        ] {
            assert_eq!(Address::parse(bad).unwrap_err(), "Invalid URL", "{bad}");
        }
    }

    #[test]
    fn the_checks_say_what_store_mjs_says() {
        let ids = ["public", "karaka", "karaka_runtime"];
        let refused =
            |url: &str, tls: bool, ids: [&str; 3]| check(&parse(url), tls, ids).unwrap_err();
        assert_eq!(
            refused("mysql://h/d", true, ids),
            "Use a Postgres connection URL."
        );
        assert_eq!(
            refused("postgres://db.example.com/d", false, ids),
            "Karaka requires verified TLS outside loopback."
        );
        for loopback in ["localhost", "127.0.0.1", "[::1]"] {
            assert!(check(&parse(&format!("postgres://{loopback}:5/d")), false, ids).is_ok());
        }
        assert_eq!(
            refused(
                "postgres://u@aws-0-eu.pooler.supabase.com:6543/postgres",
                true,
                ids
            ),
            "Karaka requires a direct connection or the Supabase session pooler on port 5432."
        );
        assert!(
            check(
                &parse("postgres://u@aws-0-eu.pooler.supabase.com:5432/postgres"),
                true,
                ids
            )
            .is_ok()
        );
        for bad in [
            "Public",
            "1abc",
            "",
            "a-b",
            "a23456789012345678901234567890123456789012",
        ] {
            assert_eq!(
                refused("postgres://h/d", true, [bad, "karaka", "karaka_runtime"]),
                "Invalid Postgres storage identifier.",
                "{bad}"
            );
        }
        assert!(is_identifier("a234567890123456789012345678901234567890"));
    }

    #[test]
    fn the_source_hashes_host_user_path_schema_and_prefix() {
        let address = parse("postgres://karaka_runtime:pw@127.0.0.1:55432/postgres");
        // sha256("127.0.0.1:55432/karaka_runtime/postgres/public/karaka")
        assert_eq!(
            source(&address, "public", "karaka"),
            "a3bd7e64b7d845543da76dcddd45f26c64c43e3413d26a0cfb4834141d310192"
        );
        assert_ne!(
            source(&address, "public", "other"),
            source(&address, "public", "karaka")
        );
    }

    #[test]
    fn provisioning_rewrites_the_login_only() {
        let address = parse(
            "postgresql://postgres.abcd:old@aws.pooler.supabase.com:5432/postgres?sslmode=require",
        );
        assert_eq!(
            address.with_login("karaka_runtime.abcd", "f00d"),
            "postgresql://karaka_runtime.abcd:f00d@aws.pooler.supabase.com:5432/postgres?sslmode=require"
        );
    }
}

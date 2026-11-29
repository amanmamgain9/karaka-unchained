//! A `.env` file's entries, as Node's `util.parseEnv` reads them, which dsh's
//! CLI uses (`boot/app-boot/src/index.ts:209`). (Node:
//! `Dotenv::ParseContent`, `src/node_dotenv.cc`.)
//!
//! - `\r` is dropped everywhere first; blank lines and lines starting with
//!   `#` are skipped, as is a line without `=` or with an empty key.
//! - The key is trimmed and loses an `export ` prefix.
//! - A value in double quotes may span lines, and its `\n` becomes a
//!   newline; one in single quotes or backticks may span lines, kept as
//!   written. A quote that never closes keeps the rest of its line,
//!   quote included.
//! - An unquoted value ends at the line's end or a `#`, and is trimmed.
//! - `KEY=` is an empty value; a later entry for a key replaces an earlier
//!   one in place.

/// The entries of `text`, in the order their keys first appear.
pub fn parse_env(text: &str) -> Vec<(String, String)> {
    let lines: String = text.chars().filter(|c| *c != '\r').collect();
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut insert =
        |key: &str, value: String| match entries.iter_mut().find(|(name, _)| name == key) {
            Some(entry) => entry.1 = value,
            None => entries.push((key.to_owned(), value)),
        };
    let mut content: &str = trim_spaces(&lines);
    while !content.is_empty() {
        if content.starts_with('\n') || content.starts_with('#') {
            content = match content.find('\n') {
                Some(newline) => &content[newline + 1..],
                None => "",
            };
            continue;
        }
        let Some(equal) = content
            .find(['=', '\n'])
            .filter(|at| content.as_bytes()[*at] == b'=')
        else {
            match content.find('\n') {
                Some(newline) => {
                    content = trim_spaces(&content[newline + 1..]);
                    continue;
                }
                None => break,
            }
        };
        let mut key = trim_spaces(&content[..equal]);
        content = &content[equal + 1..];
        if content.is_empty() || content.starts_with('\n') {
            insert(key, String::new());
            continue;
        }
        content = trim_spaces(content);
        if key.is_empty() {
            match content.find('\n') {
                Some(newline) => {
                    content = trim_spaces(&content[newline + 1..]);
                    continue;
                }
                None => break,
            }
        }
        if let Some(rest) = key.strip_prefix("export ") {
            key = trim_spaces(rest);
        }
        if content.is_empty() || content.starts_with('\n') {
            insert(key, String::new());
            continue;
        }
        content = trim_spaces(content);
        let quote = content
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\'' | '`'));
        if let Some(quote) = quote {
            match content[1..].find(quote).map(|at| at + 1) {
                Some(closing) => {
                    let value = &content[1..closing];
                    let value = if quote == '"' {
                        value.replace("\\n", "\n")
                    } else {
                        value.to_owned()
                    };
                    insert(key, value);
                    content = match content[closing + 1..].find('\n') {
                        Some(newline) => &content[closing + 1 + newline + 1..],
                        None => "",
                    };
                }
                None => match content.find('\n') {
                    // An unclosed quote keeps the rest of its line.
                    Some(newline) => {
                        insert(key, content[..newline].to_owned());
                        content = &content[newline..];
                    }
                    None => {
                        insert(key, content.to_owned());
                        break;
                    }
                },
            }
        } else {
            let (line, rest) = match content.find('\n') {
                Some(newline) => (&content[..newline], &content[newline + 1..]),
                None => (content, ""),
            };
            let value = match line.find('#') {
                Some(hash) => &line[..hash],
                None => line,
            };
            insert(key, trim_spaces(value).to_owned());
            content = rest;
        }
        content = trim_spaces(content);
    }
    entries
}

/// Node's `trim_spaces`: spaces and tabs at both ends, not newlines.
fn trim_spaces(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

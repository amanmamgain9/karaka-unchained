//! `.env` entries as Node's `util.parseEnv` reads them
//! (`src/node_dotenv.cc`, `Dotenv::ParseContent`).

use karaka_launch_environment::parse_env;

fn parsed(text: &str) -> Vec<(String, String)> {
    parse_env(text)
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn plain_lines_comments_and_export() {
    assert_eq!(
        parsed("# a comment\nA=1\r\n\n  export B = two words  # trailing\nC=\nD=x#y\n"),
        pairs(&[("A", "1"), ("B", "two words"), ("C", ""), ("D", "x")])
    );
}

#[test]
fn quotes_keep_what_they_hold() {
    assert_eq!(
        parsed("A=\"line\\none\"\nB='kept \\n # as is'\nC=`back`\nD=\"two\nlines\"\nE=after\n"),
        pairs(&[
            ("A", "line\none"),
            ("B", "kept \\n # as is"),
            ("C", "back"),
            ("D", "two\nlines"),
            ("E", "after"),
        ])
    );
}

#[test]
fn malformed_lines_are_skipped_and_a_later_key_wins_in_place() {
    assert_eq!(
        parsed("no equals here\n=value\nA=first\nB=b\nA=second\nC=\"unclosed\nD=d"),
        pairs(&[("A", "second"), ("B", "b"), ("C", "\"unclosed"), ("D", "d")])
    );
}

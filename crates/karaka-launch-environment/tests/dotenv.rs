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

/// 36 cases, each with the entries Node v24.19.0's `util.parseEnv` gave
/// for it, as the coordinator recorded them: quotes of each kind, unclosed
/// quotes, comments after values, `export` forms, CRLF, a BOM, multi-line
/// values, duplicates, and empty and keyless lines. (Checked against Node
/// 24.19 only.)
const NODE_24_19: &[(&str, &[(&str, &str)])] = &[
    ("A=1\nB=2", &[("A", "1"), ("B", "2")]),
    ("export A=1", &[("A", "1")]),
    ("  A  =  spaced  ", &[("A", "spaced")]),
    ("A=\"double \\n quoted\"", &[("A", "double \n quoted")]),
    ("A='single \\n quoted'", &[("A", "single \\n quoted")]),
    ("A=`back tick`", &[("A", "back tick")]),
    ("A=\"unclosed\nB=2", &[("A", "\"unclosed"), ("B", "2")]),
    ("A='unclosed\nB=3", &[("A", "'unclosed"), ("B", "3")]),
    ("A=value # comment", &[("A", "value")]),
    ("A=\"value\" # comment", &[("A", "value")]),
    ("# full comment\nA=1", &[("A", "1")]),
    ("A=", &[("A", "")]),
    ("A", &[]),
    ("=novalue", &[]),
    ("A=1\r\nB=2\r\n", &[("A", "1"), ("B", "2")]),
    (
        "A=\"multi\nline\"\nB=x",
        &[("A", "multi\nline"), ("B", "x")],
    ),
    ("A=1\nA=2", &[("A", "2")]),
    ("A= \t tab\t ", &[("A", "tab")]),
    ("export  A=2", &[("A", "2")]),
    ("A=\"a\\\"b\"", &[("A", "a\\")]),
    ("A=x=y=z", &[("A", "x=y=z")]),
    ("A='it''s'", &[("A", "it")]),
    ("A=\"#notcomment\"", &[("A", "#notcomment")]),
    ("A=#hash", &[("A", "")]),
    ("A=a#b", &[("A", "a")]),
    ("\u{FEFF}A=bom", &[("\u{FEFF}A", "bom")]),
    ("A=\"\\t\\n\"", &[("A", "\\t\n")]),
    ("  # indented comment\nB=1", &[("B", "1")]),
    ("A=1 \\\nB=2", &[("A", "1 \\"), ("B", "2")]),
    ("export=1", &[("export", "1")]),
    ("A.B=1", &[("A.B", "1")]),
    ("A-B=1", &[("A-B", "1")]),
    ("A=\"\"", &[("A", "")]),
    ("A=''", &[("A", "")]),
    ("A=\"x\" y", &[("A", "x")]),
    ("A = 'q' # c", &[("A", "q")]),
];

#[test]
fn every_case_parses_as_node_24_19_parses_it() {
    for (text, expected) in NODE_24_19 {
        assert_eq!(parsed(text), pairs(expected), "{text:?}");
    }
}

//! The homes, resolved as dsh's `home-paths` resolves them.

use karaka_launch_environment::{absolute, expand_home, resolve_agents_home, resolve_dsh_home};

#[test]
fn paths_resolve_as_node_resolves_them() {
    assert_eq!(absolute("/a/b/../c/./d"), "/a/c/d");
    assert_eq!(absolute("/.."), "/");
    assert_eq!(expand_home("~", "/home/u"), "/home/u");
    assert_eq!(expand_home("~/x", "/home/u"), "/home/u/x");
    assert_eq!(expand_home("/x/~", "/home/u"), "/x/~");
}

#[test]
fn a_configured_home_wins_then_the_variable_unless_blank_then_the_default() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    };
    let with_var = env(&[("HOME", "/home/u"), ("DSH_HOME", "~/custom")]);
    assert_eq!(resolve_dsh_home(None, &with_var), "/home/u/custom");
    assert_eq!(resolve_dsh_home(Some("/set"), &with_var), "/set");
    let blank = env(&[
        ("HOME", "/home/u"),
        ("DSH_HOME", "  "),
        ("DSH_AGENTS_HOME", ""),
    ]);
    assert_eq!(resolve_dsh_home(None, &blank), "/home/u/.dsh");
    assert_eq!(resolve_agents_home(None, &blank), "/home/u/.agents");
}

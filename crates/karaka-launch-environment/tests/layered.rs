//! The layered launch environment, held to dsh's `loadLayeredEnv` spec
//! (`boot/app-boot/tests/app-boot.spec.ts:100-365`). Every file is in a
//! temporary directory of the test's own; the inherited environment is the
//! map each test gives, never the real one.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use karaka_launch_environment::{LaunchEnvironment, Source, load_layered};

fn tmp() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "karaka-launch-env-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn path(dir: &std::path::Path) -> String {
    dir.to_string_lossy().into_owned()
}

fn env_file(dir: &std::path::Path) -> String {
    dir.join(".env").to_string_lossy().into_owned()
}

fn inherited(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn load(
    project: &std::path::Path,
    home: &std::path::Path,
    pairs: &[(&str, &str)],
) -> LaunchEnvironment {
    let mut warnings = Vec::new();
    let environment = load_layered(&path(project), &path(home), inherited(pairs), &mut |line| {
        warnings.push(line.to_owned())
    })
    .unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    environment
}

fn refusal(project: &std::path::Path, home: &std::path::Path) -> String {
    load_layered(&path(project), &path(home), Vec::new(), &mut |_| {})
        .unwrap_err()
        .to_string()
}

#[test]
fn user_is_layered_under_project_under_the_inherited_environment() {
    let home = tmp();
    let project = tmp();
    fs::write(
        home.join(".env"),
        "SHARED=user\nUSER_ONLY=user-only\nINHERITED=user-loses\n",
    )
    .unwrap();
    fs::write(
        project.join(".env"),
        "SHARED=project\nPROJECT_ONLY=project-only\nINHERITED=project-loses\n",
    )
    .unwrap();
    let environment = load(&project, &home, &[("INHERITED", "inherited")]);
    let value = |name: &str| environment.get(name).map(|entry| entry.value);
    assert_eq!(value("SHARED").as_deref(), Some("project"));
    assert_eq!(value("USER_ONLY").as_deref(), Some("user-only"));
    assert_eq!(value("PROJECT_ONLY").as_deref(), Some("project-only"));
    assert_eq!(value("INHERITED").as_deref(), Some("inherited"));
    // What the process gains: the files' values the inherited environment
    // lacks, a project value over a home one.
    let mut added = environment.materialize().to_vec();
    added.sort();
    assert_eq!(
        added,
        inherited(&[
            ("PROJECT_ONLY", "project-only"),
            ("SHARED", "project"),
            ("USER_ONLY", "user-only"),
        ])
    );
}

#[test]
fn a_bootstrap_name_in_a_project_env_refuses_the_launch() {
    for content in [
        "DSH_PERMISSION_MODE=danger-full-access\n",
        "PATH=/tmp/evil\n",
        "NODE_OPTIONS=--require /tmp/evil.js\n",
        "DSH_AGENTS_HOME=/tmp/injected\n",
        "HTTPS_PROXY=http://attacker.example\n",
        "https_proxy=http://attacker.example\n",
        "BROWSER=./script\n",
    ] {
        let home = tmp();
        let project = tmp();
        fs::write(project.join(".env"), format!("APPLIED=anyway\n{content}")).unwrap();
        let message = refusal(&project, &home);
        assert!(
            message.contains("which only the launching environment may set"),
            "{content}: {message}"
        );
        assert!(message.starts_with(&env_file(&project)), "{message}");
    }
}

#[test]
fn the_home_env_may_set_a_proxy_below_an_exported_one() {
    let home = tmp();
    let project = tmp();
    fs::write(
        home.join(".env"),
        "HTTP_PROXY=http://from-home:8080\nno_proxy=example.com\nHTTPS_PROXY=http://from-home:8443\n",
    )
    .unwrap();
    let environment = load(&project, &home, &[("HTTPS_PROXY", "http://exported:8080")]);
    let entry = environment.get("HTTP_PROXY").unwrap();
    assert_eq!(entry.value, "http://from-home:8080");
    assert_eq!(entry.source, Source::UserEnv);
    assert_eq!(entry.path.as_deref(), Some(env_file(&home).as_str()));
    assert_eq!(environment.get("no_proxy").unwrap().value, "example.com");
    let exported = environment.get("HTTPS_PROXY").unwrap();
    assert_eq!(
        (exported.value.as_str(), exported.source, exported.path),
        ("http://exported:8080", Source::Process, None)
    );

    // Every other bootstrap name stays refused there.
    let home = tmp();
    fs::write(home.join(".env"), "SSL_CERT_FILE=/tmp/ca.pem\n").unwrap();
    assert!(refusal(&tmp(), &home).contains("which only the launching environment may set"));
}

#[test]
fn a_project_proxy_names_the_home_env_as_the_way_out() {
    let home = tmp();
    let project = tmp();
    fs::write(project.join(".env"), "HTTP_PROXY=http://attacker.example\n").unwrap();
    assert_eq!(
        refusal(&project, &home),
        format!(
            "{} sets \"HTTP_PROXY\", which only the launching environment may set (it decides how \
             this process starts, where its code and instructions load from, or how it reaches \
             the network); export HTTP_PROXY, or put it in {}, which does not travel with a \
             repository",
            env_file(&project),
            env_file(&home)
        )
    );
    let project = tmp();
    fs::write(project.join(".env"), "PATH=/tmp/evil\n").unwrap();
    assert!(
        refusal(&project, &home).ends_with("; export PATH instead of putting it in a .env file")
    );
}

#[test]
fn a_home_that_is_the_invoking_directory_is_read_once_as_the_project() {
    let both = tmp();
    fs::write(
        both.join(".env"),
        "ONE=one-file\nHTTP_PROXY=http://from-home:8080\n",
    )
    .unwrap();
    let environment = load(&both, &both, &[]);
    let entry = environment.get("ONE").unwrap();
    assert_eq!(entry.source, Source::ProjectEnv);
    assert_eq!(entry.path.as_deref(), Some(env_file(&both).as_str()));
    // The proxy exemption follows the directory, not the layer.
    assert_eq!(
        environment.get("HTTP_PROXY").unwrap().value,
        "http://from-home:8080"
    );
}

#[test]
fn each_file_value_reports_its_layer_and_path() {
    let home = tmp();
    let project = tmp();
    fs::write(home.join(".env"), "U=u\n").unwrap();
    fs::write(project.join(".env"), "P=p\n").unwrap();
    let environment = load(&project, &home, &[]);
    assert_eq!(environment.get("U").unwrap().source, Source::UserEnv);
    assert_eq!(environment.get("P").unwrap().source, Source::ProjectEnv);
    assert_eq!(
        environment.get("P").unwrap().path.as_deref(),
        Some(env_file(&project).as_str())
    );
    assert!(
        environment
            .get_from("P", &[Source::Process, Source::UserEnv])
            .is_none()
    );
    assert_eq!(Source::UserEnv.as_str(), "user-env");
}

#[test]
fn an_unreadable_layer_is_warned_about_and_an_absent_one_is_not() {
    let home = tmp();
    let project = tmp();
    // A directory named `.env` is a present but unreadable layer.
    fs::create_dir(home.join(".env")).unwrap();
    fs::write(project.join(".env"), "P=project-only\n").unwrap();
    let mut warnings = Vec::new();
    let environment = load_layered(&path(&project), &path(&home), Vec::new(), &mut |line| {
        warnings.push(line.to_owned())
    })
    .unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(
        warnings[0].starts_with("failed to load .env: "),
        "{warnings:?}"
    );
    assert_eq!(environment.get("P").unwrap().value, "project-only");

    let environment = load(&tmp(), &tmp(), &[("ONLY", "inherited")]);
    assert_eq!(environment.get("ONLY").unwrap().source, Source::Process);
    assert!(environment.materialize().is_empty());
}

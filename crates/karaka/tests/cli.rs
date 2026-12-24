//! The built `karaka` binary, run as a separate process against fake servers
//! on localhost, so the whole path from command line to printed answer is
//! tested without a real API or any network.
//!
//! The process gets only the environment variables each test gives it. The
//! real ones, such as an API key in the developer's shell, are removed.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};

use karaka_session::check_assistant_streams;
use karaka_session_jsonl::{JsonlConfig, JsonlPersistence};
use karaka_session_persistence::{SessionAccess, SessionPersistence};

/// Every variable the binary reads. Each test starts with none of them set.
const VARIABLES: &[&str] = &[
    "KARAKA_PROVIDER",
    "KARAKA_ROUTE",
    "KARAKA_MODEL",
    "KARAKA_SYSTEM",
    "KARAKA_MAX_TOKENS",
    "KARAKA_EFFORT",
    "KARAKA_MAX_RETRIES",
    // Removed too, so no test ever reads or writes a real session store.
    "KARAKA_SESSIONS",
    "KARAKA_SESSION",
    "KARAKA_PRESETS",
    "KARAKA_PRESET",
    "KARAKA_MCP_SERVERS",
    "KARAKA_PLUGINS",
    // A patch file's harness home, which Karaka's launcher reads first.
    "KARAKA_HOME",
    "KARAKA_APPLICATION_ID",
    "KARAKA_TENANT_ID",
    "KARAKA_USER_ID",
    "KARAKA_HOST",
    "KARAKA_PORT",
    // Postgres session storage and `provision-postgres`, so no test ever
    // reaches a real database; and the test server's own URL, which only
    // the tests read.
    "KARAKA_DATABASE_URL",
    "KARAKA_DATABASE_SSL_CA",
    "KARAKA_DATABASE_SSL_CA_FILE",
    "DATABASE_URL",
    "KARAKA_TEST_POSTGRES_URL",
    // The credential references the application tests' plugin files name.
    "APP_CHAT",
    "APP_TOOLS",
    "APP_USAGE",
    "APP_SERVICE",
    "KARAKA_BROWSER_PUBLIC_KEY",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_THINKING_DISPLAY",
    "ANTHROPIC_CACHE",
    "DEEPSEEK_API_KEY",
    "DEEPSEEK_BASE_URL",
    "DEEPSEEK_THINKING",
    "OPENAI_BASE_URL",
    "OPENAI_API_KEY",
    // The skill roots' homes. Each test points them at a directory that
    // doesn't exist, unless it names its own, so no test ever reads the
    // real `~/.dsh` or `~/.agents`.
    "DSH_HOME",
    "DSH_AGENTS_HOME",
    "DSH_BUNDLED_SKILL_DIR",
];

/// Runs `karaka` with `args`, `env` as its only settings, and `stdin` as its
/// input.
///
/// A `chat` stores its sessions: in a fresh temporary directory, unless the
/// test names one with `KARAKA_SESSIONS`. Every log in that fresh directory
/// is then held to dsh's saved-stream rule, so each answer the binary logs
/// is what its stream assembles to, and the directory is removed.
fn karaka(args: &[&str], env: &[(&str, String)], stdin: &str) -> Output {
    let stored = (args.first() == Some(&"chat")
        && !env.iter().any(|(name, _)| *name == "KARAKA_SESSIONS"))
    .then(fresh_sessions);
    let mut env = env.to_vec();
    if let Some(root) = &stored {
        env.push(("KARAKA_SESSIONS", root.display().to_string()));
    }
    let output = run(args, &env, stdin);
    if let Some(root) = stored {
        check_stored_streams(&root);
    }
    output
}

/// A temporary directory of this test's own for a chat's sessions, not yet
/// made, removed when it drops.
fn fresh_sessions() -> Scratch {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("karaka-cli-chat-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    Scratch(root)
}

/// Reads every session stored under `root` and checks each against its
/// streams, failing the test on the first that disagrees.
fn check_stored_streams(root: &Path) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime to read the sessions");
    runtime.block_on(async {
        let persistence = JsonlPersistence::new(JsonlConfig::new(root)).expect("the root reads");
        for snapshot in persistence.list().await.expect("the sessions list") {
            let id = snapshot.header.id;
            let handle = persistence
                .open(&id, SessionAccess::Read)
                .await
                .expect("the session opens");
            let events = handle.read(0, None).await.expect("the session reads");
            handle.close().await.expect("the handle closes");
            if let Err(error) = check_assistant_streams(&events) {
                panic!("session \"{id}\" disagrees with its streams: {error}");
            }
        }
    });
}

/// Runs the binary with `env` as its only settings.
fn run(args: &[&str], env: &[(&str, String)], stdin: &str) -> Output {
    run_in(None, args, env, stdin)
}

/// Runs the binary in `cwd`, or in the test's own directory, with `env` as
/// its only settings.
fn run_in(cwd: Option<&Path>, args: &[&str], env: &[(&str, String)], stdin: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match cwd {
        Some(cwd) => {
            command.current_dir(cwd);
        }
        // The binary reads the invoking directory's `.env`, so a test run
        // in its own directory must not find one there.
        None => assert!(
            !Path::new(".env").exists(),
            "a .env in {} would be read by every test",
            std::env::current_dir().unwrap().display()
        ),
    }
    for name in VARIABLES {
        command.env_remove(name);
    }
    let nowhere = std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
    for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
        command.env(name, nowhere.join(name));
    }
    for (name, value) in env {
        command.env(name, value);
    }
    die_with_the_test(&mut command);
    let mut child = command.spawn().expect("the binary runs");
    // Taking stdin out of `child` and dropping it closes the pipe, so the
    // binary sees the end of its input.
    let mut input = child.stdin.take().expect("stdin is piped");
    input.write_all(stdin.as_bytes()).expect("write stdin");
    drop(input);
    child.wait_with_output().expect("the binary finishes")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("the output is UTF-8")
}

/// Serves one request with `response`, written out exactly as given.
/// The handle gives back the request the server received.
///
/// A plain thread rather than an async task: the binary is another process,
/// so there's nothing here to share an executor with.
fn serve_once(response: String) -> (SocketAddr, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("accept");
        let request = read_request(&mut socket);
        socket.write_all(response.as_bytes()).expect("write");
        request
    });
    (address, server)
}

/// Serves one request with each of `responses`, in order, one connection
/// each. The handle gives back the requests the server received.
fn serve(responses: Vec<String>) -> (SocketAddr, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let server = thread::spawn(move || {
        responses
            .into_iter()
            .map(|response| {
                let (mut socket, _) = listener.accept().expect("accept");
                let request = read_request(&mut socket);
                socket.write_all(response.as_bytes()).expect("write");
                request
            })
            .collect()
    });
    (address, server)
}

/// Reads up to the end of the headers, then as many bytes of body as
/// `content-length` says.
fn read_request(socket: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    let mut total = None;
    loop {
        if total.is_none()
            && let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n")
        {
            let head = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |value| value.trim().parse().expect("a number"));
            total = Some(end + 4 + length);
        }
        if total.is_some_and(|total| bytes.len() >= total) {
            return String::from_utf8(bytes).expect("the request is UTF-8");
        }
        let read = socket.read(&mut chunk).expect("read");
        assert!(read > 0, "the client hung up mid-request");
        bytes.extend_from_slice(&chunk[..read]);
    }
}

/// An HTTP/1.1 response that closes the connection after `body`.
fn http_response(status: &str, headers: &[(&str, &str)], body: &str) -> String {
    let mut response = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str(&format!(
        "content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    ));
    response
}

/// Anthropic's events for the answer "Hello, world", in two pieces, with
/// some of the input read from the cache.
const ANTHROPIC_HELLO: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":12,"cache_read_input_tokens":100,"output_tokens":1}}}"#,
    "\n\n",
    "event: content_block_start\n",
    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello, "}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"world"}}"#,
    "\n\n",
    "event: content_block_stop\n",
    r#"data: {"type":"content_block_stop","index":0}"#,
    "\n\n",
    "event: message_delta\n",
    r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":34}}"#,
    "\n\n",
    "event: message_stop\n",
    r#"data: {"type":"message_stop"}"#,
    "\n\n",
);

/// DeepSeek's events for the same answer, with some thinking first. The
/// Messages format is Anthropic's, so the events are too.
const DEEPSEEK_HELLO: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"id":"msg_1","model":"deepseek-flash","usage":{"input_tokens":12,"output_tokens":1}}}"#,
    "\n\n",
    "event: content_block_start\n",
    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Say it."}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#,
    "\n\n",
    "event: content_block_stop\n",
    r#"data: {"type":"content_block_stop","index":0}"#,
    "\n\n",
    "event: content_block_start\n",
    r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hello, world"}}"#,
    "\n\n",
    "event: content_block_stop\n",
    r#"data: {"type":"content_block_stop","index":1}"#,
    "\n\n",
    "event: message_delta\n",
    r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":9}}"#,
    "\n\n",
    "event: message_stop\n",
    r#"data: {"type":"message_stop"}"#,
    "\n\n",
);

/// The same answer from an OpenAI-compatible server.
const OPENAI_HELLO: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"Hello, "},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{"content":"world"},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
    "\n\n",
    r#"data: {"choices":[],"usage":{"prompt_tokens":20,"completion_tokens":5}}"#,
    "\n\n",
    "data: [DONE]\n\n",
);

fn streamed(body: &str) -> String {
    http_response("200 OK", &[("content-type", "text/event-stream")], body)
}

#[test]
fn asks_anthropic_and_prints_the_answer() {
    let (address, server) = serve_once(streamed(ANTHROPIC_HELLO));

    let output = karaka(
        &["ask", "say", "hello"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
            ("KARAKA_SYSTEM", "Be brief.".into()),
            ("KARAKA_MAX_TOKENS", "200".into()),
            ("KARAKA_EFFORT", "medium".into()),
        ],
        "",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(text(&output.stdout), "Hello, world\n");
    assert_eq!(
        stderr,
        "stop: finished · in 12 (+100 cached) · out 34 tokens\n"
    );

    // The question and the settings made it into the request.
    let sent = server.join().expect("the server ran");
    let (head, body) = sent.split_once("\r\n\r\n").expect("headers, then a body");
    assert!(
        head.to_lowercase().contains("\r\nx-api-key: test-key\r\n"),
        "{head}"
    );
    assert!(body.contains(r#""model":"claude-opus-5-5""#), "{body}");
    assert!(body.contains(r#""say hello""#), "{body}");
    // The identity line opens the prompt, then `KARAKA_SYSTEM`, the persona,
    // then the guidance of the `web_search` the base bundle mounts.
    assert!(body.contains(&briefed_prompt()), "{body}");
    assert!(body.contains(r#""max_tokens":200"#), "{body}");
    assert!(
        body.contains(r#""output_config":{"effort":"medium"}"#),
        "{body}"
    );
    // The binary asks for summaries, and caches by default.
    assert!(body.contains(r#""display":"summarized""#), "{body}");
    assert!(
        body.contains(r#""cache_control":{"type":"ephemeral"}"#),
        "{body}"
    );
    assert!(
        head.to_lowercase()
            .contains("\r\nanthropic-beta: thinking-binding-controls-2026-08-01\r\n"),
        "{head}"
    );
}

/// The system prompt, as JSON, of a run with `KARAKA_SYSTEM` `Be brief.`:
/// the identity, the persona, and `web_search`'s guidance.
fn briefed_prompt() -> String {
    serde_json::to_string(&format!(
        "You are an AI agent powered by Karaka.\n\nBe brief.\n\n{}",
        karaka_tool_web::GUIDANCE_SEARCH_ONLY
    ))
    .unwrap()
}

/// The key can come from the invoking directory's `.env` or the harness
/// home's, below the inherited environment, as dsh's CLI layers them.
#[test]
fn the_env_files_supply_what_the_environment_lacks() {
    let sent_key = |cwd: &Path, env: &[(&str, String)]| {
        let (address, server) = serve_once(streamed(ANTHROPIC_HELLO));
        let mut env = env.to_vec();
        env.push(("ANTHROPIC_BASE_URL", format!("http://{address}")));
        let output = run_in(Some(cwd), &["ask", "hi"], &env, "");
        assert!(output.status.success(), "{}", text(&output.stderr));
        let sent = server.join().expect("the server ran");
        let head = sent
            .split_once("\r\n\r\n")
            .expect("headers")
            .0
            .to_lowercase();
        head.lines()
            .find_map(|line| line.strip_prefix("x-api-key: ").map(str::to_owned))
            .expect("a key was sent")
    };
    let project = scratch("dotenv-project");
    let home = scratch("dotenv-home");
    std::fs::write(home.join(".env"), "ANTHROPIC_API_KEY=from-home\n").unwrap();
    let in_home = [("DSH_HOME", home.display().to_string())];
    assert_eq!(sent_key(&project, &in_home), "from-home");
    std::fs::write(project.join(".env"), "ANTHROPIC_API_KEY=from-project\n").unwrap();
    assert_eq!(sent_key(&project, &in_home), "from-project");
    let exported = [
        in_home[0].clone(),
        ("ANTHROPIC_API_KEY", "exported".to_owned()),
    ];
    assert_eq!(sent_key(&project, &exported), "exported");
    let _ = std::fs::remove_dir_all(project);
    let _ = std::fs::remove_dir_all(home);
}

/// A `tool-todo` row sets the task list's policy, as Play This Life's
/// does, and `disabled: true` takes the tool away.
#[test]
fn the_todo_row_sets_the_task_lists_policy() {
    let todo_description = |row: &str| {
        let dir = scratch("todo-row");
        let plugins = dir.join("plugins.yml");
        std::fs::write(&plugins, row).unwrap();
        let (address, server) = serve_once(streamed(ANTHROPIC_HELLO));
        let output = run(
            &["ask", "hi"],
            &[
                ("ANTHROPIC_API_KEY", "k".into()),
                ("ANTHROPIC_BASE_URL", format!("http://{address}")),
                ("KARAKA_PLUGINS", plugins.display().to_string()),
            ],
            "",
        );
        assert!(output.status.success(), "{}", text(&output.stderr));
        let sent = server.join().expect("the server ran");
        let body: Value = serde_json::from_str(sent.split_once("\r\n\r\n").unwrap().1).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "todo_write")
            .map(|tool| tool["description"].as_str().unwrap().to_owned())
    };
    let single =
        todo_description("- id: tool-todo\n  config: { allowParallelInProgress: false }\n")
            .expect("the tool is offered");
    assert!(
        single.contains("keep exactly one todo `in_progress`"),
        "{single}"
    );
    let parallel = todo_description("[]\n").expect("the tool is offered");
    assert!(
        parallel.contains("several only when work runs in parallel"),
        "{parallel}"
    );
    assert_eq!(
        todo_description("- id: tool-todo\n  disabled: true\n"),
        None
    );
}

/// `web_search` is mounted without a row, as dsh's base bundle mounts
/// `tool-web`, with its guidance in the prompt; a row configures it,
/// `disabled: true` takes both away, and dsh's own row, which turns
/// `web_fetch` on, is refused before any call.
#[test]
fn the_web_rows_offer_web_search_or_turn_it_off() {
    let offered = |row: &str| {
        let dir = scratch("web-rows");
        let plugins = dir.join("plugins.yml");
        std::fs::write(&plugins, row).unwrap();
        let (address, server) = serve_once(streamed(ANTHROPIC_HELLO));
        let output = run(
            &["ask", "hi"],
            &[
                ("ANTHROPIC_API_KEY", "k".into()),
                ("ANTHROPIC_BASE_URL", format!("http://{address}")),
                ("KARAKA_PLUGINS", plugins.display().to_string()),
            ],
            "",
        );
        assert!(output.status.success(), "{}", text(&output.stderr));
        let sent = server.join().expect("the server ran");
        let body: Value = serde_json::from_str(sent.split_once("\r\n\r\n").unwrap().1).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        let guided = body["system"]
            .to_string()
            .contains(karaka_tool_web::GUIDANCE_SEARCH_ONLY);
        let tool = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "web_search")
            .cloned();
        (tool, guided)
    };
    let (tool, guided) = offered("[]\n");
    let tool = tool.expect("the tool is offered");
    assert_eq!(tool["description"], karaka_tool_web::DESCRIPTION);
    assert!(guided);
    let (tool, _) = offered(
        "- id: tool-web\n  name: '@deepseek-ai/dsh-tool-web'\n  config: { fetch: false, searchMaxQueries: 2 }\n",
    );
    assert_eq!(
        tool.expect("the tool is offered")["input_schema"]["properties"]["queries"]["description"],
        "1–2 search queries; their results are merged."
    );
    assert_eq!(offered("- id: tool-web\n  disabled: true\n"), (None, false));

    let dir = scratch("web-rows-refused");
    let plugins = dir.join("plugins.yml");
    std::fs::write(
        &plugins,
        "- id: tool-web\n  name: '@deepseek-ai/dsh-tool-web'\n  config:\n    fetch: true\n    searchTimeoutMs: 60000\n",
    )
    .unwrap();
    let output = karaka(
        &["ask", "hi"],
        &[
            ("ANTHROPIC_API_KEY", "k".into()),
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:1".into()),
            ("KARAKA_PLUGINS", plugins.display().to_string()),
        ],
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: KARAKA_PLUGINS ({}): plugin 1 (@deepseek-ai/dsh-tool-web): tool-web: web_fetch isn't ported yet; set fetch: false\n",
            plugins.display()
        )
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The harness home's credential store wins over the environment for a
/// model key, as dsh's `credentials-local` ranks it; a store others can
/// read stops the run before it is read.
#[test]
fn the_credential_store_supplies_the_model_key() {
    let home = scratch("credential-store");
    let store = home.join(".credentials.yaml");
    std::fs::write(
        &store,
        "version: 1\nrefs:\n  ANTHROPIC_API_KEY: from-store\n",
    )
    .unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (address, server) = serve_once(streamed(ANTHROPIC_HELLO));
    let output = run_in(
        Some(&home),
        &["ask", "hi"],
        &[
            ("DSH_HOME", home.display().to_string()),
            ("ANTHROPIC_API_KEY", "exported".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    let sent = server.join().expect("the server ran").to_lowercase();
    assert!(sent.contains("\r\nx-api-key: from-store\r\n"), "{sent}");

    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o644)).unwrap();
    let output = run_in(
        Some(&home),
        &["ask", "hi"],
        &[
            ("DSH_HOME", home.display().to_string()),
            ("ANTHROPIC_API_KEY", "exported".into()),
        ],
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    let path = store.display();
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: credentials-local: {path} is readable beyond its owner (mode 644); run \
             \"chmod 600 {path}\" before starting again\n"
        )
    );
    let _ = std::fs::remove_dir_all(home);
}

/// A `.env` that sets what only the launcher may set stops the run before
/// anything starts.
#[test]
fn an_env_file_that_sets_a_bootstrap_name_refuses_the_run() {
    let project = scratch("dotenv-refused");
    std::fs::write(project.join(".env"), "PATH=/tmp/elsewhere\n").unwrap();
    let output = run_in(
        Some(&project),
        &["ask", "hi"],
        &[("ANTHROPIC_API_KEY", "k".into())],
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    let path = project.join(".env");
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: {} sets \"PATH\", which only the launching environment may set (it decides \
             how this process starts, where its code and instructions load from, or how it \
             reaches the network); export PATH instead of putting it in a .env file\n",
            path.display()
        )
    );
    let _ = std::fs::remove_dir_all(project);
}

#[test]
fn asks_an_openai_server_a_question_read_from_stdin() {
    let (address, server) = serve_once(streamed(OPENAI_HELLO));

    let output = karaka(
        &["ask", "-"],
        &[
            ("KARAKA_PROVIDER", "openai".into()),
            ("KARAKA_MODEL", "llama-test".into()),
            ("OPENAI_BASE_URL", format!("http://{address}/v1")),
        ],
        "say hello\n",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(text(&output.stdout), "Hello, world\n");
    assert_eq!(stderr, "stop: finished · in 20 · out 5 tokens\n");

    let sent = server.join().expect("the server ran");
    let (head, body) = sent.split_once("\r\n\r\n").expect("headers, then a body");
    let head = head.to_lowercase();
    assert!(head.starts_with("post /v1/chat/completions "), "{head}");
    assert!(!head.contains("\r\nauthorization:"), "{head}");
    assert!(body.contains(r#""model":"llama-test""#), "{body}");
    // The newline that ended the input is trimmed off.
    assert!(body.contains(r#""say hello""#), "{body}");
}

#[test]
fn asks_an_openai_server_under_a_route_of_its_own() {
    let (address, server) = serve_once(streamed(OPENAI_HELLO));

    let output = karaka(
        &["ask", "hi"],
        &[
            ("KARAKA_PROVIDER", "openai".into()),
            ("KARAKA_ROUTE", "deepseek".into()),
            ("KARAKA_MODEL", "deepseek-chat".into()),
            ("OPENAI_BASE_URL", format!("http://{address}")),
        ],
        "",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(text(&output.stdout), "Hello, world\n");
    let sent = server.join().expect("the server ran");
    assert!(sent.contains(r#""model":"deepseek-chat""#), "{sent}");
}

#[test]
fn a_model_error_says_whether_to_try_again() {
    let (address, _server) = serve_once(http_response(
        "429 Too Many Requests",
        &[("content-type", "application/json"), ("retry-after", "7")],
        r#"{"type":"error","error":{"type":"rate_limit_error","message":"Slow down."}}"#,
    ));

    let output = karaka(
        &["ask", "hi"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
            // Off: this checks the error line, not the retry.
            ("KARAKA_MAX_RETRIES", "0".into()),
        ],
        "",
    );

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stdout), "");
    assert_eq!(
        text(&output.stderr),
        "karaka: rate limited: Slow down. (trying again may help; the provider asked to wait 7s)\n"
    );
}

/// An `llm-deepseek` row, as Karaka's profile writes it, registers dsh's
/// `deepseek-official` route with the row's settings, and the run needs no
/// `KARAKA_PROVIDER`; the endpoint falls back to `DEEPSEEK_BASE_URL`, as
/// dsh's row does.
#[test]
fn a_deepseek_row_is_the_provider() {
    let dir = scratch("deepseek-row");
    let plugins = dir.join("plugins.yml");
    std::fs::write(
        &plugins,
        "- id: llm-deepseek\n  name: '@deepseek-ai/dsh-llm-deepseek-api-key'\n  config:\n    apiKeyEnv: TEAM_DEEPSEEK_KEY\n    reasoningEffort: max\n    maxTokens: 4096\n",
    )
    .unwrap();
    let (address, server) = serve_once(streamed(DEEPSEEK_HELLO));
    let output = run(
        &["ask", "hi"],
        &[
            ("KARAKA_PLUGINS", plugins.display().to_string()),
            ("TEAM_DEEPSEEK_KEY", "row-key".into()),
            ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Hello, world\n");
    let sent = server.join().expect("the server ran");
    let (head, body) = sent.split_once("\r\n\r\n").expect("headers, then a body");
    assert!(
        head.to_lowercase().contains("\r\nx-api-key: row-key\r\n"),
        "{head}"
    );
    assert!(body.contains(r#""model":"deepseek-flash""#), "{body}");
    assert!(body.contains(r#""max_tokens":4096"#), "{body}");
    assert!(
        body.contains(r#""output_config":{"effort":"max"}"#),
        "{body}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// An `llm-pi-ai` row, as Play This Life writes its `anthropic` route,
/// registers beside the DeepSeek row; the first row's route answers until
/// `agent-default-model` picks one.
#[test]
fn a_pi_ai_row_registers_its_routes_beside_the_deepseek_row() {
    let dir = scratch("pi-ai-row");
    let plugins = dir.join("plugins.yml");
    let (address, server) = serve_once(streamed(ANTHROPIC_HELLO));
    std::fs::write(
        &plugins,
        format!(
            "- id: llm-anthropic\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    providers:\n      anthropic:\n        apiKeyEnv: TEAM_ANTHROPIC_KEY\n        baseURL: http://{address}\n        reasoning: medium\n        models:\n          - id: claude-haiku-5-5\n            contextWindow: 1000000\n            maxTokens: 2048\n\
             - id: llm-deepseek\n"
        ),
    )
    .unwrap();
    let output = run(
        &["ask", "hi"],
        &[
            ("KARAKA_PLUGINS", plugins.display().to_string()),
            ("TEAM_ANTHROPIC_KEY", "pi-ai-key".into()),
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Hello, world\n");
    let sent = server.join().expect("the server ran");
    let (head, body) = sent.split_once("\r\n\r\n").expect("headers, then a body");
    assert!(
        head.to_lowercase().contains("\r\nx-api-key: pi-ai-key\r\n"),
        "{head}"
    );
    assert!(body.contains(r#""model":"claude-haiku-5-5""#), "{body}");
    assert!(body.contains(r#""max_tokens":2048"#), "{body}");
    assert!(
        body.contains(r#""output_config":{"effort":"medium"}"#),
        "{body}"
    );

    // A second row on the same route is refused.
    std::fs::write(
        &plugins,
        "- name: '@deepseek-ai/dsh-llm-pi-ai'\n  config: { providers: { deepseek-official: { api: openai-completions, baseURL: 'http://127.0.0.1:1' } } }\n- id: llm-deepseek\n",
    )
    .unwrap();
    let output = run(
        &["ask", "hi"],
        &[("KARAKA_PLUGINS", plugins.display().to_string())],
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    let at = format!("KARAKA_PLUGINS ({})", plugins.display());
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: {at}: plugin 2 (llm-deepseek): the route \"deepseek-official\" is registered by {at}: plugin 1 (@deepseek-ai/dsh-llm-pi-ai) already\n"
        )
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// `agent-default-model` picks the default among the rows' routes: here
/// DeepSeek, though the Anthropic row comes first, with the row's model
/// and effort.
#[test]
fn the_default_model_row_picks_among_the_routes() {
    let dir = scratch("default-model-row");
    let plugins = dir.join("plugins.yml");
    let (address, server) = serve_once(streamed(DEEPSEEK_HELLO));
    let rows = "- id: llm-anthropic\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    providers:\n      anthropic: { apiKeyEnv: TEAM_ANTHROPIC_KEY, baseURL: 'http://127.0.0.1:1' }\n\
                - id: llm-deepseek\n";
    std::fs::write(
        &plugins,
        format!("{rows}- id: agent-default-model\n  config: {{ provider: deepseek-official, model: deepseek-pro, reasoningEffort: high }}\n"),
    )
    .unwrap();
    let base = vec![
        ("KARAKA_PLUGINS", plugins.display().to_string()),
        ("DEEPSEEK_API_KEY", "k".to_owned()),
        ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
    ];
    let output = run(&["ask", "hi"], &base, "");
    assert!(output.status.success(), "{}", text(&output.stderr));
    let sent = server.join().expect("the server ran");
    let (head, body) = sent.split_once("\r\n\r\n").expect("headers, then a body");
    assert!(head.starts_with("POST /anthropic/v1/messages "), "{head}");
    assert!(body.contains(r#""model":"deepseek-pro""#), "{body}");
    assert!(
        body.contains(r#""output_config":{"effort":"high"}"#),
        "{body}"
    );

    // With the row, the variables it replaces are refused.
    let at = format!(
        "KARAKA_PLUGINS ({}): plugin 3 (agent-default-model)",
        plugins.display()
    );
    for name in ["KARAKA_MODEL", "KARAKA_EFFORT"] {
        let mut settings = base.clone();
        settings.push((name, "high".to_owned()));
        let output = run(&["ask", "hi"], &settings, "");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            text(&output.stderr),
            format!("karaka: {name} is set, but {at} names the default model; unset {name}\n")
        );
    }
    // Its route must be one the rows register.
    std::fs::write(
        &plugins,
        format!("{rows}- id: agent-default-model\n  config: {{ provider: openai, model: gpt }}\n"),
    )
    .unwrap();
    let output = run(&["ask", "hi"], &base, "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: {at}: no model is registered under the route \"openai\"; the routes are: anthropic, deepseek-official\n"
        )
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A patch file shaped like Play This Life's `karaka.cordis.yml`, written
/// here with literal values: rows patched by the profile's ids, rows
/// inserted by package name, an agent preset inline. It runs over the
/// built-in rows, Karaka's profile's, as dsh's `--patch` does.
#[test]
fn a_patch_file_shaped_like_play_this_lifes_runs_over_the_built_in_rows() {
    let dir = scratch("patch-ptl");
    let home = dir.join("home");
    let (address, server) = serve_once(streamed(ANTHROPIC_HELLO));
    let patch = dir.join("karaka.cordis.yml");
    std::fs::write(
        &patch,
        format!(
            "# Shaped like Play This Life's file, with literal values.\n\
             - id: llm-deepseek\n  config:\n    thinking: enabled\n    reasoningEffort: max\n    maxTokens: 393216\n\
             - id: agent-default-model\n  config:\n    provider: anthropic\n    model: claude-haiku-5-5\n    reasoningEffort: medium\n\
             - id: agent-preset-registry\n  config:\n    default: main-agent\n\
             - id: preset-application\n  disabled: true\n\
             - insert:\n\
             \x20   - id: preset-main-agent\n\
             \x20     name: '@deepseek-ai/dsh-agent-preset'\n\
             \x20     config:\n\
             \x20       id: main-agent\n\
             \x20       name: Main agent\n\
             \x20       plugins:\n\
             \x20         - name: '@deepseek-ai/dsh-persona'\n\
             \x20           config: {{ prefix: You plan the player's week., complete: true }}\n\
             \x20         - name: '@karaka-ai/agent/tool-policy'\n\
             \x20           config: {{ mode: native, allow: [todo_write] }}\n\
             \x20   - id: filesystem\n\
             \x20     name: '@deepseek-ai/dsh-fs-local'\n\
             \x20   - id: llm-anthropic\n\
             \x20     name: '@deepseek-ai/dsh-llm-pi-ai'\n\
             \x20     config:\n\
             \x20       providers:\n\
             \x20         anthropic:\n\
             \x20           apiKeyEnv: ANTHROPIC_API_KEY\n\
             \x20           baseURL: http://{address}\n\
             \x20           reasoning: medium\n\
             \x20           models:\n\
             \x20             - {{ id: claude-haiku-5-5, contextWindow: 1000000, maxTokens: 2048 }}\n\
             \x20   - id: tool-todo\n\
             \x20     name: '@deepseek-ai/dsh-tool-todo'\n\
             \x20     config: {{ allowParallelInProgress: false }}\n"
        ),
    )
    .unwrap();
    let output = run_in(
        Some(&dir),
        &["ask", "--patch", &patch.display().to_string(), "hi"],
        &[
            ("DSH_HOME", home.display().to_string()),
            ("ANTHROPIC_API_KEY", "ptl-key".into()),
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Hello, world\n");
    let sent = server.join().expect("the server ran");
    let (head, body) = sent.split_once("\r\n\r\n").expect("headers, then a body");
    assert!(
        head.to_lowercase().contains("\r\nx-api-key: ptl-key\r\n"),
        "{head}"
    );
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["model"], "claude-haiku-5-5");
    assert_eq!(body["max_tokens"], 2048);
    assert_eq!(body["output_config"]["effort"], "medium");
    // The preset's persona, complete, after no identity line: the
    // profile's system-prompt row turns it off.
    assert_eq!(body["system"][0]["text"], "You plan the player's week.");
    let tools: Vec<&str> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(tools, ["todo_write"]);
    assert!(
        body["tools"][0]["description"]
            .as_str()
            .unwrap()
            .contains("keep exactly one todo `in_progress`")
    );
    // The profile's `sessions` row keeps the run under the harness home, in
    // raw lines.
    assert!(home.join("sessions").read_dir().unwrap().next().is_some());
    let _ = std::fs::remove_dir_all(dir);
}

/// Play This Life's layout, written fresh: the patch file in the project,
/// the harness home at `.karaka`, and a preset whose plugins are
/// `agents/main-agent/agent.cordis.yml`, included by the `../../../` path
/// dsh resolves from the profile's directory, `.karaka/profiles/karaka`.
/// That file includes another beside it, patching it, and turns a row off.
#[test]
fn a_preset_includes_its_agent_file_as_dsh_resolves_it() {
    let project = scratch("patch-include");
    let agents = project.join("agents");
    std::fs::create_dir_all(agents.join("main-agent")).unwrap();
    std::fs::create_dir_all(agents.join("shared")).unwrap();
    std::fs::write(
        project.join("karaka.cordis.yml"),
        "- id: agent-preset-registry\n  config: { default: main-agent }\n\
         - id: preset-application\n  disabled: true\n\
         - insert:\n\
         \x20   - id: preset-main-agent\n\
         \x20     name: '@deepseek-ai/dsh-agent-preset'\n\
         \x20     config:\n\
         \x20       id: main-agent\n\
         \x20       name: Main agent\n\
         \x20       plugins:\n\
         \x20         - id: main-agent\n\
         \x20           name: cordis:include\n\
         \x20           config:\n\
         \x20             path: ../../../agents/main-agent/agent.cordis.yml\n",
    )
    .unwrap();
    std::fs::write(
        agents.join("main-agent/agent.cordis.yml"),
        "- id: persona\n  name: '@deepseek-ai/dsh-persona'\n  config: { prefix: You plan the player's week., complete: true }\n\
         - id: questions\n  name: '@deepseek-ai/dsh-tool-ask-user'\n  disabled: true\n\
         - id: shared\n  name: cordis:include\n  config:\n    path: ../shared/tools.cordis.yml\n    patches:\n      - id: tools\n        config: { mode: native, allow: [todo_write] }\n",
    )
    .unwrap();
    std::fs::write(
        agents.join("shared/tools.cordis.yml"),
        "- id: tools\n  name: '@karaka-ai/agent/tool-policy'\n  config: { mode: native, allow: [working_directory] }\n",
    )
    .unwrap();
    let (address, server) = serve_once(streamed(DEEPSEEK_HELLO));
    let output = run_in(
        Some(&project),
        &["ask", "--patch", "karaka.cordis.yml", "hi"],
        &[
            ("KARAKA_HOME", project.join(".karaka").display().to_string()),
            ("DEEPSEEK_API_KEY", "k".into()),
            ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    let sent = server.join().expect("the server ran");
    let body: Value = serde_json::from_str(sent.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["system"], "You plan the player's week.");
    let tools: Vec<&str> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(tools, ["todo_write"]);
    // The run is kept under the launcher's harness home.
    assert!(
        project
            .join(".karaka/sessions")
            .read_dir()
            .unwrap()
            .next()
            .is_some()
    );

    // A file the path doesn't reach, and a row named by a path in an
    // included file, are refused where they are.
    let main = agents.join("main-agent/agent.cordis.yml");
    std::fs::write(&main, "- id: persona\n  name: ../persona.mjs\n").unwrap();
    let refused = |output: Output| {
        assert_eq!(output.status.code(), Some(1));
        text(&output.stderr)
    };
    let ask = || {
        run_in(
            Some(&project),
            &["ask", "--patch", "karaka.cordis.yml", "hi"],
            &[
                ("KARAKA_HOME", project.join(".karaka").display().to_string()),
                ("DEEPSEEK_API_KEY", "k".into()),
            ],
            "",
        )
    };
    let stderr = refused(ask());
    assert!(
        stderr.contains(&format!(
            "{}: row 1 (../persona.mjs): is named by a file path",
            main.display()
        )),
        "{stderr}"
    );
    std::fs::remove_file(&main).unwrap();
    let stderr = refused(ask());
    assert!(
        stderr.contains(&format!(
            "(cordis:include): config file not found: {}",
            main.display()
        )),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(project);
}

/// What a patch file can't say yet is refused, naming where; and it is the
/// one source of what runs.
#[test]
fn a_patch_file_refuses_js_paths_and_a_second_source() {
    let dir = scratch("patch-refusals");
    let patch = dir.join("karaka.cordis.yml");
    let file = format!("--patch {}", patch.display());
    let ask = |contents: &str, extra: &[(&str, String)]| {
        std::fs::write(&patch, contents).unwrap();
        let mut env = vec![
            ("DSH_HOME", dir.join("home").display().to_string()),
            ("DEEPSEEK_API_KEY", "k".to_owned()),
        ];
        env.extend_from_slice(extra);
        let output = run_in(
            Some(&dir),
            &["ask", "--patch", &patch.display().to_string(), "hi"],
            &env,
            "",
        );
        assert_eq!(output.status.code(), Some(1));
        text(&output.stderr)
    };
    assert_eq!(
        ask(
            "- id: sessions\n  disabled: !!js Boolean(process.env.KARAKA_DATABASE_URL)\n",
            &[]
        ),
        format!(
            "karaka: {}: line 2, column 17: the !!js value `Boolean(process.env.KARAKA_DATABASE_URL)` needs a JavaScript engine, which Karaka doesn't have; write the value it computes\n",
            patch.display()
        )
    );
    assert_eq!(
        ask(
            "- insert:\n    - id: delegated-access\n      name: ./plugins/delegated-access/index.mjs\n",
            &[]
        ),
        format!(
            "karaka: {file}: row \"delegated-access\" (./plugins/delegated-access/index.mjs): is named by a file path, a module dsh imports; Karaka runs only the plugins built into it, so name one of those by its package\n"
        )
    );
    assert_eq!(
        ask("[]\n", &[("KARAKA_PLUGINS", "/elsewhere.yml".to_owned())]),
        format!(
            "karaka: KARAKA_PLUGINS is set, but {file} says what runs; unset KARAKA_PLUGINS, or move what it names into the file\n"
        )
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A vendor's variable that dsh's rows don't read, such as an ambient
/// `ANTHROPIC_BASE_URL`, is ignored with a DeepSeek row: neither read nor
/// refused.
#[test]
fn a_deepseek_row_ignores_an_ambient_anthropic_base_url() {
    let dir = scratch("deepseek-row-ambient");
    let plugins = dir.join("plugins.yml");
    std::fs::write(&plugins, "- id: llm-deepseek\n").unwrap();
    let (address, server) = serve_once(streamed(DEEPSEEK_HELLO));
    let output = run(
        &["ask", "hi"],
        &[
            ("KARAKA_PLUGINS", plugins.display().to_string()),
            ("DEEPSEEK_API_KEY", "k".into()),
            ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:1".into()),
            ("OPENAI_BASE_URL", "http://127.0.0.1:1/v1".into()),
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Hello, world\n");
    let sent = server.join().expect("the server ran");
    assert!(sent.starts_with("POST /anthropic/v1/messages "), "{sent}");
    let _ = std::fs::remove_dir_all(dir);
}

/// With a provider row, the binary's own variables that say where
/// requests go are refused, naming the variable and the row.
#[test]
fn a_provider_row_refuses_the_provider_variables() {
    let dir = scratch("deepseek-row-refusal");
    let plugins = dir.join("plugins.yml");
    std::fs::write(&plugins, "- id: llm-deepseek\n").unwrap();
    let at = format!(
        "KARAKA_PLUGINS ({}): plugin 1 (llm-deepseek)",
        plugins.display()
    );
    for name in ["KARAKA_PROVIDER", "KARAKA_MAX_TOKENS", "DEEPSEEK_THINKING"] {
        let value = match name {
            "KARAKA_MAX_TOKENS" => "100",
            "DEEPSEEK_THINKING" => "enabled",
            _ => "deepseek",
        };
        let output = run(
            &["ask", "hi"],
            &[
                ("KARAKA_PLUGINS", plugins.display().to_string()),
                (name, value.into()),
            ],
            "",
        );
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(
            text(&output.stderr),
            format!(
                "karaka: {name} is set, but {at} configures the model providers; with provider \
                 rows only the rows say where requests go, so unset {name}\n"
            )
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A row whose key nothing supplies still registers its route; the call
/// is refused, in dsh's words, before anything is sent.
#[test]
fn a_deepseek_row_without_a_key_refuses_the_call_not_the_start() {
    let dir = scratch("deepseek-row-no-key");
    let plugins = dir.join("plugins.yml");
    std::fs::write(&plugins, "- id: llm-deepseek\n").unwrap();
    let output = run(
        &["ask", "hi"],
        &[
            ("KARAKA_PLUGINS", plugins.display().to_string()),
            // Nothing listens here; nothing is sent.
            ("DEEPSEEK_BASE_URL", "http://127.0.0.1:1/anthropic".into()),
        ],
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains(
            "llm-deepseek: no API key for provider route \"deepseek-official\"; store \
             DEEPSEEK_API_KEY through the credentials service"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("connection"), "{stderr}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_missing_key_fails_before_any_call() {
    let output = karaka(&["ask", "hi"], &[], "");

    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(
        stderr.starts_with("karaka: ANTHROPIC_API_KEY is not set"),
        "{stderr}"
    );
}

#[test]
fn an_empty_question_is_rejected() {
    let output = karaka(
        &["ask"],
        &[("ANTHROPIC_API_KEY", "test-key".into())],
        "  \n",
    );

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stderr), "karaka: the question is empty\n");
}

#[test]
fn help_prints_the_usage_and_exits_with_2() {
    for args in [&["--help"][..], &[], &["chat", "hello"]] {
        let output = karaka(args, &[], "");

        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(text(&output.stdout), "", "{args:?}");
        assert!(
            text(&output.stderr).starts_with("Usage: karaka ask [options] <question...>\n"),
            "{args:?}"
        );
    }
}

#[test]
fn asks_deepseek_in_the_messages_format() {
    let (address, server) = serve_once(streamed(DEEPSEEK_HELLO));

    let output = karaka(
        &["ask", "say", "hello"],
        &[
            ("KARAKA_PROVIDER", "deepseek".into()),
            ("DEEPSEEK_API_KEY", "test-key".into()),
            ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
            ("KARAKA_SYSTEM", "Be brief.".into()),
            ("KARAKA_MAX_TOKENS", "393216".into()),
            ("KARAKA_EFFORT", "max".into()),
        ],
        "",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(text(&output.stdout), "Hello, world\n");
    // stderr isn't a terminal here, so the reasoning isn't shown.
    assert_eq!(stderr, "stop: finished · in 12 · out 9 tokens\n");

    let sent = server.join().expect("the server ran");
    let (head, body) = sent.split_once("\r\n\r\n").expect("headers, then a body");
    let head = head.to_lowercase();
    assert!(head.starts_with("post /anthropic/v1/messages "), "{head}");
    assert!(head.contains("\r\nx-api-key: test-key\r\n"), "{head}");
    assert!(
        head.contains("\r\nanthropic-version: 2023-06-01\r\n"),
        "{head}"
    );
    assert!(!head.contains("\r\nanthropic-beta:"), "{head}");
    // After the question, the runtime context: the session's working
    // directory, which for `ask` is the process's own, then the approval
    // policy. The tools are the legacy `ask_user_question`, `skill`,
    // `todo_write`, parallel work allowed, `web_search`, whose guidance
    // ends the prompt, and `working_directory`. There are no skills, so
    // there is no catalog.
    let directory = std::env::current_dir().unwrap();
    let context = format!(
        "Current runtime context. This snapshot supersedes earlier runtime-context \
         snapshots.\n\nCurrent working directory: {}.\n\n{}",
        serde_json::to_string(directory.to_str().unwrap()).unwrap(),
        karaka_user_approval::ASK_SENTENCE
    );
    // The session's log goes last, as dsh's `{ ...body, ...fields }` puts
    // `session-log-deepseek`'s field after the base request.
    let (base, log) = body
        .split_once(r#","dsh_session_log":"#)
        .expect("the session log goes with the request");
    let log: serde_json::Value = serde_json::from_str(&log[..log.len() - 1]).unwrap();
    assert_eq!(log["version"], 1);
    assert_eq!(log["sessionFormatVersion"], 4);
    assert_eq!(log["afterSeq"], -1);
    let events = log["events"].as_array().unwrap();
    assert_eq!(events[0]["seq"], 0);
    assert_eq!(events[0]["type"], "agent/inbox/spliced");
    assert_eq!(log["throughSeq"], events.last().unwrap()["seq"]);
    assert_eq!(log["session"]["delegationDepth"], 0);
    let body = format!("{base}}}");
    assert_eq!(
        body,
        format!(
            concat!(
                r#"{{"model":"deepseek-flash","stream":true,"#,
                r#""messages":[{{"role":"user","content":[{{"type":"text","text":"say hello"}},"#,
                r#"{{"type":"text","text":{context}}}]}}],"#,
                r#""max_tokens":393216,"thinking":{{"type":"enabled"}},"#,
                r#""output_config":{{"effort":"max"}},"#,
                r#""system":{system},"#,
                r#""tools":[{{"name":"ask_user_question","description":{ask},"#,
                r#""input_schema":{ask_parameters}}},"#,
                r#"{{"name":"skill","description":{skill},"input_schema":{skill_parameters}}},"#,
                r#"{{"name":"todo_write","description":{todo},"#,
                r#""input_schema":{{"type":"object","properties":{{"todos":{{"type":"array","#,
                r#""description":"The COMPLETE task list, replacing any previous list.","#,
                r#""items":{{"type":"object","additionalProperties":false,"properties":{{"#,
                r#""content":{{"type":"string","#,
                r#""description":"What the task is — a short imperative line."}},"#,
                r#""status":{{"type":"string","#,
                r#""description":"pending (not started) | in_progress (now) | completed (done).","#,
                r#""enum":["pending","in_progress","completed"]}}}},"#,
                r#""required":["content","status"]}}}}}},"required":["todos"]}}}},"#,
                r#"{{"name":"web_search","description":{web},"input_schema":{web_parameters}}},"#,
                r#"{{"name":"working_directory","description":"Read the current "#,
                r#"working directory, or change it with cd. Relative paths use the current "#,
                r#"directory. Existing shells and running processes keep their own "#,
                r#"directories.","input_schema":{{"type":"object","properties":{{"cd":"#,
                r#"{{"type":"string","description":"Existing directory to enter. Omit to "#,
                r#"read the current directory."}}}}}}}}]}}"#
            ),
            context = serde_json::to_string(&context).unwrap(),
            system = briefed_prompt(),
            todo = serde_json::to_string(&karaka_tool_todo::description(true)).unwrap(),
            web = serde_json::to_string(karaka_tool_web::DESCRIPTION).unwrap(),
            web_parameters = karaka_tool_web::parameters(4),
            ask = serde_json::to_string(karaka_tool_ask_user::LEGACY_DESCRIPTION).unwrap(),
            skill = serde_json::to_string(karaka_tool_skill::DESCRIPTION).unwrap(),
            skill_parameters = karaka_tool_skill::PARAMETERS,
            ask_parameters =
                karaka_tool_ask_user::parameters(karaka_tool_ask_user::Mode::Legacy, 120)
        )
    );
}

// A skill under the project's `.agents/skills` is in the catalog after the
// question, and `/demo` in the question loads it at once, after the
// catalog. The project is the directory `ask` runs in.
#[test]
fn ask_shows_the_projects_skills_and_loads_an_invoked_one() {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let project = Scratch(std::env::temp_dir().join(format!(
        "karaka-cli-skills-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )));
    let skill = project.join(".agents/skills/demo");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: demo\ndescription: Say hello the demo way.\n---\n\nSay hello, world.\n",
    )
    .unwrap();
    let (address, server) = serve_once(streamed(DEEPSEEK_HELLO));

    let output = run_in(
        Some(&project),
        &["ask", "/demo", "please"],
        &[
            ("KARAKA_PROVIDER", "deepseek".into()),
            ("DEEPSEEK_API_KEY", "test-key".into()),
            ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
        ],
        "",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(text(&output.stdout), "Hello, world\n");
    let sent = server.join().expect("the server ran");
    let (_, body) = sent.split_once("\r\n\r\n").expect("headers, then a body");
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    let texts: Vec<&str> = body["messages"][0]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts.len(), 4, "{texts:?}");
    assert_eq!(texts[0], "/demo please");
    assert!(
        texts[1]
            .contains("<available_skills>\n- `demo`: Say hello the demo way.\n</available_skills>"),
        "{}",
        texts[1]
    );
    let base = std::fs::canonicalize(&skill).unwrap();
    assert_eq!(
        texts[2],
        format!(
            "<skill_content name=\"demo\">\n<skill_resources>\nBase directory for this skill: {}\n\
             Resolve relative paths mentioned by this skill against the base directory before \
             using them. Load referenced resources only as needed.\n</skill_resources>\n\n\
             <skill_instructions>\nSay hello, world.\n</skill_instructions>\n</skill_content>",
            base.display()
        )
    );
    assert!(
        texts[3].starts_with("Current runtime context."),
        "{}",
        texts[3]
    );
    let _ = std::fs::remove_dir_all(&project);
}

/// A temporary directory of this test's own, removed when the test ends.
fn scratch(name: &str) -> Scratch {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "karaka-cli-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

/// A test's temporary directory, removed when it drops, so a test that
/// panics or returns early leaves nothing under the temporary directory.
struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = PathBuf;

    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A spawned binary that outlives a single call, such as `serve`. When it
/// drops, at the test's end or as a panic unwinds, the child is killed if
/// it still runs, and reaped. A test that stops it itself, as with SIGTERM,
/// does so through the guard, which derefs to the [`Child`].
///
/// [`Child`]: std::process::Child
struct Running(std::process::Child);

impl std::ops::Deref for Running {
    type Target = std::process::Child;

    fn deref(&self) -> &std::process::Child {
        &self.0
    }
}

impl std::ops::DerefMut for Running {
    fn deref_mut(&mut self) -> &mut std::process::Child {
        &mut self.0
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

/// Spawns `command` as a [`Running`] that dies with the test.
fn spawn_running(command: &mut Command) -> Running {
    die_with_the_test(command);
    Running(command.spawn().expect("the binary runs"))
}

/// On Linux, the binary gets SIGKILL when the thread that spawned it ends
/// (`PR_SET_PDEATHSIG`), so a test process that is killed, where no drop
/// runs, takes its servers with it. It fires when the spawning thread
/// exits, not the process; each test runs on a thread of its own and its
/// children are meant to end with it, so that is the moment wanted.
fn die_with_the_test(command: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent = std::process::id();
        // SAFETY: between fork and exec the closure calls only `prctl` and
        // `getppid`, which are async-signal-safe, and allocates nothing.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                // The test may have ended before the signal was set.
                if libc::getppid() as u32 != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = command;
}

/// Two presets with their own personas and allow lists; `scout` also has a
/// skill of its own.
const PRESETS: &str = "
- id: coach
  name: Coach
  plugins:
    - name: persona
      config: { prefix: You are a patient coach. }
    - name: tool-policy
      config: { allow: [todo_write] }
- id: scout
  plugins:
    - name: '@deepseek-ai/dsh-persona'
      config: { prefix: You are a careful scout., suffix: Report back. }
    - name: '@karaka-ai/agent/tool-policy'
      config: { mode: native, allow: [working_directory, skill] }
    - name: skill-filesystem
      config: { includeDefaultRoots: false, customSkillDirs: [skills] }
";

/// `ask hi` with `extra` options, against a fresh DeepSeek stand-in, with
/// the presets in `dir`; gives the request body it sent.
fn ask_with_presets(dir: &Path, extra: &[&str]) -> Value {
    let (address, server) = serve_once(streamed(DEEPSEEK_HELLO));
    let mut args = vec!["ask"];
    args.extend_from_slice(extra);
    args.push("hi");
    let output = run_in(
        Some(dir),
        &args,
        &[
            ("KARAKA_PROVIDER", "deepseek".into()),
            ("DEEPSEEK_API_KEY", "test-key".into()),
            ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
            (
                "KARAKA_PRESETS",
                dir.join("presets.yml").display().to_string(),
            ),
        ],
        "",
    );
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let sent = server.join().expect("the server ran");
    let (_, body) = sent.split_once("\r\n\r\n").expect("headers, then a body");
    serde_json::from_str(body).unwrap()
}

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .map(|tool| tool["name"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

// Each session runs its own preset: the default for one that names none,
// and `--preset`'s for one that picks another, each with its own persona,
// tool list and skills.
#[test]
fn each_session_gets_its_presets_persona_and_tools() {
    let dir = scratch("presets");
    std::fs::write(dir.join("presets.yml"), PRESETS).unwrap();
    let skill = dir.join("skills/demo");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: demo\ndescription: The scout's own skill.\n---\n\nScout around.\n",
    )
    .unwrap();

    let coach = ask_with_presets(&dir, &[]);
    assert_eq!(
        coach["system"],
        "You are an AI agent powered by Karaka.\n\nYou are a patient coach."
    );
    assert_eq!(tool_names(&coach), ["todo_write"]);
    assert!(!coach.to_string().contains("available_skills"));

    let scout = ask_with_presets(&dir, &["--preset", "scout"]);
    assert_eq!(
        scout["system"],
        "You are an AI agent powered by Karaka.\n\nYou are a careful scout.\n\nReport back."
    );
    assert_eq!(tool_names(&scout), ["skill", "working_directory"]);
    let catalog = scout["messages"][0]["content"][1]["text"].as_str().unwrap();
    assert!(
        catalog.contains("- `demo`: The scout's own skill."),
        "{catalog}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// With presets, the question tool is a preset's own row, as Play This
/// Life's main-agent mounts it: its agents see it, the others don't. A
/// tool policy restricts global tools only, so it needn't name it, as
/// Play This Life's allow list doesn't.
#[test]
fn only_a_preset_with_the_ask_user_row_offers_the_question_tool() {
    let dir = scratch("presets-ask-user");
    std::fs::write(
        dir.join("presets.yml"),
        "- id: main\n  plugins:\n    - name: tool-ask-user\n    - name: tool-policy\n      config: { allow: [todo_write] }\n\
         - id: worker\n  plugins:\n    - name: tool-policy\n      config: { allow: [todo_write] }\n",
    )
    .unwrap();
    let main = ask_with_presets(&dir, &[]);
    assert_eq!(tool_names(&main), ["ask_user_question", "todo_write"]);
    let worker = ask_with_presets(&dir, &["--preset", "worker"]);
    assert_eq!(tool_names(&worker), ["todo_write"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A preset's tool-policy allow list keeps `web_search` out, and its
/// guidance with it, unless the list names it.
#[test]
fn a_presets_allow_list_keeps_web_search_out_unless_it_names_it() {
    let dir = scratch("presets-web-search");
    std::fs::write(
        dir.join("presets.yml"),
        "- id: main\n  plugins:\n    - name: tool-policy\n      config: { allow: [todo_write] }\n\
         - id: searcher\n  plugins:\n    - name: tool-policy\n      config: { allow: [todo_write, web_search] }\n",
    )
    .unwrap();
    let main = ask_with_presets(&dir, &[]);
    assert_eq!(tool_names(&main), ["todo_write"]);
    assert_eq!(main["system"], "You are an AI agent powered by Karaka.");
    let searcher = ask_with_presets(&dir, &["--preset", "searcher"]);
    assert_eq!(tool_names(&searcher), ["todo_write", "web_search"]);
    assert_eq!(
        searcher["system"],
        format!(
            "You are an AI agent powered by Karaka.\n\n{}",
            karaka_tool_web::GUIDANCE_SEARCH_ONLY
        )
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn preset_mistakes_fail_before_any_call() {
    let dir = scratch("bad-presets");
    let presets = dir.join("presets.yml");
    std::fs::write(&presets, "- id: a\n  plugins: [{ name: shell }]\n").unwrap();
    let settings = |extra: Vec<(&'static str, String)>| {
        let mut settings = vec![
            ("KARAKA_PROVIDER", "deepseek".to_owned()),
            ("DEEPSEEK_API_KEY", "test-key".into()),
            // Nothing listens on port 1; a call that went out would fail
            // differently.
            ("DEEPSEEK_BASE_URL", "http://127.0.0.1:1".into()),
        ];
        settings.extend(extra);
        settings
    };

    let output = karaka(
        &["ask", "hi"],
        &settings(vec![("KARAKA_PRESETS", presets.display().to_string())]),
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: KARAKA_PRESETS ({}): preset 1 (\"a\"), plugin 1 (shell): unknown plugin \"shell\"; a preset may use persona, tool-policy, skill-filesystem, mcp-client and tool-ask-user\n",
            presets.display()
        )
    );

    std::fs::write(&presets, "- id: a\n").unwrap();
    let output = karaka(
        &["ask", "hi"],
        &settings(vec![
            ("KARAKA_PRESETS", presets.display().to_string()),
            ("KARAKA_PRESET", "b".into()),
        ]),
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        text(&output.stderr).contains("KARAKA_PRESET is \"b\", but"),
        "{}",
        text(&output.stderr)
    );

    let output = karaka(&["ask", "--preset", "a", "hi"], &settings(Vec::new()), "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "karaka: --preset a needs KARAKA_PRESETS: without it there are no presets\n"
    );

    let output = karaka(
        &["ask", "--preset", "absent", "hi"],
        &settings(vec![("KARAKA_PRESETS", presets.display().to_string())]),
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "karaka: Unknown agent preset: absent\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn deepseek_refuses_an_effort_it_lacks_before_any_call() {
    // Nothing listens on port 1; a call that went out would fail differently.
    let output = karaka(
        &["ask", "hi"],
        &[
            ("KARAKA_PROVIDER", "deepseek".into()),
            ("DEEPSEEK_API_KEY", "test-key".into()),
            ("DEEPSEEK_BASE_URL", "http://127.0.0.1:1".into()),
            ("KARAKA_EFFORT", "medium".into()),
        ],
        "",
    );

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "karaka: the provider rejected the request: DeepSeek has no effort \"medium\"; it takes low, high or max (trying again won't help)\n"
    );
}

#[test]
fn a_missing_deepseek_key_fails_before_any_call() {
    let output = karaka(
        &["ask", "hi"],
        &[("KARAKA_PROVIDER", "deepseek".into())],
        "",
    );

    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(
        stderr.starts_with("karaka: DEEPSEEK_API_KEY is not set"),
        "{stderr}"
    );
}

/// Anthropic's events for a call to `current_time`, with no arguments.
const ANTHROPIC_CURRENT_TIME: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":12,"output_tokens":1}}}"#,
    "\n\n",
    "event: content_block_start\n",
    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"current_time","input":{}}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#,
    "\n\n",
    "event: content_block_stop\n",
    r#"data: {"type":"content_block_stop","index":0}"#,
    "\n\n",
    "event: message_delta\n",
    r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":30}}"#,
    "\n\n",
    "event: message_stop\n",
    r#"data: {"type":"message_stop"}"#,
    "\n\n",
);

/// Anthropic's events for an answer of one piece of text.
fn anthropic_text(answer: &str) -> String {
    let text = json_string(answer);
    [
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_2","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":40,"output_tokens":1}}}"#.to_owned(),
        r#"event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#.to_owned(),
        format!(
            r#"event: content_block_delta
data: {{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":{text}}}}}"#
        ),
        r#"event: content_block_stop
data: {"type":"content_block_stop","index":0}"#.to_owned(),
        r#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":8}}"#.to_owned(),
        r#"event: message_stop
data: {"type":"message_stop"}"#.to_owned(),
    ]
    .map(|event| format!("{event}\n\n"))
    .concat()
}

/// `text` as a JSON string. The answers here are plain sentences, so
/// quoting them is enough.
fn json_string(text: &str) -> String {
    assert!(!text.contains(['"', '\\']), "{text}");
    format!("\"{text}\"")
}

/// The body of an HTTP request, after its headers.
fn body(request: &str) -> &str {
    request
        .split_once("\r\n\r\n")
        .expect("headers, then a body")
        .1
}

#[test]
fn chat_runs_the_clock_tool_and_keeps_the_conversation() {
    let (address, server) = serve(vec![
        streamed(ANTHROPIC_CURRENT_TIME),
        streamed(&anthropic_text("It is morning in UTC.")),
        streamed(&anthropic_text("You asked for the time.")),
    ]);

    let output = karaka(
        &["chat"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
            ("KARAKA_SYSTEM", "Be brief.".into()),
        ],
        "what time is it?\n\nwhat did I ask?\n",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stderr, "");
    let stdout = text(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{stdout}");
    let time = lines[0]
        .strip_prefix("[current_time gave: ")
        .and_then(|line| line.strip_suffix("]"))
        .expect("a line for the tool call");
    assert!(time.ends_with(" GMT"), "{time}");
    assert_eq!(lines[1], "It is morning in UTC.");
    assert_eq!(lines[2], "You asked for the time.");

    let sent = server.join().expect("the server ran");
    // The first request offers the tool.
    let first = body(&sent[0]);
    assert!(first.contains(r#""name":"current_time""#), "{first}");
    assert!(first.contains(&briefed_prompt()), "{first}");
    // The second carries the tool's answer back.
    let second = body(&sent[1]);
    assert!(second.contains(r#""tool_use_id":"toolu_1""#), "{second}");
    assert!(second.contains(time), "{second}");
    // The third holds the whole conversation, the blank line skipped.
    let third = body(&sent[2]);
    for said in [
        "what time is it?",
        "It is morning in UTC.",
        "what did I ask?",
    ] {
        assert!(third.contains(said), "{said}: {third}");
    }
}

/// The MCP fixture server: a 2025-era server needing only `sh` and `sed`,
/// with one tool, `add`.
fn mcp_fixture() -> String {
    concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../karaka-mcp-client/tests/fixtures/server.sh"
    )
    .to_owned()
}

/// Anthropic's events for a call to `mcp__fixture__add` with 1 and 2.
const ANTHROPIC_MCP_ADD: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":12,"output_tokens":1}}}"#,
    "\n\n",
    "event: content_block_start\n",
    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"mcp__fixture__add","input":{}}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"a\":1,\"b\":2}"}}"#,
    "\n\n",
    "event: content_block_stop\n",
    r#"data: {"type":"content_block_stop","index":0}"#,
    "\n\n",
    "event: message_delta\n",
    r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":30}}"#,
    "\n\n",
    "event: message_stop\n",
    r#"data: {"type":"message_stop"}"#,
    "\n\n",
);

// A preset's MCP server: its tool, under the server's namespace, and its
// instructions reach the request, and the model's call goes through to
// the server.
#[test]
fn a_presets_mcp_server_offers_its_tool_and_answers_the_call() {
    let dir = scratch("mcp-preset");
    let events = dir.join("events");
    std::fs::write(&events, "").unwrap();
    std::fs::write(
        dir.join("presets.yml"),
        format!(
            "- id: calculator\n  plugins:\n    - name: mcp-client\n      config:\n        transport: stdio\n        serverName: fixture\n        command: sh\n        args: [{:?}, {:?}]\n        reconnect: {{ enabled: false }}\n",
            mcp_fixture(),
            events.display().to_string()
        ),
    )
    .unwrap();
    let (address, server) = serve(vec![
        streamed(ANTHROPIC_MCP_ADD),
        streamed(&anthropic_text("It is 3.")),
    ]);

    let output = karaka(
        &["chat"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
            (
                "KARAKA_PRESETS",
                dir.join("presets.yml").display().to_string(),
            ),
        ],
        "what is 1 + 2?\n",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        text(&output.stdout),
        "[mcp__fixture__add gave: 3]\nIt is 3.\n"
    );
    let sent = server.join().expect("the server ran");
    let first: Value = serde_json::from_str(body(&sent[0])).unwrap();
    assert!(
        tool_names(&first).contains(&"mcp__fixture__add".to_owned()),
        "{first}"
    );
    // The server's instructions are a section of the system prompt.
    assert!(
        body(&sent[0]).contains(r#"### MCP server: fixture\n\nUse add."#),
        "{first}"
    );
    let second = body(&sent[1]);
    assert!(second.contains(r#""tool_use_id":"toolu_1""#), "{second}");
    // The fixture saw the call with the model's arguments.
    let log = std::fs::read_to_string(&events).unwrap();
    assert!(log.contains("tools/call"), "{log}");
    let _ = std::fs::remove_dir_all(&dir);
}

// A global server, an `mcp-client` row of `KARAKA_PLUGINS`, is offered to
// every session.
#[test]
fn a_global_mcp_server_is_offered_to_every_session() {
    let dir = scratch("mcp-global");
    let events = dir.join("events");
    std::fs::write(&events, "").unwrap();
    std::fs::write(
        dir.join("plugins.yml"),
        format!(
            "- name: mcp-client\n  config:\n    transport: stdio\n    serverName: fixture\n    command: sh\n    args: [{:?}, {:?}]\n",
            mcp_fixture(),
            events.display().to_string()
        ),
    )
    .unwrap();
    let (address, server) = serve_once(streamed(DEEPSEEK_HELLO));
    let output = karaka(
        &["ask", "hi"],
        &[
            ("KARAKA_PROVIDER", "deepseek".into()),
            ("DEEPSEEK_API_KEY", "test-key".into()),
            ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
            (
                "KARAKA_PLUGINS",
                dir.join("plugins.yml").display().to_string(),
            ),
        ],
        "",
    );
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let sent = server.join().expect("the server ran");
    let body: Value = serde_json::from_str(body(&sent)).unwrap();
    assert!(
        tool_names(&body).contains(&"mcp__fixture__add".to_owned()),
        "{body}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the application fixture was asked to call: each `tools/call`'s
/// params, and its `authorization` header.
type AppCalls = std::sync::Arc<std::sync::Mutex<Vec<(Value, Option<String>)>>>;

/// An application's MCP endpoint on a loopback port, speaking the 2025
/// era, with one tool, `lookup`. Gives its URL, and what it was called
/// with.
fn application_endpoint() -> (String, AppCalls) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    let calls = AppCalls::default();
    let kept = AppCalls::clone(&calls);
    thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let calls = AppCalls::clone(&kept);
            thread::spawn(move || {
                let request = read_request(&mut socket);
                let (head, body) = request
                    .split_once("\r\n\r\n")
                    .expect("headers, then a body");
                let respond = |socket: &mut TcpStream, status: &str, body: &str| {
                    let response =
                        http_response(status, &[("content-type", "application/json")], body);
                    let _ = socket.write_all(response.as_bytes());
                };
                if head.starts_with("GET") {
                    return respond(&mut socket, "405 Method Not Allowed", "");
                }
                let message: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let id = message["id"].clone();
                let reply = |result: Value| {
                    serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
                };
                match message["method"].as_str().unwrap_or_default() {
                    "server/discover" => respond(
                        &mut socket,
                        "200 OK",
                        &serde_json::json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "Method not found" } }).to_string(),
                    ),
                    "initialize" => respond(
                        &mut socket,
                        "200 OK",
                        &reply(serde_json::json!({
                            "protocolVersion": "2025-06-18",
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "application", "version": "1" },
                        })),
                    ),
                    "tools/list" => respond(
                        &mut socket,
                        "200 OK",
                        &reply(serde_json::json!({ "tools": [{
                            "name": "lookup",
                            "description": "Look a task up.",
                            "inputSchema": { "type": "object", "properties": {} },
                        }] })),
                    ),
                    "tools/call" => {
                        let authorization = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("authorization")
                                    .then(|| value.trim().to_owned())
                            });
                        calls
                            .lock()
                            .unwrap()
                            .push((message["params"].clone(), authorization));
                        respond(
                            &mut socket,
                            "200 OK",
                            &reply(serde_json::json!({ "content": [{ "type": "text", "text": "found it" }] })),
                        );
                    }
                    _ => respond(&mut socket, "202 Accepted", ""),
                }
            });
        }
    });
    (format!("http://{address}/mcp"), calls)
}

/// A plugins file with the application `app` and its endpoint at `url`,
/// whose tool credential is `APP_TOOLS`.
fn application_plugins(url: &str) -> String {
    format!(
        "- id: application-catalog\n  config: {{ servers: [app] }}\n\
         - name: '@karaka-ai/server-auth'\n  config:\n    applications: [{{ id: app, chatCredential: APP_CHAT, toolCredential: APP_TOOLS }}]\n\
         - id: app-tools\n  name: '@karaka-ai/mcp-application'\n  config:\n    applicationId: app\n    serverName: app\n    url: {url}\n    allow: [mcp__app__lookup]\n    reconnect: {{ enabled: false }}\n"
    )
}

/// A presets file whose one preset allows `todo_write` and the
/// application's tool.
const APPLICATION_PRESETS: &str = "- id: main\n  plugins:\n    - name: tool-policy\n      config: { allow: [todo_write, mcp__app__lookup] }\n";

/// The owner variables for `application`, tenant `tenant` and user `user`.
fn owned_by(application: &str) -> Vec<(&'static str, String)> {
    vec![
        ("KARAKA_APPLICATION_ID", application.into()),
        ("KARAKA_TENANT_ID", "tenant".into()),
        ("KARAKA_USER_ID", "user".into()),
    ]
}

/// Anthropic's events for a call to `mcp__app__lookup` with no arguments.
const ANTHROPIC_APP_LOOKUP: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":12,"output_tokens":1}}}"#,
    "\n\n",
    "event: content_block_start\n",
    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"mcp__app__lookup","input":{}}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#,
    "\n\n",
    "event: content_block_stop\n",
    r#"data: {"type":"content_block_stop","index":0}"#,
    "\n\n",
    "event: message_delta\n",
    r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":30}}"#,
    "\n\n",
    "event: message_stop\n",
    r#"data: {"type":"message_stop"}"#,
    "\n\n",
);

/// `ask hi` against a DeepSeek stand-in, with `env` besides; gives the
/// tools the request offered.
fn offered(env: &[(&'static str, String)]) -> Vec<String> {
    let (address, server) = serve_once(streamed(DEEPSEEK_HELLO));
    let mut settings = vec![
        ("KARAKA_PROVIDER", "deepseek".to_owned()),
        ("DEEPSEEK_API_KEY", "test-key".into()),
        ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
    ];
    settings.extend_from_slice(env);
    let output = karaka(&["ask", "hi"], &settings, "");
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let sent = server.join().expect("the server ran");
    let mut names = tool_names(&serde_json::from_str(body(&sent)).unwrap());
    names.sort();
    names
}

// An application's tool reaches the model only in a session the
// application owns, and its call carries the bearer the credential
// reference resolves to, with the owner and the session as
// `_meta.karaka`.
#[test]
fn an_application_tool_reaches_only_its_owners_session_and_carries_the_owner() {
    let dir = scratch("application");
    let (url, calls) = application_endpoint();
    let plugins = dir.join("plugins.yml");
    std::fs::write(&plugins, application_plugins(&url)).unwrap();
    std::fs::write(dir.join("presets.yml"), APPLICATION_PRESETS).unwrap();
    let base = vec![
        ("KARAKA_PLUGINS", plugins.display().to_string()),
        (
            "KARAKA_PRESETS",
            dir.join("presets.yml").display().to_string(),
        ),
        ("APP_TOOLS", "tool-secret".to_owned()),
    ];

    let (address, server) = serve(vec![
        streamed(ANTHROPIC_APP_LOOKUP),
        streamed(&anthropic_text("It is there.")),
    ]);
    let mut env = vec![
        ("ANTHROPIC_API_KEY", "test-key".to_owned()),
        ("ANTHROPIC_BASE_URL", format!("http://{address}")),
    ];
    env.extend(base.clone());
    env.extend(owned_by("app"));
    let output = karaka(&["ask", "find the task"], &env, "");
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        text(&output.stdout).contains("It is there."),
        "{}",
        text(&output.stdout)
    );
    let sent = server.join().expect("the server ran");
    let first: Value = serde_json::from_str(body(&sent[0])).unwrap();
    assert!(
        tool_names(&first).contains(&"mcp__app__lookup".to_owned()),
        "{first}"
    );
    assert!(body(&sent[1]).contains("found it"), "{}", body(&sent[1]));
    assert_eq!(
        calls.lock().unwrap().clone(),
        [(
            serde_json::json!({
                "name": "lookup",
                "arguments": {},
                "_meta": { "karaka": {
                    "applicationId": "app", "tenantId": "tenant", "userId": "user", "chatId": "ask",
                } },
            }),
            Some("Bearer tool-secret".to_owned()),
        )]
    );

    // Another application's session, and one with no owner, aren't
    // offered it.
    let mut foreign = base.clone();
    foreign.extend(owned_by("other"));
    assert!(!offered(&foreign).contains(&"mcp__app__lookup".to_owned()));
    assert_eq!(offered(&base), ["todo_write"]);
    assert_eq!(calls.lock().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

// A preset's tool-policy allow list naming the application's tool keeps
// it, beside the global tools it names.
#[test]
fn a_presets_allow_list_keeps_its_application_tool() {
    let dir = scratch("application-preset");
    let (url, _) = application_endpoint();
    std::fs::write(dir.join("plugins.yml"), application_plugins(&url)).unwrap();
    std::fs::write(dir.join("presets.yml"), APPLICATION_PRESETS).unwrap();
    let mut env = vec![
        (
            "KARAKA_PLUGINS",
            dir.join("plugins.yml").display().to_string(),
        ),
        (
            "KARAKA_PRESETS",
            dir.join("presets.yml").display().to_string(),
        ),
        ("APP_TOOLS", "tool-secret".to_owned()),
    ];
    env.extend(owned_by("app"));
    assert_eq!(offered(&env), ["mcp__app__lookup", "todo_write"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bad_plugin_rows_fail_at_startup_saying_where() {
    let dir = scratch("bad-plugins");
    let plugins = dir.join("plugins.yml");
    let run = |env: Vec<(&'static str, String)>| {
        let mut settings = vec![
            ("KARAKA_PROVIDER", "deepseek".to_owned()),
            ("DEEPSEEK_API_KEY", "test-key".into()),
            ("DEEPSEEK_BASE_URL", "http://127.0.0.1:1".into()),
        ];
        settings.extend(env);
        let output = karaka(&["ask", "hi"], &settings, "");
        assert_eq!(output.status.code(), Some(1));
        text(&output.stderr)
    };
    let with_file = |contents: &str| {
        std::fs::write(&plugins, contents).unwrap();
        run(vec![("KARAKA_PLUGINS", plugins.display().to_string())])
    };
    let at = format!("KARAKA_PLUGINS ({})", plugins.display());
    assert_eq!(
        with_file("- transport: stdio\n  serverName: fixture\n"),
        format!(
            "karaka: {at}: plugin 1: unknown key \"transport\"; it may have id, name, disabled, inject, config\n"
        )
    );
    assert_eq!(
        with_file("- name: mcp-client\n  config: { transport: stdio, serverName: fixture }\n"),
        format!("karaka: {at}: plugin 1 (mcp-client) needs a \"command\"\n")
    );
    assert_eq!(
        with_file(
            "- id: application-catalog\n  config: { servers: [app] }\n- name: mcp-application\n  config: { applicationId: app, serverName: app, url: 'http://127.0.0.1:1/mcp' }\n"
        ),
        format!(
            "karaka: {at}: plugin 2 (mcp-application): needs a server-auth row, for the endpoint's credentials\n"
        )
    );
    // An endpoint without presets would offer nothing.
    assert_eq!(
        with_file(&application_plugins("http://127.0.0.1:1/mcp")),
        format!(
            "karaka: {at}: the mcp-application row for \"app\" needs KARAKA_PRESETS: its tools reach only sessions whose preset's tool-policy allows them\n"
        )
    );
    // An endpoint that can't be reached fails the start, before any call.
    let presets = dir.join("presets.yml");
    std::fs::write(&presets, APPLICATION_PRESETS).unwrap();
    let stderr = run(vec![
        ("KARAKA_PLUGINS", plugins.display().to_string()),
        ("KARAKA_PRESETS", presets.display().to_string()),
    ]);
    assert!(
        stderr.starts_with("karaka: ") && stderr.contains("Application MCP app could not start"),
        "{stderr}"
    );
    // The old variable, and a partial owner.
    assert_eq!(
        run(vec![("KARAKA_MCP_SERVERS", plugins.display().to_string())]),
        "karaka: KARAKA_MCP_SERVERS is no longer read: list its servers as mcp-client rows in the file KARAKA_PLUGINS names\n"
    );
    assert_eq!(
        run(vec![("KARAKA_USER_ID", "user".into())]),
        "karaka: KARAKA_USER_ID names the owner of the run's session with KARAKA_APPLICATION_ID and KARAKA_TENANT_ID, so it needs both; KARAKA_APPLICATION_ID and KARAKA_TENANT_ID are not set\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_second_chat_in_a_stored_session_carries_on_the_conversation() {
    // A fresh directory of its own: no test touches a real session store.
    let root =
        Scratch(std::env::temp_dir().join(format!("karaka-cli-sessions-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&root);
    let settings = |address: std::net::SocketAddr, session: &str| {
        vec![
            ("ANTHROPIC_API_KEY", "test-key".to_owned()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
            ("KARAKA_SESSIONS", root.display().to_string()),
            ("KARAKA_SESSION", session.to_owned()),
        ]
    };

    let (address, server) = serve(vec![streamed(&anthropic_text("Nice to meet you, Ada."))]);
    let output = karaka(&["chat"], &settings(address, "notes"), "my name is Ada\n");
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(text(&output.stdout), "Nice to meet you, Ada.\n");
    server.join().expect("the server ran");

    // The session is a file under the root, in a directory of its own.
    let logs: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .flat_map(|project| std::fs::read_dir(project.unwrap().path()).unwrap())
        .map(|session| session.unwrap().path().join("session.v4.jsonl.zstd"))
        .collect();
    assert_eq!(logs.len(), 1);
    assert!(logs[0].parent().unwrap().ends_with("notes"));
    // Compressed, the default: the header is the first frame's one line.
    let stored = std::fs::read(&logs[0]).unwrap();
    let frames = karaka_session_jsonl::frames::scan_frames(&stored, Some(1)).unwrap();
    let header =
        karaka_session_jsonl::frames::decompress_frame(&stored[frames.frames[0].clone()]).unwrap();
    let header = String::from_utf8(header).unwrap();
    assert!(
        header.starts_with(r#"{"type":"session","version":4,"id":"notes","#),
        "{header}"
    );

    // A second run in the same session carries the conversation on.
    let (address, server) = serve(vec![streamed(&anthropic_text("Your name is Ada."))]);
    let output = karaka(&["chat"], &settings(address, "notes"), "what is my name?\n");
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(text(&output.stdout), "Your name is Ada.\n");
    let sent = server.join().expect("the server ran");
    let carried = body(&sent[0]);
    assert!(carried.contains("my name is Ada"), "{carried}");
    assert!(carried.contains("Nice to meet you, Ada."), "{carried}");
    assert!(carried.contains("what is my name?"), "{carried}");

    // Another session starts fresh.
    let (address, server) = serve(vec![streamed(&anthropic_text("I don't know."))]);
    let output = karaka(&["chat"], &settings(address, "other"), "what is my name?\n");
    assert!(output.status.success(), "{}", text(&output.stderr));
    let sent = server.join().expect("the server ran");
    assert!(!body(&sent[0]).contains("Ada"), "{}", body(&sent[0]));

    check_stored_streams(&root);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn chat_reports_a_failed_turn_and_carries_on() {
    let (address, server) = serve(vec![
        http_response(
            "429 Too Many Requests",
            &[("content-type", "application/json")],
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"Slow down."}}"#,
        ),
        streamed(&anthropic_text("Hello again.")),
    ]);

    let output = karaka(
        &["chat"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
            // Off, so the failure reaches the chat.
            ("KARAKA_MAX_RETRIES", "0".into()),
        ],
        "hi\nhi again\n",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stderr, "karaka: Slow down. (RATE_LIMIT)\n");
    assert_eq!(text(&output.stdout), "Hello again.\n");
    let sent = server.join().expect("the server ran");
    assert_eq!(sent.len(), 2);
}

#[test]
fn chat_needs_the_same_settings_as_ask() {
    let output = karaka(&["chat"], &[], "hi\n");

    assert_eq!(output.status.code(), Some(1));
    let stderr = text(&output.stderr);
    assert!(
        stderr.starts_with("karaka: ANTHROPIC_API_KEY is not set"),
        "{stderr}"
    );
}

/// A rate limit is retried before the turn gives up: the server refuses
/// once, the chat waits about half a second, as dsh's default policy
/// does, and the answer comes on the second request.
#[test]
fn chat_retries_a_rate_limit_and_answers() {
    let (address, server) = serve(vec![
        http_response(
            "429 Too Many Requests",
            &[("content-type", "application/json")],
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"Slow down."}}"#,
        ),
        streamed(&anthropic_text("Hello after a wait.")),
    ]);

    let output = karaka(
        &["chat"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "hi\n",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(text(&output.stdout), "Hello after a wait.\n");
    let sent = server.join().expect("the server ran");
    assert_eq!(sent.len(), 2);
    // Both requests carried the same conversation.
    assert_eq!(body(&sent[0]), body(&sent[1]));
}

/// `ask` goes through the loop, so a rate limit is retried: the server
/// refuses once, and the answer comes on the second request. The failed
/// attempt printed nothing, so there is nothing to take back and no note.
#[test]
fn ask_retries_a_rate_limit_and_answers() {
    let (address, server) = serve(vec![
        http_response(
            "429 Too Many Requests",
            &[("content-type", "application/json")],
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"Slow down."}}"#,
        ),
        streamed(ANTHROPIC_HELLO),
    ]);

    let output = karaka(
        &["ask", "say", "hello"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(text(&output.stdout), "Hello, world\n");
    assert_eq!(
        stderr,
        "stop: finished · in 12 (+100 cached) · out 34 tokens\n"
    );
    let sent = server.join().expect("the server ran");
    assert_eq!(sent.len(), 2);
    assert_eq!(body(&sent[0]), body(&sent[1]));
}

/// Anthropic's events for "Hel", then an overloaded error mid-stream.
const ANTHROPIC_BREAKS_OFF: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"id":"msg_0","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":12,"output_tokens":1}}}"#,
    "\n\n",
    "event: content_block_start\n",
    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}"#,
    "\n\n",
    "event: error\n",
    r#"data: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
    "\n\n",
);

/// A retry after text was printed can't take the text back. The line is
/// ended, a note goes to stderr, and the retry's answer follows.
#[test]
fn ask_ends_the_line_and_says_so_when_it_retries_after_text() {
    let (address, server) = serve(vec![
        streamed(ANTHROPIC_BREAKS_OFF),
        streamed(ANTHROPIC_HELLO),
    ]);

    let output = karaka(
        &["ask", "say", "hello"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(text(&output.stdout), "Hel\nHello, world\n");
    assert_eq!(
        stderr,
        "karaka: trying again\nstop: finished · in 12 (+100 cached) · out 34 tokens\n"
    );
    assert_eq!(server.join().expect("the server ran").len(), 2);
}

/// A step that writes text, then calls a tool, then a second step: a new
/// step, not a retry, so no "trying again". (dsh keeps one row per
/// `turn:step`, `trajectory-assistant-definition.ts:336`.)
#[test]
fn ask_says_nothing_of_a_retry_when_a_new_step_starts_after_text() {
    let text_then_tool = [
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":12,"output_tokens":1}}}"#,
        r#"event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        r#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Let me look."}}"#,
        r#"event: content_block_stop
data: {"type":"content_block_stop","index":0}"#,
        r#"event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"skill","input":{}}}"#,
        r#"event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"name\":\"nothing-here\"}"}}"#,
        r#"event: content_block_stop
data: {"type":"content_block_stop","index":1}"#,
        r#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":30}}"#,
        r#"event: message_stop
data: {"type":"message_stop"}"#,
    ]
    .map(|event| format!("{event}\n\n"))
    .concat();
    let (address, server) = serve(vec![
        streamed(&text_then_tool),
        streamed(&anthropic_text("Done.")),
    ]);

    let output = karaka(
        &["ask", "look it up"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("trying again"), "{stderr}");
    assert_eq!(text(&output.stdout), "Let me look.\nDone.\n");
    assert_eq!(server.join().expect("the server ran").len(), 2);
}

/// Anthropic's events for a call to `ask_user_question` with `input`.
fn anthropic_asks(input: &serde_json::Value) -> String {
    let partial = serde_json::to_string(&input.to_string()).unwrap();
    [
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":12,"output_tokens":1}}}"#.to_owned(),
        r#"event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_ask","name":"ask_user_question","input":{}}}"#.to_owned(),
        format!(
            r#"event: content_block_delta
data: {{"type":"content_block_delta","index":0,"delta":{{"type":"input_json_delta","partial_json":{partial}}}}}"#
        ),
        r#"event: content_block_stop
data: {"type":"content_block_stop","index":0}"#.to_owned(),
        r#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":30}}"#.to_owned(),
        r#"event: message_stop
data: {"type":"message_stop"}"#.to_owned(),
    ]
    .map(|event| format!("{event}\n\n"))
    .concat()
}

/// A question with two options.
fn package_question() -> serde_json::Value {
    serde_json::json!({ "questions": [{
        "id": "pkg", "question": "Which package manager?", "header": "Setup",
        "options": [{ "label": "pnpm", "description": "Workspace default." }, { "label": "npm" }],
    }] })
}

/// The text of the tool result a request carries back for `toolu_ask`.
fn ask_result(request: &str) -> serde_json::Value {
    let body: serde_json::Value = serde_json::from_str(body(request)).unwrap();
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == "toolu_ask")
        .expect("the request carries the question's result")
}

/// The first text of a tool result block.
fn result_text(block: &serde_json::Value) -> String {
    match &block["content"] {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(blocks) => blocks[0]["text"].as_str().unwrap().to_owned(),
        other => panic!("unexpected content {other}"),
    }
}

// While the model's question is open, the next line of stdin answers it;
// the line after is the chat's next message.
#[test]
fn chat_routes_the_next_line_to_an_open_question() {
    let (address, server) = serve(vec![
        streamed(&anthropic_asks(&package_question())),
        streamed(&anthropic_text("You picked npm.")),
        streamed(&anthropic_text("You asked which one you picked.")),
    ]);

    let output = karaka(
        &["chat"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "set up the project\n2\nwhat did I pick?\n",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    // The question is on stderr, so stdout stays the answers.
    assert_eq!(
        stderr,
        "\n[Setup] Which package manager?\n  1. pnpm - Workspace default.\n  2. npm\n\
         Pick a number, or type your own answer. Enter skips.\n> "
    );
    let stdout = text(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        [
            r#"[ask_user_question gave: {"answers":[{"id":"pkg","selected":["npm"]}]}]"#,
            "You picked npm.",
            "You asked which one you picked.",
        ],
        "{stdout}"
    );

    let sent = server.join().expect("the server ran");
    assert_eq!(
        result_text(&ask_result(&sent[1])),
        r#"{"answers":[{"id":"pkg","selected":["npm"]}]}"#
    );
    // The answer's line didn't become a message; the next line did.
    let third = body(&sent[2]);
    assert!(third.contains("what did I pick?"), "{third}");
    assert!(!third.contains(r#""text":"2""#), "{third}");
}

// `ask` reads stdin only for a question the model asks, so a piped line
// answers it.
#[test]
fn ask_answers_the_models_question_from_piped_stdin() {
    let (address, server) = serve(vec![
        streamed(&anthropic_asks(&package_question())),
        streamed(&anthropic_text("Using pnpm.")),
    ]);

    let output = karaka(
        &["ask", "set", "up", "the", "project"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "1\n",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("[Setup] Which package manager?\n"),
        "{stderr}"
    );
    // The printer starts each step's text on a line of its own.
    assert_eq!(text(&output.stdout), "\nUsing pnpm.\n");
    let sent = server.join().expect("the server ran");
    assert_eq!(
        result_text(&ask_result(&sent[1])),
        r#"{"answers":[{"id":"pkg","selected":["pnpm"]}]}"#
    );
}

// At the end of stdin, an open question is cancelled, not waited on: the
// model reads that it was aborted, and the run ends.
#[test]
fn the_end_of_stdin_cancels_an_open_question() {
    let (address, server) = serve(vec![
        streamed(&anthropic_asks(&package_question())),
        streamed(&anthropic_text("I'll pick pnpm myself.")),
    ]);

    let output = karaka(
        &["ask", "set", "up", "the", "project"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(text(&output.stdout), "\nI'll pick pnpm myself.\n");
    let sent = server.join().expect("the server ran");
    let result = ask_result(&sent[1]);
    assert_eq!(result["is_error"], true);
    assert_eq!(
        result_text(&result),
        "Error: ask_user_question was aborted before the user answered"
    );
}

/// Anthropic's events for a call to `working_directory`, with no `cd`.
fn anthropic_reads_the_directory() -> String {
    anthropic_asks(&serde_json::json!({})).replace(
        "\"name\":\"ask_user_question\"",
        "\"name\":\"working_directory\"",
    )
}

/// The first text of the tool result a request carries back.
fn tool_result_text(request: &str) -> (bool, String) {
    let result = ask_result(request);
    (result["is_error"] == true, result_text(&result))
}

// `--ask-before` asks before each call to the tool it names, on stderr,
// and a `y` on stdin lets it run.
#[test]
fn ask_before_asks_and_y_allows_the_call() {
    let (address, server) = serve(vec![
        streamed(&anthropic_reads_the_directory()),
        streamed(&anthropic_text("You are in the project.")),
    ]);

    let output = karaka(
        &[
            "ask",
            "--ask-before",
            "working_directory",
            "where",
            "am",
            "I?",
        ],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "y\n",
    );

    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "\nAllow tool \"working_directory\"?\n  Reason: karaka was started with \
             --ask-before working_directory\nAllow it once? [y/N] "
        ),
        "{stderr}"
    );
    let sent = server.join().expect("the server ran");
    let (is_error, text) = tool_result_text(&sent[1]);
    assert!(!is_error, "{text}");
    assert_eq!(
        text,
        std::env::current_dir().unwrap().to_str().unwrap(),
        "the directory"
    );
}

// An empty line, or the end of stdin, withholds the approval, and the
// model reads why.
#[test]
fn ask_before_without_a_yes_denies_the_call() {
    for (stdin, reason) in [
        ("\n", "Error: the user rejected tool \"working_directory\""),
        (
            "",
            "Error: approval for tool \"working_directory\" was cancelled",
        ),
    ] {
        let (address, server) = serve(vec![
            streamed(&anthropic_reads_the_directory()),
            streamed(&anthropic_text("I couldn't look.")),
        ]);
        let output = karaka(
            &[
                "ask",
                "--ask-before",
                "working_directory",
                "where",
                "am",
                "I?",
            ],
            &[
                ("ANTHROPIC_API_KEY", "test-key".into()),
                ("ANTHROPIC_BASE_URL", format!("http://{address}")),
            ],
            stdin,
        );
        assert!(output.status.success(), "{}", text(&output.stderr));
        let sent = server.join().expect("the server ran");
        assert_eq!(tool_result_text(&sent[1]), (true, reason.to_owned()));
    }
}

// `--approval-policy never` rejects without asking anyone.
#[test]
fn the_never_policy_rejects_without_asking() {
    let (address, server) = serve(vec![
        streamed(&anthropic_reads_the_directory()),
        streamed(&anthropic_text("I couldn't look.")),
    ]);
    let output = karaka(
        &[
            "ask",
            "--approval-policy",
            "never",
            "--ask-before",
            "working_directory",
            "where",
            "am",
            "I?",
        ],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "y\n",
    );
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("Allow tool"), "{stderr}");
    let sent = server.join().expect("the server ran");
    assert_eq!(
        tool_result_text(&sent[1]),
        (
            true,
            "Error: the user rejected tool \"working_directory\"".to_owned()
        )
    );
    // The model is told the policy, in the runtime context.
    assert!(
        body(&sent[0]).contains("Approval prompts are disabled in this session"),
        "{}",
        body(&sent[0])
    );
}

// dsh's approval row sets the policy, as `--approval-policy` does without
// one; `--ask-before` still asks before its tools. Both at once are
// refused.
#[test]
fn the_approval_row_sets_the_policy() {
    let dir = scratch("approval-row");
    let plugins = dir.join("plugins.yml");
    std::fs::write(
        &plugins,
        "- id: approval\n  name: '@deepseek-ai/dsh-user-approval'\n  config: { policy: never }\n",
    )
    .unwrap();
    let (address, server) = serve(vec![
        streamed(&anthropic_reads_the_directory()),
        streamed(&anthropic_text("I couldn't look.")),
    ]);
    let env = [
        ("ANTHROPIC_API_KEY", "test-key".to_owned()),
        ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ("KARAKA_PLUGINS", plugins.display().to_string()),
    ];
    let output = karaka(
        &["ask", "--ask-before", "working_directory", "where am I?"],
        &env,
        "y\n",
    );
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("Allow tool"), "{stderr}");
    let sent = server.join().expect("the server ran");
    assert_eq!(
        tool_result_text(&sent[1]),
        (
            true,
            "Error: the user rejected tool \"working_directory\"".to_owned()
        )
    );
    let output = karaka(&["ask", "--approval-policy", "ask", "hi"], &env, "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: KARAKA_PLUGINS ({}): plugin 1 (@deepseek-ai/dsh-user-approval): sets the approval policy, so --approval-policy can't; drop one\n",
            plugins.display()
        )
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// In chat, the line after an approval prompt answers it; the next one is
// the next message.
#[test]
fn chat_routes_the_next_line_to_an_open_approval() {
    let (address, server) = serve(vec![
        streamed(&anthropic_reads_the_directory()),
        streamed(&anthropic_text("I couldn't look.")),
        streamed(&anthropic_text("Fine.")),
    ]);
    let output = karaka(
        &["chat", "--ask-before", "working_directory"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ],
        "where am I?\nn\nnever mind\n",
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    let sent = server.join().expect("the server ran");
    assert_eq!(
        tool_result_text(&sent[1]),
        (
            true,
            "Error: the user rejected tool \"working_directory\"".to_owned()
        )
    );
    let third = body(&sent[2]);
    assert!(third.contains("never mind"), "{third}");
    assert!(!third.contains(r#""text":"n""#), "{third}");
}

#[test]
fn a_bad_approval_policy_prints_why_and_the_usage() {
    let output = karaka(&["chat", "--approval-policy", "sometimes"], &[], "");
    assert_eq!(output.status.code(), Some(2));
    let stderr = text(&output.stderr);
    assert!(
        stderr.starts_with("karaka: approval policy must be one of \"ask\" or \"never\"\nUsage:"),
        "{stderr}"
    );
}

// `serve` listens where it says, answers 404 with no routes mounted, and
// on SIGTERM closes and exits cleanly.
#[test]
fn serve_listens_until_sigterm() {
    use std::io::BufRead;

    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in VARIABLES {
        command.env_remove(name);
    }
    let nowhere = std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
    for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
        command.env(name, nowhere.join(name));
    }
    command
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1")
        .env("KARAKA_PORT", "0");
    let mut child = spawn_running(&mut command);
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let origin = line
        .trim()
        .strip_prefix("karaka: listening on http://")
        .unwrap_or_else(|| panic!("{line:?}"))
        .to_owned();
    let mut socket = TcpStream::connect(&origin).unwrap();
    socket
        .write_all(b"GET /anything HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    socket.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 404 Not Found\r\n"), "{answer}");
    assert!(answer.ends_with("\r\n\r\n"), "{answer}");

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert!(status.success(), "{rest}");
    assert_eq!(rest, "karaka: stopped\n");
    assert!(TcpStream::connect(&origin).is_err());
}

#[test]
fn serve_refuses_a_wildcard_host_before_listening() {
    let output = karaka(
        &["serve"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("KARAKA_HOST", "0.0.0.0".into()),
        ],
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        "karaka: webserver: host \"0.0.0.0\" is an unspecified (wildcard) address, which is not supported: binding every interface would expose remote code execution to the network; bind one concrete IPv4 or IPv6 address of a local interface instead\n"
    );
}

// A stored chat's owner is acknowledged when the chat is made, and
// restored when a later run carries the chat on: both runs offer the
// application's tool.
#[test]
fn a_stored_chats_owner_is_restored_on_the_next_run() {
    let dir = scratch("application-chat");
    let (url, _) = application_endpoint();
    std::fs::write(dir.join("plugins.yml"), application_plugins(&url)).unwrap();
    std::fs::write(dir.join("presets.yml"), APPLICATION_PRESETS).unwrap();
    let sessions = dir.join("sessions");
    for answer in ["First.", "Second."] {
        let (address, server) = serve_once(streamed(&anthropic_text(answer)));
        let mut env = vec![
            ("ANTHROPIC_API_KEY", "test-key".to_owned()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
            (
                "KARAKA_PLUGINS",
                dir.join("plugins.yml").display().to_string(),
            ),
            (
                "KARAKA_PRESETS",
                dir.join("presets.yml").display().to_string(),
            ),
            ("KARAKA_SESSIONS", sessions.display().to_string()),
            ("APP_TOOLS", "tool-secret".to_owned()),
        ];
        env.extend(owned_by("app"));
        let output = karaka(&["chat"], &env, "hello\n");
        let stderr = text(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(text(&output.stdout), format!("{answer}\n"));
        let sent = server.join().expect("the server ran");
        let request: Value = serde_json::from_str(body(&sent)).unwrap();
        assert!(
            tool_names(&request).contains(&"mcp__app__lookup".to_owned()),
            "{request}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// One JSON request to a `serve` at `origin`, with `credential`: the
/// status and the body.
fn http_json(origin: &str, path: &str, credential: &str, body: &Value) -> (u16, String) {
    let body = body.to_string();
    let mut socket = TcpStream::connect(origin).unwrap();
    socket
        .write_all(
            format!(
                "POST {path} HTTP/1.1\r\nHost: x\r\nAuthorization: {credential}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();
    let mut answer = String::new();
    socket.read_to_string(&mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    (
        head.split(' ').nth(1).unwrap().parse().unwrap(),
        body.to_owned(),
    )
}

// `serve` with an `application-http` row: an application server creates a
// chat, follows it, prompts it, and reads its history back, as Play This
// Life's app does through `@karaka-ai/sdk`.
#[test]
fn serve_runs_an_application_chat_over_http() {
    use std::io::BufRead;

    let dir = scratch("serve-application");
    std::fs::write(
        dir.join("plugins.yml"),
        "- name: server-auth\n  config:\n    applications: [{ id: app, chatCredential: APP_CHAT, toolCredential: APP_TOOLS }]\n\
         - id: application-http\n  inject: [agentPresets, agentDefaultModel]\n  config: { path: /v1, handleQuestions: false }\n",
    )
    .unwrap();
    std::fs::write(dir.join("presets.yml"), "- id: main\n  name: Main agent\n").unwrap();
    // The application's chat credential is in the harness home's
    // credential store, which server-auth resolves through.
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let store = home.join(".credentials.yaml");
    std::fs::write(&store, "version: 1\nrefs:\n  APP_CHAT: chat-secret\n").unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (address, model) = serve(vec![streamed(&anthropic_text("Hello from Karaka."))]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in VARIABLES {
        command.env_remove(name);
    }
    let nowhere = std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
    for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
        command.env(name, nowhere.join(name));
    }
    command
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{address}"))
        .env("KARAKA_PORT", "0")
        .env("KARAKA_PLUGINS", dir.join("plugins.yml"))
        .env("KARAKA_PRESETS", dir.join("presets.yml"))
        .env("KARAKA_SESSIONS", dir.join("sessions"))
        .env("DSH_HOME", &home);
    let mut child = spawn_running(&mut command);
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let origin = line
        .trim()
        .strip_prefix("karaka: listening on http://")
        .unwrap_or_else(|| panic!("{line:?}"))
        .to_owned();
    let credential = "Bearer chat-secret";
    let user = serde_json::json!({ "tenantId": "tenant", "userId": "user" });
    let with = |extra: Value| {
        let mut body = user.clone();
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    };

    let (status, agents) = {
        let mut socket = TcpStream::connect(&origin).unwrap();
        socket
            .write_all(format!("GET /v1/agents HTTP/1.1\r\nHost: x\r\nAuthorization: {credential}\r\nConnection: close\r\n\r\n").as_bytes())
            .unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (head.split(' ').nth(1).unwrap().to_owned(), body.to_owned())
    };
    assert_eq!(
        (status.as_str(), agents.as_str()),
        ("200", r#"[{"id":"main","name":"Main agent"}]"#)
    );
    assert_eq!(
        http_json(
            &origin,
            "/v1/chats",
            credential,
            &with(serde_json::json!({ "agentId": "main", "chatId": "chat-1" }))
        ),
        (201, r#"{"chatId":"chat-1","agentId":"main"}"#.to_owned())
    );
    assert_eq!(
        http_json(&origin, "/v1/chats", "Bearer wrong", &user).0,
        401
    );

    // Follow the chat, then prompt it.
    let body = user.to_string();
    let mut follow = TcpStream::connect(&origin).unwrap();
    follow
        .write_all(
            format!(
                "POST /v1/chats/chat-1/stream HTTP/1.1\r\nHost: x\r\nAuthorization: {credential}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();
    let mut events = std::io::BufReader::new(follow);
    let mut next = || -> Option<Value> {
        loop {
            let mut line = String::new();
            if events.read_line(&mut line).ok()? == 0 {
                return None;
            }
            if let Some(data) = line.trim_end().strip_prefix("data: ") {
                return Some(serde_json::from_str(data).unwrap());
            }
        }
    };
    let snapshot = next().unwrap();
    assert_eq!(snapshot["type"], "snapshot");
    let prompt = with(
        serde_json::json!({ "requestId": "request-1", "content": [{ "type": "text", "text": "Say hello" }] }),
    );
    assert_eq!(
        http_json(&origin, "/v1/chats/chat-1/messages", credential, &prompt),
        (
            202,
            r#"{"chatId":"chat-1","requestId":"request-1","accepted":true,"duplicate":false}"#
                .to_owned()
        )
    );
    let mut text = String::new();
    let mut kinds = Vec::new();
    while let Some(event) = next() {
        let kind = event["type"].as_str().unwrap().to_owned();
        if kind == "text-delta" {
            text.push_str(event["text"].as_str().unwrap());
        }
        kinds.push(kind.clone());
        if kind == "turn-end" {
            break;
        }
    }
    assert_eq!(text, "Hello from Karaka.");
    assert!(kinds.contains(&"assistant-message".to_owned()), "{kinds:?}");

    let (status, history) = http_json(&origin, "/v1/chats/chat-1/history", credential, &user);
    assert_eq!(status, 200);
    let history: Value = serde_json::from_str(&history).unwrap();
    let kinds: Vec<&str> = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["user-message", "assistant-message", "turn-end"]);
    assert_eq!(
        history["events"][1]["content"]["content"][0]["text"],
        "Hello from Karaka."
    );

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert!(status.success(), "{rest}");
    let sent = model.join().expect("the model ran");
    assert!(sent[0].contains("Say hello"), "{}", sent[0]);
    // The chat is stored.
    assert!(dir.join("sessions").read_dir().unwrap().next().is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two routes in one `serve`: a chat on the default, DeepSeek, answers; a
/// chat that selects the Anthropic route is refused there, its key unset,
/// and the DeepSeek chat answers again after it.
#[test]
fn serve_routes_each_chat_to_its_selected_provider() {
    use std::io::BufRead;

    let dir = scratch("serve-two-routes");
    std::fs::write(
        dir.join("plugins.yml"),
        "- name: server-auth\n  config:\n    applications: [{ id: app, chatCredential: APP_CHAT, toolCredential: APP_TOOLS }]\n\
         - id: application-http\n  config: { path: /v1, handleQuestions: false }\n\
         - id: llm-anthropic\n  name: '@deepseek-ai/dsh-llm-pi-ai'\n  config:\n    providers:\n      anthropic: { apiKeyEnv: TEAM_ANTHROPIC_KEY, baseURL: 'http://127.0.0.1:1' }\n\
         - id: llm-deepseek\n\
         - id: agent-default-model\n  config: { provider: deepseek-official, model: deepseek-flash }\n",
    )
    .unwrap();
    std::fs::write(dir.join("presets.yml"), "- id: main\n  name: Main agent\n").unwrap();
    let (address, model) = serve(vec![streamed(DEEPSEEK_HELLO), streamed(DEEPSEEK_HELLO)]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in VARIABLES {
        command.env_remove(name);
    }
    let nowhere = std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
    for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
        command.env(name, nowhere.join(name));
    }
    command
        .env("DEEPSEEK_API_KEY", "test-key")
        .env("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic"))
        .env("KARAKA_PORT", "0")
        .env("KARAKA_PLUGINS", dir.join("plugins.yml"))
        .env("KARAKA_PRESETS", dir.join("presets.yml"))
        .env("KARAKA_SESSIONS", dir.join("sessions"))
        .env("APP_CHAT", "chat-secret");
    let mut child = spawn_running(&mut command);
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let origin = line
        .trim()
        .strip_prefix("karaka: listening on http://")
        .unwrap_or_else(|| panic!("{line:?}"))
        .to_owned();
    let credential = "Bearer chat-secret";
    let user = serde_json::json!({ "tenantId": "tenant", "userId": "user" });
    let with = |extra: Value| {
        let mut body = user.clone();
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    };
    // Prompts `chat`, then waits until its history holds `turns` turn ends.
    let prompt = |chat: &str, request: &str, turns: usize| -> Value {
        let (status, _) = http_json(
            &origin,
            &format!("/v1/chats/{chat}/messages"),
            credential,
            &with(
                serde_json::json!({ "requestId": request, "content": [{ "type": "text", "text": "Say hello" }] }),
            ),
        );
        assert_eq!(status, 202);
        for _ in 0..200 {
            let (_, history) = http_json(
                &origin,
                &format!("/v1/chats/{chat}/history"),
                credential,
                &user,
            );
            let history: Value = serde_json::from_str(&history).unwrap();
            let ends: Vec<&Value> = history["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["type"] == "turn-end")
                .collect();
            if ends.len() >= turns {
                return history;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        panic!("chat {chat} never finished its turn");
    };
    for chat in ["deepseek-chat", "anthropic-chat"] {
        assert_eq!(
            http_json(
                &origin,
                "/v1/chats",
                credential,
                &with(serde_json::json!({ "agentId": "main", "chatId": chat }))
            )
            .0,
            201
        );
    }
    let answered = |history: &Value| {
        history["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["type"] == "assistant-message")
    };
    assert!(answered(&prompt("deepseek-chat", "request-1", 1)));

    let (status, selected) = http_json(
        &origin,
        "/v1/chats/anthropic-chat/model",
        credential,
        &with(serde_json::json!({ "provider": "anthropic", "model": "claude-haiku-5-5" })),
    );
    assert_eq!(status, 200, "{selected}");
    let refused = prompt("anthropic-chat", "request-2", 1);
    assert!(!answered(&refused), "{refused}");
    assert!(
        refused
            .to_string()
            .contains("no credential for provider route \\\"anthropic\\\""),
        "{refused}"
    );

    let again = prompt("deepseek-chat", "request-3", 2);
    let answers = again["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == "assistant-message")
        .count();
    assert_eq!(answers, 2);

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert!(status.success(), "{rest}");
    // DeepSeek got exactly its two requests; nothing reached Anthropic.
    assert_eq!(model.join().expect("the model ran").len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_application_http_row_needs_stored_sessions() {
    let dir = scratch("serve-application-unstored");
    std::fs::write(
        dir.join("plugins.yml"),
        "- name: server-auth\n  config:\n    applications: [{ id: app, chatCredential: APP_CHAT, toolCredential: APP_TOOLS }]\n- name: '@karaka-ai/transport-http'\n",
    )
    .unwrap();
    let plugins = dir.join("plugins.yml");
    let output = karaka(
        &["serve"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("KARAKA_PORT", "0".into()),
            ("KARAKA_PLUGINS", plugins.display().to_string()),
        ],
        "",
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: KARAKA_PLUGINS ({}): the application-http row needs KARAKA_SESSIONS or a session-postgres row: a chat is acknowledged once it is stored\n",
            plugins.display()
        )
    );
    // And a server credential.
    std::fs::write(
        &plugins,
        "- name: application-http\n  config: { path: /v1/ }\n",
    )
    .unwrap();
    let output = karaka(
        &["serve"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("KARAKA_PLUGINS", plugins.display().to_string()),
        ],
        "",
    );
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: KARAKA_PLUGINS ({}): plugin 1 (application-http): transport-http path must start with / and have no trailing slash\n",
            plugins.display()
        )
    );
    std::fs::write(&plugins, "- name: application-http\n").unwrap();
    let output = karaka(
        &["serve"],
        &[
            ("ANTHROPIC_API_KEY", "test-key".into()),
            ("KARAKA_PLUGINS", plugins.display().to_string()),
        ],
        "",
    );
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: KARAKA_PLUGINS ({}): plugin 1 (application-http): needs a server-auth row, for the application servers' credentials\n",
            plugins.display()
        )
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An ES256 key, and its SPKI PEM.
fn browser_key() -> (ring::signature::EcdsaKeyPair, String) {
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let key =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let mut der = vec![
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ];
    der.extend_from_slice(key.public_key().as_ref());
    let pem = format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        karaka_browser_auth::encode_standard(&der)
    );
    (key, pem)
}

/// A browser credential for `chat`, signed with `key` as `browser-1`.
fn browser_token(key: &ring::signature::EcdsaKeyPair, chat: &str) -> String {
    use karaka_browser_auth::encode_url;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = serde_json::json!({
        "applicationId": "app", "tenantId": "tenant", "userId": "user", "chatId": chat,
        "iss": "https://app.example", "aud": "karaka", "iat": now, "exp": now + 300,
    });
    let message = format!(
        "{}.{}",
        encode_url(
            serde_json::json!({ "alg": "ES256", "kid": "browser-1" })
                .to_string()
                .as_bytes()
        ),
        encode_url(claims.to_string().as_bytes())
    );
    let signature = key
        .sign(&ring::rand::SystemRandom::new(), message.as_bytes())
        .unwrap();
    format!("{message}.{}", encode_url(signature.as_ref()))
}

// `serve` with browser access: a browser holding an application-signed
// ES256 credential creates its chat over HTTP, follows it over the
// WebSocket, prompts it, and reads the answer's frames.
#[test]
fn serve_drives_a_browser_chat_over_the_socket() {
    use std::io::BufRead;

    let dir = scratch("serve-browser");
    let (key, pem) = browser_key();
    let indented: String = pem
        .lines()
        .map(|line| format!("          {line}\n"))
        .collect();
    std::fs::write(
        dir.join("plugins.yml"),
        format!(
            "- name: server-auth\n  config:\n    applications: [{{ id: app, chatCredential: APP_CHAT, toolCredential: APP_TOOLS }}]\n\
             - id: browser-auth\n  config:\n    applicationId: app\n    issuer: https://app.example\n    audience: karaka\n    maxTokenAgeSeconds: 1800\n    keys:\n      - id: browser-1\n        algorithm: ES256\n        publicKey: |\n{indented}\
             - id: application-http\n  config:\n    path: /v1\n    handleQuestions: false\n    browserPath: /karaka/browser\n    browserAgentIds: [main]\n    browserOrigins: [https://app.example]\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("presets.yml"), "- id: main\n  name: Main agent\n").unwrap();
    let (address, model) = serve(vec![streamed(&anthropic_text("Hello browser."))]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in VARIABLES {
        command.env_remove(name);
    }
    let nowhere = std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
    for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
        command.env(name, nowhere.join(name));
    }
    command
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{address}"))
        .env("KARAKA_PORT", "0")
        .env("KARAKA_PLUGINS", dir.join("plugins.yml"))
        .env("KARAKA_PRESETS", dir.join("presets.yml"))
        .env("KARAKA_SESSIONS", dir.join("sessions"))
        .env("APP_CHAT", "chat-secret");
    let mut child = spawn_running(&mut command);
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let origin = line
        .trim()
        .strip_prefix("karaka: listening on http://")
        .unwrap_or_else(|| panic!("{line:?}"))
        .to_owned();
    let token = browser_token(&key, "chat-1");

    let browser_post = |method: &str, body: &Value| -> (u16, String) {
        let body = body.to_string();
        let mut socket = TcpStream::connect(&origin).unwrap();
        socket
            .write_all(
                format!(
                    "POST /karaka/browser/{method} HTTP/1.1\r\nHost: x\r\nOrigin: https://app.example\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (
            head.split(' ').nth(1).unwrap().parse().unwrap(),
            body.to_owned(),
        )
    };
    assert_eq!(
        browser_post(
            "applicationCreate",
            &serde_json::json!({ "chatId": "chat-1", "agentId": "main" })
        ),
        (
            200,
            r#"{"ok":true,"value":{"chatId":"chat-1","agentId":"main"}}"#.to_owned()
        )
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (text, kinds) = runtime.block_on(async {
        use karaka_transport_http::ws::{self, Incoming, Reader};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(&origin).await.unwrap();
        stream
            .write_all(b"GET /karaka/browser/socket HTTP/1.1\r\nHost: x\r\nOrigin: https://app.example\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n")
            .await
            .unwrap();
        let mut head = Vec::new();
        let mut byte = [0_u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).await.unwrap();
            head.push(byte[0]);
        }
        assert!(head.starts_with(b"HTTP/1.1 101"), "{}", String::from_utf8_lossy(&head));
        let (read, mut write) = tokio::io::split(stream);
        let mut reader = Reader::new(read, false, 1 << 24);
        let mut send = async |message: Value| {
            let frame = ws::encode(ws::OP_TEXT, message.to_string().as_bytes(), Some([7, 7, 7, 7]));
            write.write_all(&frame).await.unwrap();
        };
        let mut next = async || -> Value {
            loop {
                if let Ok(Incoming::Text(text)) = reader.read().await {
                    return serde_json::from_str(&text).unwrap();
                }
            }
        };
        send(serde_json::json!({ "type": "hello", "credential": token })).await;
        let ready = next().await;
        assert_eq!(ready["type"], "ready", "{ready}");
        send(serde_json::json!({ "type": "follow", "id": "f", "chatId": "chat-1" })).await;
        let snapshot = next().await;
        assert_eq!(snapshot["result"]["value"]["type"], "snapshot", "{snapshot}");
        let prompt = serde_json::json!({ "chatId": "chat-1", "requestId": "browser-1", "content": [{ "type": "text", "text": "Hi from the browser" }] });
        assert_eq!(
            browser_post("applicationPrompt", &prompt),
            (200, r#"{"ok":true,"value":{"accepted":true,"duplicate":false}}"#.to_owned())
        );
        let mut text = String::new();
        let mut kinds = Vec::new();
        loop {
            let frame = next().await;
            if frame["type"] == "ping" {
                send(serde_json::json!({ "type": "pong" })).await;
                continue;
            }
            let value = &frame["result"]["value"];
            if value["type"] == "text-delta" {
                text.push_str(value["text"].as_str().unwrap());
            }
            let kind = value["event"]["type"].as_str().unwrap_or(value["type"].as_str().unwrap()).to_owned();
            kinds.push(kind.clone());
            if kind == "turn/end" {
                break;
            }
        }
        (text, kinds)
    });
    assert_eq!(text, "Hello browser.");
    assert!(kinds.contains(&"assistant/message".to_owned()), "{kinds:?}");

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert!(status.success(), "{rest}");
    let sent = model.join().expect("the model ran");
    assert!(sent[0].contains("Hi from the browser"), "{}", sent[0]);
    let _ = std::fs::remove_dir_all(&dir);
}

// `serve` with a delegated-access row: the application admits each
// browser create and prompt first, over the service-token contract, and a
// prompt's grant is kept; the application's probe opens with its
// `delegated-access` token.
#[test]
fn serve_admits_browser_requests_through_the_application() {
    use karaka_server_auth::token::{Keys, Party, Purpose, Signer, Verifier};
    use std::io::BufRead;

    let dir = scratch("delegated-access");
    let (browser, browser_pem) = browser_key();
    let (karaka_private, karaka_public) = service_key();
    let (app_private, app_public) = service_key();
    let indent = |pem: &str, by: usize| -> String {
        pem.lines()
            .map(|line| format!("{}{line}\n", " ".repeat(by)))
            .collect()
    };
    let now_ms = unix_now() * 1000;
    let owner =
        serde_json::json!({ "applicationId": "app", "tenantId": "tenant", "userId": "user" });
    let (admission_address, admission) = serve(vec![
        http_response("200 OK", &[("content-type", "application/json")], &serde_json::json!({ "owner": owner }).to_string()),
        http_response(
            "200 OK",
            &[("content-type", "application/json")],
            &serde_json::json!({ "owner": owner, "grant": "grant-1", "expiresAt": now_ms + 600_000 }).to_string(),
        ),
        http_response(
            "403 Forbidden",
            &[("content-type", "application/json")],
            r#"{"error":"Daily message limit reached.","code":"agent/limit"}"#,
        ),
    ]);
    std::fs::write(
        dir.join("plugins.yml"),
        format!(
            "- name: server-auth\n  config:\n    karakaId: local\n    signingKeyId: karaka-1\n    signingKeyCredential: KARAKA_SIGNING_KEY\n    applications:\n      - id: app\n        publicKeys:\n          - kid: app-1\n            publicKey: |\n{}\
             - id: browser-auth\n  config:\n    applicationId: app\n    issuer: https://app.example\n    audience: karaka\n    maxTokenAgeSeconds: 1800\n    keys:\n      - id: browser-1\n        algorithm: ES256\n        publicKey: |\n{}\
             - id: application-http\n  config:\n    path: /v1\n    handleQuestions: false\n    browserPath: /karaka/browser\n    browserAgentIds: [main]\n    browserMethods: [applicationHistory, applicationFollow, applicationCancel]\n    browserOrigins: [https://app.example]\n\
             - id: delegated-access\n  config:\n    applicationId: app\n    admissionUrl: http://{admission_address}/api/agent/admission\n    origins: [https://app.example]\n",
            indent(&app_public, 14),
            indent(&browser_pem, 10),
        ),
    )
    .unwrap();
    std::fs::write(dir.join("presets.yml"), "- id: main\n  name: Main agent\n").unwrap();
    let (address, model) = serve(vec![streamed(&anthropic_text("Admitted."))]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in VARIABLES {
        command.env_remove(name);
    }
    let nowhere = std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
    for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
        command.env(name, nowhere.join(name));
    }
    command
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{address}"))
        .env("KARAKA_PORT", "0")
        .env("KARAKA_PLUGINS", dir.join("plugins.yml"))
        .env("KARAKA_PRESETS", dir.join("presets.yml"))
        .env("KARAKA_SESSIONS", dir.join("sessions"))
        .env("APP_CHAT", "chat-secret")
        .env("KARAKA_SIGNING_KEY", karaka_private.replace('\n', "\\n"));
    let mut child = spawn_running(&mut command);
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let origin = line
        .trim()
        .strip_prefix("karaka: listening on http://")
        .unwrap_or_else(|| panic!("{line:?}"))
        .to_owned();
    let token = browser_token(&browser, "chat-1");
    let send = |request: String| -> (u16, String, String) {
        let mut socket = TcpStream::connect(&origin).unwrap();
        socket.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (
            head.split(' ').nth(1).unwrap().parse().unwrap(),
            head.to_ascii_lowercase(),
            body.to_owned(),
        )
    };
    let post = |method: &str, origin_header: &str, body: &Value| {
        let body = body.to_string();
        send(format!(
            "POST /karaka/browser/{method} HTTP/1.1\r\nHost: x\r\nOrigin: {origin_header}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    };
    let create = serde_json::json!({ "chatId": "chat-1", "agentId": "main" });
    let (status, head, body) = post("applicationCreate", "https://app.example", &create);
    assert_eq!(
        (status, body.as_str()),
        (
            200,
            r#"{"ok":true,"value":{"chatId":"chat-1","agentId":"main"}}"#
        )
    );
    assert!(
        head.contains("access-control-allow-origin: https://app.example"),
        "{head}"
    );
    let prompt = serde_json::json!({ "chatId": "chat-1", "requestId": "r1", "content": [{ "type": "text", "text": "Hi through admission" }] });
    let (status, _, body) = post("applicationPrompt", "https://app.example", &prompt);
    assert_eq!(
        (status, body.as_str()),
        (
            200,
            r#"{"ok":true,"value":{"accepted":true,"duplicate":false}}"#
        )
    );
    let refused = serde_json::json!({ "chatId": "chat-1", "requestId": "r2", "content": [{ "type": "text", "text": "Again" }] });
    let (status, _, body) = post("applicationPrompt", "https://app.example", &refused);
    assert_eq!(
        (status, body.as_str()),
        (
            403,
            r#"{"ok":false,"error":{"code":"agent/limit","message":"Daily message limit reached.","details":{}}}"#
        )
    );
    // Refused before admission: another origin, and a preflight answered.
    let (status, _, body) = post("applicationPrompt", "https://evil.example", &refused);
    assert_eq!(
        (status, body.as_str()),
        (
            403,
            r#"{"ok":false,"error":{"code":"gateway/forbidden","message":"Browser origin is forbidden.","details":{}}}"#
        )
    );
    let (status, head, _) = send("OPTIONS /karaka/browser/applicationCreate HTTP/1.1\r\nHost: x\r\nOrigin: https://app.example\r\nConnection: close\r\n\r\n".to_owned());
    assert_eq!(status, 204);
    assert!(head.contains("access-control-max-age: 7200"), "{head}");
    assert!(
        head.contains("access-control-allow-headers: authorization,content-type"),
        "{head}"
    );

    // The probe opens with the application's `delegated-access` token only.
    let app = Signer::new(
        "app-1",
        karaka_jws::SigningKey::from_pkcs8_pem(&app_private).unwrap(),
    );
    let probe = |purpose| {
        let token = app
            .sign(
                &Party::App("app".into()),
                &Party::Karaka("local".into()),
                purpose,
                None,
                unix_now(),
            )
            .unwrap();
        send(format!(
            "GET /v1/delegated-access HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ))
    };
    let (status, _, body) = probe(Purpose::DelegatedAccess);
    assert_eq!(
        (status, body.as_str()),
        (200, r#"{"protocol":"play-this-life-delegated-v2"}"#)
    );
    let (status, _, body) = probe(Purpose::AssessmentWork);
    assert_eq!(
        (status, body.as_str()),
        (401, r#"{"error":"invalid_service_token"}"#)
    );

    // The health check opens with a `health` token, and storage answers.
    let signed = |purpose| {
        app.sign(
            &Party::App("app".into()),
            &Party::Karaka("local".into()),
            purpose,
            None,
            unix_now(),
        )
        .unwrap()
    };
    let get = |path: &str, token: &str| {
        send(format!(
            "GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ))
    };
    let (status, head, body) = get("/v1/health", &signed(Purpose::Health));
    assert_eq!((status, body.as_str()), (200, r#"{"ready":true}"#));
    assert!(head.contains("cache-control: no-store"), "{head}");
    let (status, _, body) = get("/v1/health", &signed(Purpose::DelegatedAccess));
    assert_eq!(
        (status, body.as_str()),
        (401, r#"{"error":"invalid_service_token"}"#)
    );
    // The chat API: the application, having keys, calls with `chats`
    // tokens; no fixed secret opens it.
    let (status, _, body) = get("/v1/agents", &signed(Purpose::Chats));
    assert_eq!(status, 200, "{body}");
    let (status, _, _) = get("/v1/agents", "chat-secret");
    assert_eq!(status, 401);

    // The prompt ran its turn.
    let sent = model.join().expect("the model ran");
    assert!(sent[0].contains("Hi through admission"), "{}", sent[0]);
    // Each admission carried a fresh `admission` token and the browser's
    // credential, and named the method and the body.
    let app_side = Verifier::new(
        Party::Karaka("local".into()),
        Party::App("app".into()),
        Keys::new([("karaka-1", karaka_public.as_str())]).unwrap(),
    );
    let requests = admission.join().unwrap();
    assert_eq!(requests.len(), 3);
    for (request, method) in requests.iter().zip([
        "applicationCreate",
        "applicationPrompt",
        "applicationPrompt",
    ]) {
        let header = |name: &str| {
            request.split("\r\n").find_map(|line| {
                let (key, value) = line.split_once(": ")?;
                key.eq_ignore_ascii_case(name).then_some(value.to_owned())
            })
        };
        let admission_token = header("authorization").unwrap();
        app_side
            .verify(
                admission_token.strip_prefix("Bearer ").unwrap(),
                Purpose::Admission,
                unix_now(),
            )
            .unwrap_or_else(|refusal| panic!("{refusal}"));
        assert_eq!(
            header("x-karaka-user-credential"),
            Some(format!("Bearer {token}"))
        );
        let sent: Value = serde_json::from_str(self::body(request)).unwrap();
        assert_eq!(sent["method"], method);
        assert_eq!(sent["body"]["chatId"], "chat-1");
    }

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert!(status.success(), "{rest}");
    for line in [
        "karaka: Delegated access probe's service token refused: SERVICE_TOKEN_AUDIENCE\n",
        "karaka: Health check's service token refused: SERVICE_TOKEN_AUDIENCE\n",
    ] {
        assert!(rest.contains(line), "{rest}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// `serve` with delegated access and an application endpoint: a tool call
// in a browser chat's admitted turn carries a `tools` token with that
// request's grant; a worker's call carries one without a grant; and a
// turn whose request has no grant fails its application tool before it
// is sent.
#[test]
fn an_application_tool_call_carries_its_requests_grant() {
    use karaka_server_auth::token::{Keys, Party, Purpose, Signer, Verifier};
    use std::io::BufRead;

    let dir = scratch("tool-grant");
    let (browser, browser_pem) = browser_key();
    let (karaka_private, karaka_public) = service_key();
    let (app_private, app_public) = service_key();
    let indent = |pem: &str, by: usize| -> String {
        pem.lines()
            .map(|line| format!("{}{line}\n", " ".repeat(by)))
            .collect()
    };
    let owner =
        serde_json::json!({ "applicationId": "app", "tenantId": "tenant", "userId": "user" });
    let (admission_address, _admission) = serve(vec![
        http_response("200 OK", &[("content-type", "application/json")], &serde_json::json!({ "owner": owner }).to_string()),
        http_response(
            "200 OK",
            &[("content-type", "application/json")],
            &serde_json::json!({ "owner": owner, "grant": "grant-1", "expiresAt": unix_now() * 1000 + 600_000 }).to_string(),
        ),
    ]);
    let (url, calls) = application_endpoint();
    std::fs::write(
        dir.join("plugins.yml"),
        format!(
            "- id: application-catalog\n  config: {{ servers: [app] }}\n\
             - name: server-auth\n  config:\n    karakaId: local\n    signingKeyId: karaka-1\n    signingKeyCredential: KARAKA_SIGNING_KEY\n    applications:\n      - id: app\n        publicKeys:\n          - kid: app-1\n            publicKey: |\n{}\
             - id: app-tools\n  name: '@karaka-ai/mcp-application'\n  config:\n    applicationId: app\n    serverName: app\n    url: {url}\n    allow: [mcp__app__lookup]\n    reconnect: {{ enabled: false }}\n\
             - id: browser-auth\n  config:\n    applicationId: app\n    issuer: https://app.example\n    audience: karaka\n    maxTokenAgeSeconds: 1800\n    keys:\n      - id: browser-1\n        algorithm: ES256\n        publicKey: |\n{}\
             - id: application-http\n  config:\n    path: /v1\n    handleQuestions: false\n    browserPath: /karaka/browser\n    browserAgentIds: [main]\n    browserMethods: [applicationHistory, applicationFollow, applicationCancel]\n    browserOrigins: [https://app.example]\n\
             - id: delegated-access\n  config:\n    applicationId: app\n    admissionUrl: http://{admission_address}/api/agent/admission\n    origins: [https://app.example]\n",
            indent(&app_public, 14),
            indent(&browser_pem, 10),
        ),
    )
    .unwrap();
    std::fs::write(dir.join("presets.yml"), APPLICATION_PRESETS).unwrap();
    // Three turns, each a call of the tool and then an answer.
    let (address, model) = serve(vec![
        streamed(ANTHROPIC_APP_LOOKUP),
        streamed(&anthropic_text("Granted.")),
        streamed(ANTHROPIC_APP_LOOKUP),
        streamed(&anthropic_text("Worked.")),
        streamed(ANTHROPIC_APP_LOOKUP),
        streamed(&anthropic_text("Refused.")),
    ]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in VARIABLES {
        command.env_remove(name);
    }
    let nowhere = std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
    for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
        command.env(name, nowhere.join(name));
    }
    command
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{address}"))
        .env("KARAKA_PORT", "0")
        .env("KARAKA_PLUGINS", dir.join("plugins.yml"))
        .env("KARAKA_PRESETS", dir.join("presets.yml"))
        .env("KARAKA_SESSIONS", dir.join("sessions"))
        .env("KARAKA_SIGNING_KEY", karaka_private.replace('\n', "\\n"));
    let mut child = spawn_running(&mut command);
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let origin = line
        .trim()
        .strip_prefix("karaka: listening on http://")
        .unwrap_or_else(|| panic!("{line:?}"))
        .to_owned();
    let send = |request: String| -> (u16, String) {
        let mut socket = TcpStream::connect(&origin).unwrap();
        socket.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (
            head.split(' ').nth(1).unwrap().parse().unwrap(),
            body.to_owned(),
        )
    };
    let post = |path: &str, authorization: &str, extra: &str, body: &Value| {
        let body = body.to_string();
        send(format!(
            "POST {path} HTTP/1.1\r\nHost: x\r\n{extra}Authorization: Bearer {authorization}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    };
    let app = Signer::new(
        "app-1",
        karaka_jws::SigningKey::from_pkcs8_pem(&app_private).unwrap(),
    );
    let chats = || {
        app.sign(
            &Party::App("app".into()),
            &Party::Karaka("local".into()),
            Purpose::Chats,
            None,
            unix_now(),
        )
        .unwrap()
    };
    let turn_ends = |chat: &str, user: &str| -> usize {
        let (status, body) = post(
            &format!("/v1/chats/{chat}/history"),
            &chats(),
            "",
            &serde_json::json!({ "tenantId": "tenant", "userId": user }),
        );
        assert_eq!(status, 200, "{body}");
        let history: Value = serde_json::from_str(&body).unwrap();
        history["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["type"] == "turn-end")
            .count()
    };
    let wait = |chat: &str, user: &str| {
        for _ in 0..300 {
            if turn_ends(chat, user) >= 1 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("{chat}'s turn didn't end");
    };
    let prompt = |text: &str, request: &str, chat: &str| serde_json::json!({ "chatId": chat, "requestId": request, "content": [{ "type": "text", "text": text }] });

    // 1. The browser's admitted prompt: the call carries its grant.
    let token = browser_token(&browser, "chat-1");
    let origin_header = "Origin: https://app.example\r\n";
    let (status, body) = post(
        "/karaka/browser/applicationCreate",
        &token,
        origin_header,
        &serde_json::json!({ "chatId": "chat-1", "agentId": "main" }),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = post(
        "/karaka/browser/applicationPrompt",
        &token,
        origin_header,
        &prompt("find it", "r1", "chat-1"),
    );
    assert_eq!(status, 200, "{body}");
    wait("chat-1", "user");

    // 2. A worker's chat, through the chat API: its call carries no grant.
    let worker = "assessment:job-1";
    let identity = |body: Value, user: &str| {
        let mut body = body;
        body["tenantId"] = serde_json::json!("tenant");
        body["userId"] = serde_json::json!(user);
        body
    };
    let (status, body) = post(
        "/v1/chats",
        &chats(),
        "",
        &identity(
            serde_json::json!({ "agentId": "main", "chatId": "work-1" }),
            worker,
        ),
    );
    assert!(status == 200 || status == 201, "{status} {body}");
    let (status, body) = post(
        "/v1/chats/work-1/messages",
        &chats(),
        "",
        &identity(
            serde_json::json!({ "requestId": "w1", "content": [{ "type": "text", "text": "assess" }] }),
            worker,
        ),
    );
    assert!(status == 200 || status == 202, "{status} {body}");
    wait("work-1", worker);

    // 3. A user's chat prompted with no admission: no grant, so the tool
    // fails before it is sent.
    let (status, body) = post(
        "/v1/chats",
        &chats(),
        "",
        &identity(
            serde_json::json!({ "agentId": "main", "chatId": "chat-2" }),
            "user",
        ),
    );
    assert!(status == 200 || status == 201, "{status} {body}");
    let (status, body) = post(
        "/v1/chats/chat-2/messages",
        &chats(),
        "",
        &identity(
            serde_json::json!({ "requestId": "r9", "content": [{ "type": "text", "text": "find it" }] }),
            "user",
        ),
    );
    assert!(status == 200 || status == 202, "{status} {body}");
    wait("chat-2", "user");

    let sent = model.join().expect("the model ran");
    assert!(
        self::body(&sent[5])
            .contains("This chat request no longer has tool access. Send a new message."),
        "{}",
        self::body(&sent[5])
    );
    // Two calls reached the application, each with a fresh `tools` token
    // it verifies with Karaka's key; the grant only on the user's.
    let app_side = Verifier::new(
        Party::Karaka("local".into()),
        Party::App("app".into()),
        Keys::new([("karaka-1", karaka_public.as_str())]).unwrap(),
    );
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let grants: Vec<(Value, Option<String>)> = calls
        .iter()
        .map(|(params, authorization)| {
            let token = authorization
                .as_deref()
                .unwrap()
                .strip_prefix("Bearer ")
                .unwrap();
            let verified = app_side
                .verify(token, Purpose::Tools, unix_now())
                .unwrap_or_else(|refusal| panic!("{refusal}"));
            (params["_meta"]["karaka"].clone(), verified.grant)
        })
        .collect();
    assert_eq!(
        grants,
        [
            (
                serde_json::json!({ "applicationId": "app", "tenantId": "tenant", "userId": "user", "chatId": "chat-1" }),
                Some("grant-1".to_owned())
            ),
            (
                serde_json::json!({ "applicationId": "app", "tenantId": "tenant", "userId": worker, "chatId": "work-1" }),
                None
            ),
        ]
    );

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert!(status.success(), "{rest}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The NDJSON frames of a whole chunked response, keepalive newlines left
/// out.
fn ndjson_frames(raw: &str) -> Vec<Value> {
    let (_, mut rest) = raw.split_once("\r\n\r\n").expect("a head");
    let mut body = String::new();
    while let Some((size, after)) = rest.split_once("\r\n") {
        let size = usize::from_str_radix(size.trim(), 16).expect("a chunk size");
        if size == 0 {
            break;
        }
        body.push_str(&after[..size]);
        rest = &after[size + 2..];
    }
    body.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("{line}")))
        .collect()
}

// `serve`'s browser chat: a prompt on a new chat creates it and streams
// its events to the turn that answers it; a second prompt sent while that
// turn runs steers into it; attach catches up from `after`; a repeated
// request is a duplicate.
#[test]
fn the_browser_chat_streams_a_prompt_steers_and_attaches() {
    use std::io::BufRead;
    use std::sync::mpsc;

    let dir = scratch("browser-chat");
    let (browser, browser_pem) = browser_key();
    let (karaka_private, _) = service_key();
    let indent = |pem: &str, by: usize| -> String {
        pem.lines()
            .map(|line| format!("{}{line}\n", " ".repeat(by)))
            .collect()
    };
    let owner =
        serde_json::json!({ "applicationId": "app", "tenantId": "tenant", "userId": "user" });
    let admitted = http_response(
        "200 OK",
        &[("content-type", "application/json")],
        &serde_json::json!({ "owner": owner, "grant": "grant-1", "expiresAt": unix_now() * 1000 + 600_000 }).to_string(),
    );
    let (admission_address, _admission) = serve(vec![admitted.clone(), admitted.clone(), admitted]);
    // The model: the first call waits for `release`, so a second prompt
    // arrives while the turn runs; the second call answers the steer.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (release, released) = mpsc::channel::<()>();
    let (arrived, arrival) = mpsc::channel::<()>();
    let model = thread::spawn(move || {
        let mut requests = Vec::new();
        for (index, reply) in ["First answer.", "Steered answer."].into_iter().enumerate() {
            let (mut socket, _) = listener.accept().unwrap();
            requests.push(read_request(&mut socket));
            if index == 0 {
                arrived.send(()).unwrap();
                released.recv().unwrap();
            }
            socket
                .write_all(streamed(&anthropic_text(reply)).as_bytes())
                .unwrap();
        }
        requests
    });
    std::fs::write(
        dir.join("plugins.yml"),
        format!(
            "- name: server-auth\n  config:\n    karakaId: local\n    signingKeyId: karaka-1\n    signingKeyCredential: KARAKA_SIGNING_KEY\n    applications:\n      - {{ id: app, chatCredential: APP_CHAT, toolCredential: APP_TOOLS }}\n\
             - id: browser-auth\n  config:\n    applicationId: app\n    issuer: https://app.example\n    audience: karaka\n    maxTokenAgeSeconds: 1800\n    keys:\n      - id: browser-1\n        algorithm: ES256\n        publicKey: |\n{}\
             - id: application-http\n  config:\n    path: /v1\n    handleQuestions: false\n    browserPath: /karaka/browser\n    browserAgentIds: [main]\n    browserMethods: [applicationHistory, applicationFollow, applicationCancel]\n    browserOrigins: [https://app.example]\n\
             - id: delegated-access\n  config:\n    applicationId: app\n    admissionUrl: http://{admission_address}/api/agent/admission\n    origins: [https://app.example]\n    chatAgentId: main\n",
            indent(&browser_pem, 10),
        ),
    )
    .unwrap();
    std::fs::write(dir.join("presets.yml"), "- id: main\n  name: Main agent\n").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in VARIABLES {
        command.env_remove(name);
    }
    let nowhere = std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
    for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
        command.env(name, nowhere.join(name));
    }
    command
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{address}"))
        .env("KARAKA_PORT", "0")
        .env("KARAKA_PLUGINS", dir.join("plugins.yml"))
        .env("KARAKA_PRESETS", dir.join("presets.yml"))
        .env("KARAKA_SESSIONS", dir.join("sessions"))
        .env("KARAKA_SIGNING_KEY", karaka_private.replace('\n', "\\n"));
    let mut child = spawn_running(&mut command);
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let origin = line
        .trim()
        .strip_prefix("karaka: listening on http://")
        .unwrap_or_else(|| panic!("{line:?}"))
        .to_owned();
    let token = browser_token(&browser, "chat-1");
    let open = |body: Value| -> TcpStream {
        let body = body.to_string();
        let mut socket = TcpStream::connect(&origin).unwrap();
        socket
            .write_all(
                format!(
                    "POST /karaka/browser/chat HTTP/1.1\r\nHost: x\r\nOrigin: https://app.example\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
        socket
    };
    let whole = |mut socket: TcpStream| -> String {
        let mut answer = String::new();
        socket.read_to_string(&mut answer).unwrap();
        answer
    };
    let prompt = |request: &str, text: &str, after: i64| {
        serde_json::json!({ "op": "prompt", "chatId": "chat-1", "after": after, "requestId": request,
            "content": [{ "type": "text", "text": text }] })
    };

    // The first prompt creates the chat; its turn waits on the model.
    let first = open(prompt("r1", "Hello", -1));
    arrival.recv().unwrap();
    // A second prompt while that turn runs joins it.
    let second = open(prompt("r2", "And also this", -1));
    std::thread::sleep(std::time::Duration::from_millis(300));
    release.send(()).unwrap();
    let first = whole(first);
    let second = whole(second);
    assert!(first.starts_with("HTTP/1.1 200 "), "{first}");
    assert!(
        first
            .to_ascii_lowercase()
            .contains("content-type: application/x-ndjson"),
        "{first}"
    );
    let first = ndjson_frames(&first);
    let second = ndjson_frames(&second);
    for frames in [&first, &second] {
        assert_eq!(
            frames[0],
            serde_json::json!({ "type": "ack", "duplicate": false }),
            "{frames:?}"
        );
        assert_eq!(
            frames.last().unwrap(),
            &serde_json::json!({ "type": "end", "reason": "turn" }),
            "{frames:?}"
        );
    }
    let events = |frames: &[Value]| -> Vec<(String, Option<String>)> {
        frames
            .iter()
            .filter(|frame| frame["type"] == "event")
            .map(|frame| {
                (
                    frame["event"]["type"].as_str().unwrap().to_owned(),
                    frame["event"]["data"]["source"]["rpcId"]
                        .as_str()
                        .map(str::to_owned),
                )
            })
            .collect()
    };
    // One turn: both messages, then the answers, then its end.
    let seen = events(&first);
    let types: Vec<&str> = seen.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(
        types.iter().filter(|kind| **kind == "turn/start").count(),
        1,
        "{types:?}"
    );
    assert_eq!(
        types.iter().filter(|kind| **kind == "turn/end").count(),
        1,
        "{types:?}"
    );
    assert!(
        seen.contains(&("user/message".to_owned(), Some("r1".to_owned()))),
        "{seen:?}"
    );
    assert!(
        seen.contains(&("user/message".to_owned(), Some("r2".to_owned()))),
        "{seen:?}"
    );
    // Text streamed live on the first stream, at the cursor of its events.
    assert!(
        first
            .iter()
            .any(|frame| frame["type"] == "text-delta" && frame["text"] == "First answer."),
        "{first:?}"
    );
    let sent = model.join().unwrap();
    assert!(
        self::body(&sent[1]).contains("And also this"),
        "{}",
        self::body(&sent[1])
    );

    // Attach after the last event: nothing new, and no open turn.
    let last = first
        .iter()
        .filter(|frame| frame["type"] == "event")
        .filter_map(|frame| frame["event"]["seq"].as_i64())
        .max()
        .unwrap();
    let attach = |after: i64| {
        ndjson_frames(&whole(open(
            serde_json::json!({ "op": "attach", "chatId": "chat-1", "after": after }),
        )))
    };
    assert_eq!(
        attach(last),
        [
            serde_json::json!({ "type": "ack", "duplicate": false }),
            serde_json::json!({ "type": "end", "reason": "idle" })
        ]
    );
    // From the start, every event once, in order.
    let caught = attach(-1);
    let seqs: Vec<i64> = caught
        .iter()
        .filter_map(|frame| frame["event"]["seq"].as_i64())
        .collect();
    assert_eq!(seqs, (0..=last).collect::<Vec<_>>());
    // The same request again is a duplicate; its stream ends at its turn.
    let again = ndjson_frames(&whole(open(prompt("r1", "Hello", -1))));
    assert_eq!(
        again[0],
        serde_json::json!({ "type": "ack", "duplicate": true })
    );
    assert_eq!(
        again.last().unwrap(),
        &serde_json::json!({ "type": "end", "reason": "turn" })
    );

    // Another chat than the credential's, and a malformed operation.
    let refused = whole(open(
        serde_json::json!({ "op": "attach", "chatId": "chat-2", "after": -1 }),
    ));
    assert!(refused.starts_with("HTTP/1.1 403 "), "{refused}");
    assert!(refused.ends_with(r#"{"ok":false,"error":{"code":"gateway/forbidden","message":"Chat access is forbidden.","details":{}}}"#), "{refused}");
    let bad = whole(open(
        serde_json::json!({ "op": "attach", "chatId": "chat-1" }),
    ));
    assert!(bad.starts_with("HTTP/1.1 400 "), "{bad}");
    assert!(bad.contains("Invalid chat request."), "{bad}");

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert!(status.success(), "{rest}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The application's admission for
/// [`a_photo_goes_from_a_prompt_to_the_model_and_the_log`]: it admits every
/// prompt, and keeps what it was asked.
fn admit_everything() -> (SocketAddr, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let asked = std::sync::Arc::<std::sync::Mutex<Vec<Value>>>::default();
    let kept = asked.clone();
    thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let request = read_request(&mut socket);
            assert!(request.starts_with("POST /admission "), "{request}");
            kept.lock()
                .unwrap()
                .push(serde_json::from_str(body(&request)).unwrap());
            let answer = serde_json::json!({
                "owner": { "applicationId": "app", "tenantId": "tenant", "userId": "user" },
                "grant": "grant-1", "expiresAt": unix_now() * 1000 + 600_000 });
            socket
                .write_all(http_response("200 OK", &[], &answer.to_string()).as_bytes())
                .unwrap();
        }
    });
    (address, asked)
}

/// A store that speaks S3, on localhost: each object's path, and its bytes.
type Objects = std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>>;

fn s3_store() -> (SocketAddr, Objects) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let objects = Objects::default();
    let kept = objects.clone();
    thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut request = Vec::new();
            let (head, start) = loop {
                let mut chunk = [0; 4096];
                let read = socket.read(&mut chunk).unwrap();
                request.extend_from_slice(&chunk[..read]);
                if let Some(at) = request.windows(4).position(|end| end == b"\r\n\r\n") {
                    break (String::from_utf8(request[..at].to_vec()).unwrap(), at + 4);
                }
            };
            assert!(
                head.contains("authorization: AWS4-HMAC-SHA256 Credential=store-id/"),
                "{head}"
            );
            let mut line = head.split(' ');
            let (method, path) = (line.next().unwrap(), line.next().unwrap());
            let mut objects = kept.lock().unwrap();
            let answer = if method == "PUT" {
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "));
                let length: usize = length.unwrap().parse().unwrap();
                while request.len() < start + length {
                    let mut chunk = [0; 4096];
                    let read = socket.read(&mut chunk).unwrap();
                    request.extend_from_slice(&chunk[..read]);
                }
                objects.insert(path.to_owned(), request[start..].to_vec());
                http_response("200 OK", &[], "").into_bytes()
            } else if let Some(object) = objects.get(path) {
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    object.len()
                );
                [head.as_bytes(), object].concat()
            } else {
                http_response(
                    "404 Not Found",
                    &[],
                    "<Error><Code>NoSuchKey</Code></Error>",
                )
                .into_bytes()
            };
            socket.write_all(&answer).unwrap();
        }
    });
    (address, objects)
}

#[test]
fn a_photo_goes_from_a_prompt_to_the_model_and_the_log() {
    a_photos_journey(None);
}

// With an `attachment-s3` row, the photo is copied there, and read back once
// it is no longer on disk.
#[test]
fn a_photo_no_longer_on_disk_comes_back_from_the_lasting_store() {
    a_photos_journey(Some(s3_store()));
}

// `serve` with no attachment-local row: a browser's prompt carries a photo,
// which goes to the model as base64 with that prompt and with the next one,
// from the harness home's folder, until it is no longer there. Then an
// application's server sends one over `/v1`.
fn a_photos_journey(store: Option<(SocketAddr, Objects)>) {
    use karaka_server_auth::token::{Party, Purpose, Signer};
    use std::io::BufRead;

    const PHOTO: &[u8] = include_bytes!("../../karaka-attachment-local/tests/samples/3x2.png");
    const ID: &str = "sha256:eee42a7dcf3e6ce5ea32bc53b8e1c25d43db6878e7494e6098b3dd1daffc3e92";

    let dir = scratch(if store.is_some() {
        "photo-store"
    } else {
        "photo"
    });
    let store_row = store.as_ref().map_or_else(String::new, |(address, _)| {
        format!(
            "- id: attachment-s3\n  config:\n    endpoint: http://{address}/s3\n    region: local\n    bucket: chat\n    accessKeyIdCredential: STORE_ID\n    secretAccessKeyCredential: STORE_SECRET\n"
        )
    });
    let (browser, browser_pem) = browser_key();
    let (karaka_private, _) = service_key();
    let (app_private, app_public) = service_key();
    let indent = |pem: &str, by: usize| -> String {
        pem.lines()
            .map(|line| format!("{}{line}\n", " ".repeat(by)))
            .collect()
    };
    let (app, admitted) = admit_everything();
    let (address, model) = serve(
        ["A cat.", "Still a cat.", "It's gone.", "A cat too."]
            .map(|reply| streamed(&anthropic_text(reply)))
            .to_vec(),
    );
    std::fs::write(
        dir.join("plugins.yml"),
        format!(
            "- name: server-auth\n  config:\n    karakaId: local\n    signingKeyId: karaka-1\n    signingKeyCredential: KARAKA_SIGNING_KEY\n    applications:\n      - id: app\n        publicKeys:\n          - kid: app-1\n            publicKey: |\n{}\
             - id: browser-auth\n  config:\n    applicationId: app\n    issuer: https://app.example\n    audience: karaka\n    maxTokenAgeSeconds: 1800\n    keys:\n      - id: browser-1\n        algorithm: ES256\n        publicKey: |\n{}\
             - id: application-http\n  config:\n    path: /v1\n    handleQuestions: false\n\
             - id: delegated-access\n  config:\n    applicationId: app\n    admissionUrl: http://{app}/admission\n    origins: [https://app.example]\n    chatAgentId: main\n{store_row}",
            indent(&app_public, 14),
            indent(&browser_pem, 10),
        ),
    )
    .unwrap();
    std::fs::write(dir.join("presets.yml"), "- id: main\n  name: Main agent\n").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in VARIABLES {
        command.env_remove(name);
    }
    command
        .env("DSH_HOME", dir.join("home"))
        .env("DSH_AGENTS_HOME", dir.join("agents"))
        .env("DSH_BUNDLED_SKILL_DIR", dir.join("skills"))
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("STORE_ID", "store-id")
        .env("STORE_SECRET", "store-secret")
        .env("ANTHROPIC_BASE_URL", format!("http://{address}"))
        .env("KARAKA_PORT", "0")
        .env("KARAKA_PLUGINS", dir.join("plugins.yml"))
        .env("KARAKA_PRESETS", dir.join("presets.yml"))
        .env("KARAKA_SESSIONS", dir.join("sessions"))
        .env("KARAKA_SIGNING_KEY", karaka_private.replace('\n', "\\n"));
    let mut child = spawn_running(&mut command);
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let origin = line
        .trim()
        .strip_prefix("karaka: listening on http://")
        .unwrap_or_else(|| panic!("{line:?}"))
        .to_owned();
    let post = |path: &str, token: &str, body: Value| -> String {
        let body = body.to_string();
        let mut socket = TcpStream::connect(&origin).unwrap();
        socket
            .write_all(
                format!(
                    "POST {path} HTTP/1.1\r\nHost: x\r\nOrigin: https://app.example\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).unwrap();
        answer
    };
    let token = browser_token(&browser, "chat:1");
    let prompt = |request: &str, content: Value| {
        let answer = post(
            "/karaka/browser/chat",
            &token,
            serde_json::json!({ "op": "prompt", "chatId": "chat:1", "after": -1,
                                "requestId": request, "content": content }),
        );
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
        let frames = ndjson_frames(&answer);
        assert_eq!(
            frames.last().unwrap(),
            &serde_json::json!({ "type": "end", "reason": "turn" }),
            "{frames:?}"
        );
    };
    let text = |text: &str| serde_json::json!({ "type": "text", "text": text });

    let data = karaka_browser_auth::encode_standard(PHOTO);
    let photo = serde_json::json!({ "type": "image", "mediaType": "image/png", "data": data });
    prompt("r1", serde_json::json!([text("What is this?"), photo]));
    prompt("r2", serde_json::json!([text("Are you sure?")]));
    let folder = dir.join("home/attachments/v1");
    let hash = ID.strip_prefix("sha256:").unwrap();
    let file = folder.join("chat=3A1").join(hash);
    if let Some((_, objects)) = &store {
        // The copy is made in the background; the marker says it is done.
        let marker = file.with_extension("saved");
        let tries = (0..500).take_while(|_| !marker.exists());
        tries.for_each(|_| thread::sleep(std::time::Duration::from_millis(10)));
        let path = format!("/s3/chat/photos/chat%3D3A1/{hash}");
        assert_eq!(
            objects.lock().unwrap().get(&path).map(Vec::as_slice),
            Some(PHOTO)
        );
    }
    std::fs::remove_file(&file).unwrap();
    prompt("r3", serde_json::json!([text("And now?")]));

    // An application's server has no admission to go through.
    let app = Signer::new(
        "app-1",
        karaka_jws::SigningKey::from_pkcs8_pem(&app_private).unwrap(),
    );
    let server = |path: &str, fields: Value| {
        let (from, to) = (Party::App("app".into()), Party::Karaka("local".into()));
        let token = app
            .sign(&from, &to, Purpose::Chats, None, unix_now())
            .unwrap();
        let mut body = serde_json::json!({ "tenantId": "tenant", "userId": "user" });
        body.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        post(path, &token, body)
    };
    let created = server(
        "/v1/chats",
        serde_json::json!({ "agentId": "main", "chatId": "chat-2" }),
    );
    assert!(created.starts_with("HTTP/1.1 201 "), "{created}");
    let sent = server(
        "/v1/chats/chat-2/messages",
        serde_json::json!({ "requestId": "r4", "content": [photo] }),
    );
    assert!(sent.starts_with("HTTP/1.1 202 "), "{sent}");

    let sent: Vec<Value> = model
        .join()
        .unwrap()
        .iter()
        .map(|request| serde_json::from_str(body(request)).unwrap())
        .collect();
    // The whole conversation as each request has it, `shown` in the photo's
    // place, and the cache marker on its last block.
    let image = serde_json::json!({ "type": "image",
        "source": { "type": "base64", "media_type": "image/png", "data": data } });
    let context = sent[0]["messages"][1].clone();
    assert!(
        context.to_string().contains("Current runtime context."),
        "{context}"
    );
    let conversation = |shown: &Value, turns: usize| -> Value {
        let user = |content: Value| serde_json::json!({ "role": "user", "content": content });
        let assistant =
            |said: &str| serde_json::json!({ "role": "assistant", "content": [text(said)] });
        let mut messages = vec![
            user(serde_json::json!([text("What is this?"), shown])),
            context.clone(),
            assistant("A cat."),
            user(serde_json::json!([text("Are you sure?")])),
            assistant("Still a cat."),
            user(serde_json::json!([text("And now?")])),
        ];
        messages.truncate(turns * 2);
        // The runtime context has the first request's marker.
        for message in &mut messages[1..] {
            let block = message["content"][0].as_object_mut().unwrap();
            block.remove("cache_control");
        }
        messages.last_mut().unwrap()["content"][0]["cache_control"] =
            serde_json::json!({ "type": "ephemeral" });
        Value::Array(messages)
    };
    assert_eq!(sent[0]["messages"], conversation(&image, 1));
    assert_eq!(sent[1]["messages"], conversation(&image, 2));
    let gone = text("[image no longer available; earlier replies in this chat may have seen it]");
    let shown = if store.is_some() { &image } else { &gone };
    assert_eq!(sent[2]["messages"], conversation(shown, 3));
    assert_eq!(file.exists(), store.is_some(), "kept on disk again");
    assert_eq!(
        sent[3]["messages"][0],
        serde_json::json!({ "role": "user", "content": [image] })
    );
    // The application was asked once a prompt, and told the photo's facts.
    let facts = serde_json::json!({ "type": "image", "attachmentId": ID,
        "mediaType": "image/png", "bytes": PHOTO.len(), "width": 3, "height": 2 });
    let asked = |request: &str, content: Value| {
        serde_json::json!({ "method": "applicationPrompt", "body": {
            "chatId": "chat:1", "requestId": request, "content": content } })
    };
    assert_eq!(
        *admitted.lock().unwrap(),
        [
            asked("r1", serde_json::json!([text("What is this?"), facts])),
            asked("r2", serde_json::json!([text("Are you sure?")])),
            asked("r3", serde_json::json!([text("And now?")])),
        ]
    );

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert!(status.success(), "{rest}");

    // The logs have the reference and no bytes.
    let mut reference = facts;
    reference.as_object_mut().unwrap().remove("type");
    for (chat, at) in [("chat:1", 1), ("chat-2", 0)] {
        let logged = stored_events(&dir.join("sessions"), chat);
        let message = logged
            .iter()
            .find(|event| event["type"] == "user/message")
            .unwrap();
        assert_eq!(
            message["data"]["content"][at],
            serde_json::json!({ "type": "image", "attachment": reference })
        );
        assert!(!Value::Array(logged).to_string().contains(&data));
    }
    // Nothing else is in the folder: the second chat's photo is its own.
    assert_eq!(
        std::fs::read(folder.join("chat-2").join(hash)).unwrap(),
        PHOTO
    );
}

// `serve`'s browser chat, answer and cancel: the model's question in a
// browser-opened chat pauses its streams with the interaction, attach
// shows it again, an answer settles it and streams the rest of the turn;
// cancel stops a running turn, and on an idle chat ends at once.
#[test]
fn the_browser_chat_answers_questions_and_cancels() {
    use std::io::BufRead;
    use std::sync::mpsc;

    let dir = scratch("browser-chat-answer");
    let (browser, browser_pem) = browser_key();
    let (karaka_private, _) = service_key();
    let indent = |pem: &str, by: usize| -> String {
        pem.lines()
            .map(|line| format!("{}{line}\n", " ".repeat(by)))
            .collect()
    };
    let owner =
        serde_json::json!({ "applicationId": "app", "tenantId": "tenant", "userId": "user" });
    let admitted = http_response(
        "200 OK",
        &[("content-type", "application/json")],
        &serde_json::json!({ "owner": owner, "grant": "grant-1", "expiresAt": unix_now() * 1000 + 600_000 }).to_string(),
    );
    let (admission_address, _admission) = serve(vec![admitted.clone(), admitted]);
    // The model: a question, the answer's reply, then a call held until
    // `release`, which the cancel stops.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (release, released) = mpsc::channel::<()>();
    let (arrived, arrival) = mpsc::channel::<()>();
    let model = thread::spawn(move || {
        let replies = [
            streamed(&anthropic_asks(&package_question())),
            streamed(&anthropic_text("You picked npm.")),
            streamed(&anthropic_text("Never read.")),
        ];
        let mut requests = Vec::new();
        for (index, reply) in replies.into_iter().enumerate() {
            let (mut socket, _) = listener.accept().unwrap();
            requests.push(read_request(&mut socket));
            if index == 2 {
                arrived.send(()).unwrap();
                released.recv().unwrap();
            }
            let _ = socket.write_all(reply.as_bytes());
        }
        requests
    });
    std::fs::write(
        dir.join("plugins.yml"),
        format!(
            "- name: server-auth\n  config:\n    karakaId: local\n    signingKeyId: karaka-1\n    signingKeyCredential: KARAKA_SIGNING_KEY\n    applications:\n      - {{ id: app, chatCredential: APP_CHAT, toolCredential: APP_TOOLS }}\n\
             - id: browser-auth\n  config:\n    applicationId: app\n    issuer: https://app.example\n    audience: karaka\n    maxTokenAgeSeconds: 1800\n    keys:\n      - id: browser-1\n        algorithm: ES256\n        publicKey: |\n{}\
             - id: application-http\n  config:\n    path: /v1\n    handleQuestions: false\n    browserPath: /karaka/browser\n    browserAgentIds: [main]\n    browserMethods: [applicationHistory, applicationFollow, applicationCancel]\n    browserOrigins: [https://app.example]\n\
             - id: delegated-access\n  config:\n    applicationId: app\n    admissionUrl: http://{admission_address}/api/agent/admission\n    origins: [https://app.example]\n    chatAgentId: main\n",
            indent(&browser_pem, 10),
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("presets.yml"),
        "- id: main\n  name: Main agent\n  plugins:\n    - name: tool-ask-user\n",
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in VARIABLES {
        command.env_remove(name);
    }
    let nowhere = std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
    for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
        command.env(name, nowhere.join(name));
    }
    command
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{address}"))
        .env("KARAKA_PORT", "0")
        .env("KARAKA_PLUGINS", dir.join("plugins.yml"))
        .env("KARAKA_PRESETS", dir.join("presets.yml"))
        .env("KARAKA_SESSIONS", dir.join("sessions"))
        .env("KARAKA_SIGNING_KEY", karaka_private.replace('\n', "\\n"));
    let mut child = spawn_running(&mut command);
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let origin = line
        .trim()
        .strip_prefix("karaka: listening on http://")
        .unwrap_or_else(|| panic!("{line:?}"))
        .to_owned();
    let token = browser_token(&browser, "chat-1");
    let open = |body: Value| -> TcpStream {
        let body = body.to_string();
        let mut socket = TcpStream::connect(&origin).unwrap();
        socket
            .write_all(
                format!(
                    "POST /karaka/browser/chat HTTP/1.1\r\nHost: x\r\nOrigin: https://app.example\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
        socket
    };
    let whole = |mut socket: TcpStream| -> String {
        let mut answer = String::new();
        socket.read_to_string(&mut answer).unwrap();
        answer
    };
    let frames = |body: Value| ndjson_frames(&whole(open(body)));
    let last_seq = |frames: &[Value]| {
        frames
            .iter()
            .filter_map(|frame| frame["event"]["seq"].as_i64())
            .max()
            .unwrap_or(-1)
    };

    // The prompt's turn asks a question: the stream pauses on it.
    let asked = frames(
        serde_json::json!({ "op": "prompt", "chatId": "chat-1", "after": -1, "requestId": "r1",
        "content": [{ "type": "text", "text": "set up the project" }] }),
    );
    assert_eq!(
        asked[0],
        serde_json::json!({ "type": "ack", "duplicate": false })
    );
    let n = asked.len();
    assert_eq!(
        asked[n - 1],
        serde_json::json!({ "type": "end", "reason": "pause" }),
        "{asked:?}"
    );
    let interaction = &asked[n - 2];
    assert_eq!(interaction["type"], "interaction", "{asked:?}");
    assert_eq!(interaction["event"], "user-questions/request");
    assert_eq!(interaction["request"]["agent"]["id"], "chat-1");
    assert_eq!(interaction["request"]["questions"][0]["id"], "pkg");
    let event_id = interaction["eventId"].as_str().unwrap().to_owned();
    let seen = last_seq(&asked);
    // Attach from there: the same interaction, again.
    let attached = frames(serde_json::json!({ "op": "attach", "chatId": "chat-1", "after": seen }));
    assert_eq!(
        attached,
        [
            serde_json::json!({ "type": "ack", "duplicate": false }),
            interaction.clone(),
            serde_json::json!({ "type": "end", "reason": "pause" })
        ]
    );
    // A stale id, and an outcome a question doesn't take.
    let answer = |id: &str, outcome: Value| serde_json::json!({ "op": "answer", "chatId": "chat-1", "after": seen, "eventId": id, "outcome": outcome });
    let stale = whole(open(answer("nope", serde_json::json!({ "answers": [] }))));
    assert!(stale.starts_with("HTTP/1.1 409 "), "{stale}");
    assert!(
        stale.contains("This request is no longer waiting for an answer."),
        "{stale}"
    );
    let invalid = whole(open(answer(&event_id, serde_json::json!("allowed-once"))));
    assert!(invalid.starts_with("HTTP/1.1 400 "), "{invalid}");
    assert!(invalid.contains("Invalid answer."), "{invalid}");
    // The answer settles it; the stream runs to the turn's end.
    let answered = frames(answer(
        &event_id,
        serde_json::json!({ "answers": [{ "id": "pkg", "selected": ["npm"] }] }),
    ));
    assert_eq!(
        answered[0],
        serde_json::json!({ "type": "ack", "duplicate": false })
    );
    assert_eq!(
        answered.last().unwrap(),
        &serde_json::json!({ "type": "end", "reason": "turn" }),
        "{answered:?}"
    );
    assert!(
        answered
            .iter()
            .any(|frame| frame["event"]["type"] == "assistant/message"),
        "{answered:?}"
    );
    let seen = last_seq(&answered);

    // A second prompt's turn waits on the model; cancel stops it.
    let running = open(
        serde_json::json!({ "op": "prompt", "chatId": "chat-1", "after": seen, "requestId": "r2",
        "content": [{ "type": "text", "text": "and now this" }] }),
    );
    arrival.recv().unwrap();
    let cancelled =
        frames(serde_json::json!({ "op": "cancel", "chatId": "chat-1", "after": seen }));
    release.send(()).unwrap();
    assert_eq!(
        cancelled[0],
        serde_json::json!({ "type": "ack", "duplicate": false })
    );
    assert_eq!(
        cancelled.last().unwrap(),
        &serde_json::json!({ "type": "end", "reason": "turn" }),
        "{cancelled:?}"
    );
    let ended = cancelled
        .iter()
        .rev()
        .find(|frame| frame["event"]["type"] == "turn/end")
        .unwrap();
    assert_eq!(
        ended["event"]["data"]["reason"],
        serde_json::json!({ "kind": "aborted", "reason": { "kind": "user" } }),
        "{ended}"
    );
    let running = ndjson_frames(&whole(running));
    assert_eq!(
        running.last().unwrap(),
        &serde_json::json!({ "type": "end", "reason": "turn" }),
        "{running:?}"
    );
    // Cancel on an idle chat ends at once.
    let idle = frames(
        serde_json::json!({ "op": "cancel", "chatId": "chat-1", "after": last_seq(&cancelled) }),
    );
    assert_eq!(
        idle,
        [
            serde_json::json!({ "type": "ack", "duplicate": false }),
            serde_json::json!({ "type": "end", "reason": "idle" })
        ]
    );

    let sent = model.join().unwrap();
    assert!(
        self::body(&sent[1]).contains("npm"),
        "{}",
        self::body(&sent[1])
    );
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = child.wait().unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert!(status.success(), "{rest}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The ids of the sessions stored under `root`, in no order.
fn stored_ids(root: &Path) -> Vec<String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let persistence = JsonlPersistence::new(JsonlConfig::new(root)).unwrap();
            persistence
                .list()
                .await
                .unwrap()
                .into_iter()
                .map(|snapshot| snapshot.header.id.as_str().to_owned())
                .collect()
        })
}

/// Stores a session `header` with `events` under `root`, as another run
/// would have.
fn store_session(root: &Path, header: karaka_session::SessionHeader, events: Value) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let persistence = JsonlPersistence::new(JsonlConfig::new(root)).unwrap();
            let handle = persistence
                .create(header, karaka_session_persistence::CreateOptions::default())
                .await
                .unwrap();
            handle
                .append(serde_json::from_value(events).unwrap())
                .await
                .unwrap();
            handle.flush().await.unwrap();
            handle.close().await.unwrap();
        });
}

// With a store, each `ask` is stored as a run of its own under a fresh
// `session-<uuid>`, recording where it ran, and prints only the answer, as
// dsh's headless runner does without `--json`. `--session-id` carries a
// stored run on, from the same directory.
#[test]
fn ask_stores_each_run_and_a_session_id_carries_one_on() {
    let root = scratch("ask-store");
    let work = scratch("ask-work");
    let settings = |address: SocketAddr| {
        vec![
            ("ANTHROPIC_API_KEY", "test-key".to_owned()),
            ("ANTHROPIC_BASE_URL", format!("http://{address}")),
            ("KARAKA_SESSIONS", root.display().to_string()),
        ]
    };
    let (address, server) = serve(vec![streamed(&anthropic_text("Noted: teal."))]);
    let output = run_in(
        Some(&work),
        &["ask", "my colour is teal"],
        &settings(address),
        "",
    );
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    // The id isn't printed: dsh reports it only in `--json`'s `session`
    // event.
    assert_eq!(stderr, "stop: finished · in 40 · out 8 tokens\n");
    assert_eq!(text(&output.stdout), "Noted: teal.\n");
    server.join().unwrap();
    let (address, server) = serve(vec![streamed(&anthropic_text("Fine."))]);
    let output = run_in(Some(&work), &["ask", "another"], &settings(address), "");
    assert!(output.status.success(), "{}", text(&output.stderr));
    server.join().unwrap();
    let ids = stored_ids(&root);
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(
        ids.iter()
            .all(|id| id.starts_with("session-") && id.len() == 44),
        "{ids:?}"
    );
    assert_ne!(ids[0], ids[1]);
    check_stored_streams(&root);

    // The first run, found by its question, carries on.
    let teal = ids
        .iter()
        .find(|id| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let persistence =
                        JsonlPersistence::new(JsonlConfig::new(root.as_path())).unwrap();
                    let handle = persistence
                        .open(
                            &karaka_session::SessionId::new(id.as_str()),
                            SessionAccess::Read,
                        )
                        .await
                        .unwrap();
                    let events = handle.read(0, None).await.unwrap();
                    handle.close().await.unwrap();
                    serde_json::to_string(&events).unwrap().contains("teal")
                })
        })
        .unwrap()
        .clone();
    let (address, server) = serve(vec![streamed(&anthropic_text("Teal."))]);
    let output = run_in(
        Some(&work),
        &["ask", "--session-id", &teal, "what is my colour?"],
        &settings(address),
        "",
    );
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(text(&output.stdout), "Teal.\n");
    let sent = server.join().unwrap();
    assert!(
        body(&sent[0]).contains("my colour is teal"),
        "{}",
        body(&sent[0])
    );
    assert!(body(&sent[0]).contains("Noted: teal."));
    assert_eq!(stored_ids(&root).len(), 2);
    check_stored_streams(&root);

    // From another directory, it is refused before the model is asked.
    let elsewhere = scratch("ask-elsewhere");
    let unreachable: SocketAddr = "127.0.0.1:1".parse().unwrap();
    let output = run_in(
        Some(&elsewhere),
        &["ask", "--session-id", &teal, "hi"],
        &settings(unreachable),
        "",
    );
    assert!(!output.status.success());
    assert_eq!(
        text(&output.stderr),
        format!(
            "karaka: session \"{teal}\" was recorded in \"{}\", not \"{}\"\n",
            work.display(),
            elsewhere.display()
        )
    );
    for dir in [root, work, elsewhere] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The events of the session `id` stored under `root`, as v4 JSON.
fn stored_events(root: &Path, id: &str) -> Vec<Value> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let persistence = JsonlPersistence::new(JsonlConfig::new(root)).unwrap();
            let handle = persistence
                .open(&karaka_session::SessionId::new(id), SessionAccess::Read)
                .await
                .unwrap();
            let events = handle.read(0, None).await.unwrap();
            handle.close().await.unwrap();
            events
                .iter()
                .map(|entry| serde_json::to_value(entry).unwrap())
                .collect()
        })
}

// A stored DeepSeek run records the route's window in `request/context`,
// and its default output limit in `request/header`, marked as the route's,
// as dsh's loop logs a prepared call (`agent.ts:616-684`); the limit goes
// out with the request.
#[test]
fn a_stored_deepseek_ask_records_the_routes_window_and_default_limit() {
    let root = scratch("ask-capacity");
    let (address, server) = serve_once(streamed(DEEPSEEK_HELLO));
    let output = karaka(
        &["ask", "say", "hello"],
        &[
            ("KARAKA_PROVIDER", "deepseek".into()),
            ("DEEPSEEK_API_KEY", "test-key".into()),
            ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
            ("KARAKA_SESSIONS", root.display().to_string()),
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    let sent = server.join().expect("the server ran");
    let (_, sent_body) = sent.split_once("\r\n\r\n").expect("headers, then a body");
    let sent_body: Value = serde_json::from_str(sent_body).expect("the body is JSON");
    assert_eq!(sent_body["max_tokens"], 256_000);

    let ids = stored_ids(&root);
    assert_eq!(ids.len(), 1, "{ids:?}");
    let events = stored_events(&root, &ids[0]);
    let of_type = |kind: &str| -> Vec<&Value> {
        events
            .iter()
            .filter(|event| event["type"] == kind)
            .collect()
    };
    let contexts = of_type("request/context");
    assert_eq!(contexts.len(), 1);
    assert_eq!(
        contexts[0]["data"],
        json!({
            "provider": "deepseek",
            "model": "deepseek-flash",
            "contextWindow": 1_000_000,
            "systemPromptUpdate": "in-history",
        })
    );
    let headers = of_type("request/header");
    assert_eq!(headers.len(), 1);
    assert_eq!(headers[0]["data"]["header"]["config"]["maxTokens"], 256_000);
    assert_eq!(
        headers[0]["data"]["header"]["adapterDefaults"],
        json!({ "maxTokens": true })
    );
    let _ = std::fs::remove_dir_all(&root);
}

// The `compaction-basic` row configures dsh's compaction, mounted for
// every command: with a threshold the first run's history crosses, the
// next run compacts it before its step, summarizing with the conversation's
// model, and says so on stderr.
#[test]
fn a_compaction_row_compacts_a_stored_runs_history() {
    let root = scratch("ask-compaction");
    let work = scratch("ask-compaction-work");
    let rows = root.join("plugins.yml");
    std::fs::write(
        &rows,
        "- name: compaction-basic\n  config: { thresholdRatio: 0.001, retainTokens: 10, compactionRetries: 0 }\n",
    )
    .unwrap();
    let settings = |address: SocketAddr| {
        vec![
            ("KARAKA_PROVIDER", "deepseek".to_owned()),
            ("DEEPSEEK_API_KEY", "test-key".to_owned()),
            ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
            (
                "KARAKA_SESSIONS",
                root.join("sessions").display().to_string(),
            ),
            ("KARAKA_PLUGINS", rows.display().to_string()),
        ]
    };
    // The first run: nothing routed yet, so nothing to compact.
    let (address, server) = serve(vec![streamed(DEEPSEEK_HELLO)]);
    let question = format!(
        "remember that my locker code is 4719. {}",
        "Some background to keep. ".repeat(40)
    );
    let output = run_in(Some(&work), &["ask", &question], &settings(address), "");
    assert!(output.status.success(), "{}", text(&output.stderr));
    server.join().unwrap();
    let ids = stored_ids(&root.join("sessions"));
    assert_eq!(ids.len(), 1);

    // The second: a summary call, then the step's own.
    let (address, server) = serve(vec![streamed(DEEPSEEK_HELLO), streamed(DEEPSEEK_HELLO)]);
    let output = run_in(
        Some(&work),
        &["ask", "--session-id", &ids[0], "what is my locker code?"],
        &settings(address),
        "",
    );
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("karaka: compaction (step pressure): shadowed "),
        "{stderr}"
    );
    let sent = server.join().unwrap();
    assert!(
        body(&sent[0]).contains("acting as a compaction engine"),
        "{}",
        body(&sent[0])
    );
    assert!(body(&sent[0]).contains("my locker code is 4719"));
    assert!(
        body(&sent[1]).contains("compacted-summary"),
        "{}",
        body(&sent[1])
    );

    let events = stored_events(&root.join("sessions"), &ids[0]);
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| event["type"].as_str())
        .filter(|kind| kind.starts_with("compaction/"))
        .collect();
    assert_eq!(
        kinds,
        ["compaction/start", "compaction/summary", "compaction/end"]
    );
    let checkpoint = events
        .iter()
        .find(|event| {
            event["type"] == "user/message"
                && event["data"]["source"]["kind"] == "compact-checkpoint"
        })
        .expect("the checkpoint");
    assert_eq!(checkpoint["surfaceOp"]["op"], "replace");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&work);
}

/// `dsh_session_log`, the last field of a DeepSeek request body.
fn session_log_of(request: &str) -> Option<Value> {
    let body: Value = serde_json::from_str(body(request)).unwrap();
    body.get("dsh_session_log").cloned()
}

// A stored DeepSeek run uploads its log with each request and records
// each accepted delivery in the log; a run carried on with `--session-id`
// sends only what followed the last watermark, as dsh's
// `session-log-deepseek` does after a restart. An `enabled: false` row, as
// Karaka's TypeScript profile writes it, sends none.
#[test]
fn a_resumed_deepseek_run_uploads_only_what_followed_its_watermark() {
    let root = scratch("ask-session-log");
    let work = scratch("ask-session-log-work");
    let settings = |address: SocketAddr, rows: Option<&Path>| {
        let mut env = vec![
            ("KARAKA_PROVIDER", "deepseek".to_owned()),
            ("DEEPSEEK_API_KEY", "test-key".to_owned()),
            ("DEEPSEEK_BASE_URL", format!("http://{address}/anthropic")),
            (
                "KARAKA_SESSIONS",
                root.join("sessions").display().to_string(),
            ),
        ];
        if let Some(rows) = rows {
            env.push(("KARAKA_PLUGINS", rows.display().to_string()));
        }
        env
    };
    let (address, server) = serve(vec![streamed(DEEPSEEK_HELLO)]);
    let output = run_in(Some(&work), &["ask", "first"], &settings(address, None), "");
    assert!(output.status.success(), "{}", text(&output.stderr));
    let first = session_log_of(&server.join().unwrap()[0]).expect("the log goes up");
    assert_eq!(first["afterSeq"], -1);
    let ids = stored_ids(&root.join("sessions"));
    let events = stored_events(&root.join("sessions"), &ids[0]);
    let watermarks: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "session-log-deepseek/delivery-accepted")
        .collect();
    assert_eq!(watermarks.len(), 1);
    assert_eq!(watermarks[0]["data"]["throughSeq"], first["throughSeq"]);
    assert_eq!(watermarks[0]["data"]["sessionId"], ids[0].as_str());
    assert_eq!(watermarks[0]["data"]["sessionFormatVersion"], 4);

    let (address, server) = serve(vec![streamed(DEEPSEEK_HELLO)]);
    let output = run_in(
        Some(&work),
        &["ask", "--session-id", &ids[0], "second"],
        &settings(address, None),
        "",
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    let second = session_log_of(&server.join().unwrap()[0]).expect("the log goes up");
    assert_eq!(second["afterSeq"], first["throughSeq"]);
    let after = first["throughSeq"].as_u64().unwrap();
    assert_eq!(second["events"][0]["seq"], after + 1);
    assert_eq!(
        second["events"][0]["type"],
        "session-log-deepseek/delivery-accepted"
    );

    // Off, as Karaka's TypeScript profile has it.
    let rows = root.join("plugins.yml");
    std::fs::write(
        &rows,
        "- id: session-log-deepseek\n  name: '@deepseek-ai/dsh-session-log-deepseek'\n  config: { enabled: false }\n",
    )
    .unwrap();
    let (address, server) = serve(vec![streamed(DEEPSEEK_HELLO)]);
    let output = run_in(
        Some(&work),
        &["ask", "third"],
        &settings(address, Some(&rows)),
        "",
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(session_log_of(&server.join().unwrap()[0]), None);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&work);
}

// dsh headless's other refusals, each before the model is asked.
#[test]
fn a_session_id_ask_cannot_adopt_is_refused_with_dshs_words() {
    let root = scratch("ask-refusals");
    let work = scratch("ask-refusals-work");
    let cwd = work.display().to_string();
    let env = vec![
        ("ANTHROPIC_API_KEY", "test-key".to_owned()),
        ("ANTHROPIC_BASE_URL", "http://127.0.0.1:1".to_owned()),
        ("KARAKA_SESSIONS", root.display().to_string()),
    ];
    let header = |id: &str| {
        let mut header = karaka_session::SessionHeader::new(karaka_session::SessionId::new(id), 1);
        header.cwd = Some(cwd.clone());
        header
    };
    let mut fork = header("fork");
    fork.parent_session = Some(karaka_session::SessionId::new("parent"));
    store_session(&root, fork, serde_json::json!([]));
    let mut nowhere = header("nowhere");
    nowhere.cwd = None;
    store_session(&root, nowhere, serde_json::json!([]));
    let mut coached = header("coached");
    coached.agent_preset = Some("coach".into());
    store_session(&root, coached, serde_json::json!([]));
    store_session(
        &root,
        header("malformed"),
        serde_json::json!([{ "type": "agent-preset/selected", "seq": 0, "time": 1, "data": {} }]),
    );
    for (id, message) in [
        ("nope", "session \"nope\" does not exist; omit --session-id to start a new Session".to_owned()),
        ("fork", "session \"fork\" is a subagent or forked session and cannot be driven directly".to_owned()),
        ("nowhere", "session \"nowhere\" recorded no working directory, so it cannot be adopted".to_owned()),
        ("coached", "session \"coached\" runs under agent preset \"coach\", which the one-shot runner does not compose".to_owned()),
        ("malformed", "session \"malformed\" records a malformed agent-preset/selected event and cannot be adopted".to_owned()),
    ] {
        let output = run_in(Some(&work), &["ask", "--session-id", id, "hi"], &env, "");
        assert!(!output.status.success(), "{id}");
        assert_eq!(text(&output.stderr), format!("karaka: {message}\n"), "{id}");
    }
    // Without a store, there is nothing to adopt.
    let output = run_in(
        Some(&work),
        &["ask", "--session-id", "fork", "hi"],
        &env[..2],
        "",
    );
    assert_eq!(
        text(&output.stderr),
        "karaka: ask --session-id requires a session store (KARAKA_SESSIONS or a session-postgres row); the Session would not survive this process\n"
    );
    // A blank id, and one given to chat, are usage errors.
    let output = run(&["ask", "--session-id", "  ", "hi"], &env, "");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        text(&output.stderr)
            .starts_with("karaka: --session-id requires a non-empty session id\nUsage:")
    );
    let output = run(&["chat", "--session-id", "x"], &env, "");
    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).starts_with(
        "karaka: --session-id is for ask; chat names its session with KARAKA_SESSION\nUsage:"
    ));
    for dir in [root, work] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

// With an application-run-policy row, a chat its application owns posts
// each answer's usage to the usage endpoint, with a fresh `usage` service
// token signed with server-auth's key, as the turn is stored; accounting
// and identity only, never what was said.
#[test]
fn a_run_policy_posts_an_owned_chats_usage() {
    let (usage_address, usage) = serve(vec![http_response("200 OK", &[], "")]);
    let dir = scratch("run-policy");
    let plugins = dir.join("plugins.yml");
    let row = |address: SocketAddr| {
        let usage_address = address;
        format!(
            "- name: server-auth\n  config:\n    karakaId: local\n    signingKeyId: karaka-1\n    signingKeyCredential: KARAKA_SIGNING_KEY\n    applications: []\n- id: application-run-policy\n  config:\n    applicationId: app\n    usageUrl: http://{usage_address}/api/agent/usage\n    maxSteps: 5\n    maxDurationMs: 60000\n    applicationTools: []\n    requestIdTools: []\n"
        )
    };
    // A fresh test key, its PEM on one line as an environment variable
    // holds it; the application's side checks the tokens with its public
    // half.
    let (private, public) = service_key();
    let app_side = karaka_server_auth::token::Verifier::new(
        karaka_server_auth::token::Party::Karaka("local".into()),
        karaka_server_auth::token::Party::App("app".into()),
        karaka_server_auth::token::Keys::new([("karaka-1", public.as_str())]).unwrap(),
    );
    let check_token = |request: &str| {
        let token = request
            .split("\r\n")
            .find_map(|line| line.strip_prefix("authorization: Bearer "))
            .unwrap_or_else(|| panic!("{request}"));
        app_side
            .verify(token, karaka_server_auth::token::Purpose::Usage, unix_now())
            .unwrap_or_else(|refusal| panic!("{refusal}"));
    };
    std::fs::write(&plugins, row(usage_address)).unwrap();
    let (address, server) = serve(vec![streamed(&anthropic_text("Counted."))]);
    let mut env = owned_by("app");
    env.extend([
        ("ANTHROPIC_API_KEY", "test-key".to_owned()),
        ("ANTHROPIC_BASE_URL", format!("http://{address}")),
        ("KARAKA_PLUGINS", plugins.display().to_string()),
        ("KARAKA_SIGNING_KEY", private.replace('\n', "\\n")),
    ]);
    let output = karaka(&["chat"], &env, "a private thought\n");
    let stderr = text(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(text(&output.stdout), "Counted.\n");
    server.join().unwrap();
    let posted = usage.join().unwrap();
    assert_eq!(posted.len(), 1);
    let request = posted[0].to_ascii_lowercase();
    assert!(
        request.starts_with("post /api/agent/usage http/1.1\r\n"),
        "{request}"
    );
    check_token(&posted[0]);
    assert!(
        request.contains("\r\ncontent-type: application/json\r\n"),
        "{request}"
    );
    let record: Value = serde_json::from_str(body(&posted[0])).unwrap();
    let keys: Vec<&str> = record
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "applicationId",
            "tenantId",
            "userId",
            "chatId",
            "eventSequence",
            "sourceKind",
            "turn",
            "step",
            "usage"
        ]
    );
    assert_eq!(record["applicationId"], "app");
    assert_eq!(record["tenantId"], "tenant");
    assert_eq!(record["userId"], "user");
    assert_eq!(record["chatId"], "chat");
    assert_eq!(record["sourceKind"], "assistant");
    assert_eq!(record["usage"]["inputTokens"], 40);
    assert!(!posted[0].contains("private thought") && !posted[0].contains("Counted"));

    // `ask` flushes its session before it exits, as dsh's runner does, so
    // its usage is delivered first, once.
    let (usage_address, usage) = serve(vec![http_response("200 OK", &[], "")]);
    std::fs::write(&plugins, row(usage_address)).unwrap();
    let (address, server) = serve(vec![streamed(&anthropic_text("Counted."))]);
    env[4].1 = format!("http://{address}");
    let output = karaka(&["ask", "a passing thought"], &env, "");
    assert!(output.status.success(), "{}", text(&output.stderr));
    server.join().unwrap();
    let posted = usage.join().unwrap();
    assert_eq!(posted.len(), 1);
    check_token(&posted[0]);
    let record: Value = serde_json::from_str(body(&posted[0])).unwrap();
    assert_eq!(record["chatId"], "ask");

    // The old stand-in key is refused, pointing at the new ones.
    std::fs::write(
        &plugins,
        format!("{}    usageCredential: APP_USAGE\n", row(usage_address)),
    )
    .unwrap();
    let output = karaka(&["ask", "hi"], &env, "");
    assert!(!output.status.success());
    assert!(
        text(&output.stderr)
            .contains("\"usageCredential\" is gone: service tokens replaced the fixed bearer."),
        "{}",
        text(&output.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Sends one request to `origin` and reads the status line and headers,
/// and as much of the body as arrives in `wait`.
fn request_once(origin: &str, request: &str, wait: std::time::Duration) -> String {
    let mut socket = TcpStream::connect(origin).unwrap();
    socket.set_read_timeout(Some(wait)).unwrap();
    socket.write_all(request.as_bytes()).unwrap();
    let mut got = Vec::new();
    let mut buffer = [0u8; 4096];
    while let Ok(n) = socket.read(&mut buffer) {
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buffer[..n]);
    }
    String::from_utf8_lossy(&got).into_owned()
}

// `serve` with an assessment-events row mounts its two routes: the worker's
// behind an `assessment-work` service token from the application's key in
// server-auth, refused while no doorbell listens, and the browsers' behind
// an origin and an events credential.
#[test]
fn serve_mounts_the_assessment_routes() {
    use std::io::BufRead;

    let (key, pem) = browser_key();
    let dir = scratch("assessment");
    let plugins = dir.join("plugins.yml");
    // The worker's fresh test key; its public half inline in the row.
    let (worker_private, worker_public) = service_key();
    let indented: String = worker_public
        .lines()
        .map(|line| format!("              {line}\n"))
        .collect();
    std::fs::write(
        &plugins,
        format!(
            "- name: server-auth\n  config:\n    karakaId: local\n    applications:\n      - id: app\n        publicKeys:\n          - kid: worker-1\n            publicKey: |\n{indented}- id: assessment-events\n  config:\n    applicationId: app\n    tenantId: tenant\n    issuer: https://app.example\n    audience: karaka\n    keyId: browser-1\n    origins: [https://app.example]\n"
        ),
    )
    .unwrap();
    let worker = karaka_server_auth::token::Signer::new(
        "worker-1",
        karaka_jws::SigningKey::from_pkcs8_pem(&worker_private).unwrap(),
    );
    let worker_token = |purpose| {
        worker
            .sign(
                &karaka_server_auth::token::Party::App("app".into()),
                &karaka_server_auth::token::Party::Karaka("local".into()),
                purpose,
                None,
                unix_now(),
            )
            .unwrap()
    };
    let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
    command
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in VARIABLES {
        command.env_remove(name);
    }
    let nowhere = std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
    for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
        command.env(name, nowhere.join(name));
    }
    command
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:1")
        .env("KARAKA_PORT", "0")
        .env("KARAKA_PLUGINS", &plugins)
        .env("KARAKA_BROWSER_PUBLIC_KEY", pem.replace('\n', "\\n"));
    let mut child = spawn_running(&mut command);
    let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    let origin = line
        .trim()
        .strip_prefix("karaka: listening on http://")
        .unwrap_or_else(|| panic!("{line:?}"))
        .to_owned();
    let get = |path: &str, headers: &str| {
        request_once(
            &origin,
            &format!("GET {path} HTTP/1.1\r\nHost: x\r\n{headers}Connection: close\r\n\r\n"),
            std::time::Duration::from_millis(500),
        )
    };
    let work = get("/v1/assessment-work", "");
    assert!(work.starts_with("HTTP/1.1 401 "), "{work}");
    assert!(
        work.to_ascii_lowercase()
            .contains("cache-control: no-store"),
        "{work}"
    );
    assert!(
        work.ends_with("\r\n\r\n{\"error\":\"invalid_service_token\"}"),
        "{work}"
    );
    // Another purpose's token is refused the same way.
    let work = get(
        "/v1/assessment-work",
        &format!(
            "Authorization: Bearer {}\r\n",
            worker_token(karaka_server_auth::token::Purpose::DelegatedAccess)
        ),
    );
    assert!(work.starts_with("HTTP/1.1 401 "), "{work}");
    // No database: the doorbell never listens.
    let work = get(
        "/v1/assessment-work",
        &format!(
            "Authorization: Bearer {}\r\n",
            worker_token(karaka_server_auth::token::Purpose::AssessmentWork)
        ),
    );
    assert!(work.starts_with("HTTP/1.1 503 "), "{work}");
    let forbidden = get(
        "/karaka/browser/assessments",
        "Origin: https://evil.example\r\n",
    );
    assert!(forbidden.starts_with("HTTP/1.1 403 "), "{forbidden}");
    // The events credential: the chat credential's shape, its own audience.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = |audience: &str| {
        use karaka_browser_auth::encode_url;
        let claims = serde_json::json!({
            "applicationId": "app", "tenantId": "tenant", "userId": "player",
            "iss": "https://app.example", "aud": audience, "iat": now, "exp": now + 300,
        });
        let message = format!(
            "{}.{}",
            encode_url(
                serde_json::json!({ "alg": "ES256", "kid": "browser-1" })
                    .to_string()
                    .as_bytes()
            ),
            encode_url(claims.to_string().as_bytes())
        );
        let signature = key
            .sign(&ring::rand::SystemRandom::new(), message.as_bytes())
            .unwrap();
        format!("{message}.{}", encode_url(signature.as_ref()))
    };
    let chat_audience = get(
        "/karaka/browser/assessments",
        &format!(
            "Origin: https://app.example\r\nAuthorization: Bearer {}\r\n",
            token("karaka")
        ),
    );
    assert!(
        chat_audience.starts_with("HTTP/1.1 401 "),
        "{chat_audience}"
    );
    let stream = get(
        "/karaka/browser/assessments",
        &format!(
            "Origin: https://app.example\r\nAuthorization: Bearer {}\r\n",
            token("karaka:events")
        ),
    );
    assert!(stream.starts_with("HTTP/1.1 200 "), "{stream}");
    let lower = stream.to_ascii_lowercase();
    assert!(
        lower.contains("content-type: text/event-stream"),
        "{stream}"
    );
    assert!(lower.contains("x-accel-buffering: no"), "{stream}");
    assert!(
        lower.contains("access-control-allow-origin: https://app.example"),
        "{stream}"
    );
    assert!(stream.contains(": open\n\n"), "{stream}");

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    assert!(child.wait().unwrap().success());
    // Each refusal's code is logged, never sent.
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut rest).unwrap();
    assert!(
        rest.contains("karaka: Assessment worker's service token refused: SERVICE_TOKEN_MISSING\n"),
        "{rest}"
    );
    assert!(
        rest.contains(
            "karaka: Assessment worker's service token refused: SERVICE_TOKEN_AUDIENCE\n"
        ),
        "{rest}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A fresh P-256 key for service tokens: the PKCS #8 PEM, and the SPKI
/// PEM of its public half.
fn service_key() -> (String, String) {
    let der = karaka_jws::SigningKey::generate_pkcs8().unwrap();
    let public = karaka_jws::SigningKey::from_pkcs8_der(&der)
        .unwrap()
        .public_key_pem();
    (karaka_jws::pem("PRIVATE KEY", &der), public)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A database of a test's own, shared with karaka-session-postgres's tests.
#[path = "../../karaka-session-postgres/tests/common/db.rs"]
mod db;

/// Sessions kept in Postgres, with a `session-postgres` row, and the login
/// `provision-postgres` makes. They need `KARAKA_TEST_POSTGRES_URL`, a
/// throwaway server's admin URL; without it they say they were skipped.
mod postgres {
    use std::io::BufRead;
    use std::os::unix::fs::PermissionsExt;

    use karaka_session::{Entry, check_assistant_streams};

    use super::*;
    use db::{TestDb, TlsProxy, admin_url, server_address, with_address};

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Runtime::new().unwrap()
    }

    /// A plugins file of its own with `row`, in a directory removed when
    /// the [`Scratch`] drops.
    fn plugins_file(name: &str, row: &str) -> (Scratch, PathBuf) {
        let dir = scratch(name);
        let file = dir.join("plugins.yml");
        std::fs::write(&file, row).unwrap();
        (dir, file)
    }

    /// The stored events of session `id`, read as the administrator.
    fn stored_events(
        runtime: &tokio::runtime::Runtime,
        db: &TestDb,
        table: &str,
        id: &str,
    ) -> Vec<Entry> {
        runtime
            .block_on(db.texts(&format!(
                "select event::text from {table} where session_id = '{id}' order by seq"
            )))
            .into_iter()
            .map(|row| serde_json::from_str(row[0].as_deref().unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn a_chat_kept_in_postgres_carries_on_and_ask_stores_its_run() {
        let Some(url) = admin_url("a_chat_kept_in_postgres_carries_on_and_ask_stores_its_run")
        else {
            return;
        };
        let runtime = runtime();
        let db = runtime.block_on(TestDb::new(&url, "cli_chat"));
        let (_dir, plugins) = plugins_file(
            "pg-chat",
            &format!(
                "- id: session-persistence-postgres\n  config:\n    schema: {}\n    role: {}\n    ssl: false\n",
                db.schema, db.role
            ),
        );
        let settings = |address: SocketAddr| {
            vec![
                ("ANTHROPIC_API_KEY", "test-key".to_owned()),
                ("ANTHROPIC_BASE_URL", format!("http://{address}")),
                ("KARAKA_PLUGINS", plugins.display().to_string()),
                ("KARAKA_DATABASE_URL", db.url()),
                ("KARAKA_SESSION", "notes".to_owned()),
            ]
        };
        let sessions = db.table("sessions");
        let events = db.table("events");

        let (address, server) = serve(vec![streamed(&anthropic_text("Nice to meet you, Ada."))]);
        let output = run(&["chat"], &settings(address), "my name is Ada\n");
        let stderr = text(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(stderr, "");
        assert_eq!(text(&output.stdout), "Nice to meet you, Ada.\n");
        server.join().unwrap();
        let header = runtime.block_on(db.texts(&format!("select header::text from {sessions}")));
        assert_eq!(header.len(), 1);
        let header = header[0][0].clone().unwrap();
        assert!(
            header.starts_with(r#"{"version":4,"id":"notes","createdAt":"#),
            "{header}"
        );
        let first = stored_events(&runtime, &db, &events, "notes");
        check_assistant_streams(&first).unwrap();

        // A second chat carries the conversation on.
        let (address, server) = serve(vec![streamed(&anthropic_text("Your name is Ada."))]);
        let output = run(&["chat"], &settings(address), "what is my name?\n");
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert_eq!(text(&output.stdout), "Your name is Ada.\n");
        let sent = server.join().unwrap();
        assert!(
            body(&sent[0]).contains("my name is Ada"),
            "{}",
            body(&sent[0])
        );
        assert!(body(&sent[0]).contains("Nice to meet you, Ada."));
        let second = stored_events(&runtime, &db, &events, "notes");
        assert!(second.len() > first.len());
        assert_eq!(second[..first.len()], first[..]);
        check_assistant_streams(&second).unwrap();

        // `ask` stores its run under a fresh `session-<uuid>`, as dsh's
        // headless runner does.
        let (address, server) = serve(vec![streamed(&anthropic_text("Four."))]);
        let output = run(&["ask", "2 + 2?"], &settings(address), "");
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert_eq!(text(&output.stdout), "Four.\n");
        server.join().unwrap();
        let ids = runtime.block_on(db.texts(&format!("select id from {sessions} order by id")));
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert_eq!(ids[0][0].as_deref(), Some("notes"));
        assert!(
            ids[1][0].as_deref().unwrap().starts_with("session-"),
            "{ids:?}"
        );

        // The row and KARAKA_SESSIONS together are refused, by every command.
        let mut both = settings("127.0.0.1:1".parse().unwrap());
        both.push(("KARAKA_SESSIONS", scratch("pg-both").display().to_string()));
        for args in [&["chat"][..], &["ask", "hi"]] {
            let output = run(args, &both, "");
            assert!(!output.status.success());
            assert_eq!(
                text(&output.stderr),
                format!(
                    "karaka: KARAKA_PLUGINS ({}): plugin 1 (session-persistence-postgres): keeps the sessions in Postgres, so KARAKA_SESSIONS ({}) must not be set too\n",
                    plugins.display(),
                    both.last().unwrap().1
                )
            );
        }

        // A login that isn't the restricted one fails the start.
        let mut admin = settings("127.0.0.1:1".parse().unwrap());
        admin[3].1 = url.clone();
        let output = run(&["chat"], &admin, "");
        assert!(!output.status.success());
        assert_eq!(
            text(&output.stderr),
            "karaka: plugin \"session-persistence-postgres\" failed to start: Karaka requires its restricted database login, not application or administrator credentials.\n"
        );
    }

    /// Starts `karaka serve` with `env`, and reads its stderr until it
    /// says where it listens, keeping the lines before.
    fn start_serve(
        env: &[(&str, String)],
    ) -> (
        Running,
        std::io::BufReader<std::process::ChildStderr>,
        Vec<String>,
    ) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_karaka"));
        command
            .arg("serve")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in VARIABLES {
            command.env_remove(name);
        }
        let nowhere =
            std::env::temp_dir().join(format!("karaka-cli-no-skills-{}", std::process::id()));
        for name in ["DSH_HOME", "DSH_AGENTS_HOME", "DSH_BUNDLED_SKILL_DIR"] {
            command.env(name, nowhere.join(name));
        }
        for (name, value) in env {
            command.env(name, value);
        }
        let mut child = spawn_running(&mut command);
        let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            assert_ne!(
                stderr.read_line(&mut line).unwrap(),
                0,
                "serve ended: {lines:?}"
            );
            let listening = line.starts_with("karaka: listening on ");
            lines.push(line);
            if listening {
                return (child, stderr, lines);
            }
        }
    }

    fn sigterm(child: &std::process::Child) {
        let killed = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
    }

    #[test]
    fn a_second_serve_waits_for_the_store_and_takes_it_over() {
        let Some(url) = admin_url("a_second_serve_waits_for_the_store_and_takes_it_over") else {
            return;
        };
        let runtime = runtime();
        let db = runtime.block_on(TestDb::new(&url, "cli_serve"));
        let (_dir, plugins) = plugins_file(
            "pg-serve",
            &format!(
                "- name: session-postgres\n  config: {{ schema: {}, role: {}, ssl: false }}\n",
                db.schema, db.role
            ),
        );
        let env = vec![
            ("ANTHROPIC_API_KEY", "test-key".to_owned()),
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:1".to_owned()),
            ("KARAKA_PORT", "0".to_owned()),
            ("KARAKA_PLUGINS", plugins.display().to_string()),
            ("KARAKA_DATABASE_URL", db.url()),
        ];
        let (first, mut first_err, lines) = start_serve(&env);
        assert_eq!(lines.len(), 1, "{lines:?}");
        // The second starts and listens, and says it waits.
        let (second, mut second_err, mut lines) = start_serve(&env);
        while !lines.iter().any(|line| line.contains("waiting")) {
            let mut line = String::new();
            second_err.read_line(&mut line).unwrap();
            lines.push(line);
        }
        assert!(
            lines.contains(
                &"karaka: Another Karaka runtime owns the session store; waiting for it to stop.\n"
                    .to_owned()
            ),
            "{lines:?}"
        );
        sigterm(&first);
        let mut rest = String::new();
        first_err.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "karaka: stopped\n");
        let mut line = String::new();
        second_err.read_line(&mut line).unwrap();
        assert_eq!(line, "karaka: Karaka took over the session store.\n");
        sigterm(&second);
        let mut rest = String::new();
        second_err.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "karaka: stopped\n");
        let mut first = first;
        let mut second = second;
        assert!(first.wait().unwrap().success());
        assert!(second.wait().unwrap().success());
    }

    /// Drops what `provision-postgres` made in the server's `public`
    /// schema, however the test ends.
    struct Provisioned {
        url: String,
    }

    impl Provisioned {
        const CLEANUP: &str = "select pg_terminate_backend(pid) from pg_stat_activity where usename = 'karaka_runtime';\n\
             drop table if exists public.karaka_events;\n\
             drop table if exists public.karaka_sessions;\n\
             do $$ begin if exists (select 1 from pg_roles where rolname = 'karaka_runtime') then \
             revoke all on schema public from karaka_runtime; drop role karaka_runtime; end if; end $$;";
    }

    impl Drop for Provisioned {
        fn drop(&mut self) {
            let url = self.url.clone();
            let _ = std::thread::spawn(move || {
                runtime().block_on(async {
                    let _ = db::admin(&url).await.batch_execute(Self::CLEANUP).await;
                })
            })
            .join();
        }
    }

    #[test]
    fn provision_postgres_makes_the_login_a_chat_then_signs_in_as() {
        let Some(url) = admin_url("provision_postgres_makes_the_login_a_chat_then_signs_in_as")
        else {
            return;
        };
        let runtime = runtime();
        let Some(proxy) = runtime.block_on(TlsProxy::start(server_address(&url))) else {
            eprintln!(
                "skipped provision_postgres_makes_the_login_a_chat_then_signs_in_as: no openssl"
            );
            return;
        };
        // The production names, in `public`: this is the one test that
        // uses them, and it drops them again.
        let admin = runtime.block_on(db::admin(&url));
        runtime
            .block_on(admin.batch_execute(Provisioned::CLEANUP))
            .unwrap();
        let _cleanup = Provisioned { url: url.clone() };
        let tables = include_str!("../../karaka-session-postgres/tests/fixtures/tables.sql")
            .replace("{schema}", "public")
            .replace("{prefix}", "karaka")
            .replace("{role}", "karaka_runtime");
        runtime.block_on(admin.batch_execute(&tables)).unwrap();

        let dir = scratch("pg-provision");
        let destination = dir.join("karaka.env");
        let ca_file = proxy.dir.join("ca.pem");
        let owner = with_address(&url, proxy.address);
        let env = vec![
            ("DATABASE_URL", owner.clone()),
            ("KARAKA_DATABASE_SSL_CA_FILE", ca_file.display().to_string()),
        ];
        let path = destination.display().to_string();

        let output = run(&["provision-postgres"], &[], "");
        assert!(!output.status.success());
        assert_eq!(
            text(&output.stderr),
            "karaka: Supply DATABASE_URL and a new output .env path.\n"
        );

        let output = run(&["provision-postgres", &path], &env, "");
        let stderr = text(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(stderr, "");
        assert_eq!(
            text(&output.stdout),
            format!("Created the restricted Karaka login. Credentials saved to {path}.\n")
        );
        let written = std::fs::read_to_string(&destination).unwrap();
        let mode = std::fs::metadata(&destination)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let login = written
            .strip_prefix("KARAKA_DATABASE_URL=")
            .and_then(|line| line.strip_suffix('\n'))
            .unwrap_or_else(|| panic!("{written:?}"));
        let password = login
            .strip_prefix("postgres://karaka_runtime:")
            .and_then(|rest| rest.split_once('@'))
            .map(|(password, _)| password.to_owned())
            .unwrap_or_else(|| panic!("{login:?}"));
        assert_eq!(password.len(), 64);
        assert!(password.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(
            login,
            with_address(
                &db::with_login(&url, "karaka_runtime", &password),
                proxy.address
            )
        );
        // Only the file holds the password.
        assert!(!text(&output.stdout).contains(&password));
        let role = runtime.block_on(admin.query(
            "select rolinherit, rolsuper, rolcreatedb, rolcreaterole, rolreplication, rolbypassrls, \
             rolconnlimit, has_table_privilege('karaka_runtime', 'public.karaka_sessions', 'UPDATE'), \
             has_column_privilege('karaka_runtime', 'public.karaka_sessions', 'next_seq', 'UPDATE'), \
             has_table_privilege('karaka_runtime', 'public.karaka_events', 'DELETE') \
             from pg_roles where rolname = 'karaka_runtime'",
            &[],
        ))
        .unwrap();
        let flags: Vec<bool> = (0..6).map(|i| role[0].get(i)).collect();
        assert_eq!(flags, [false; 6]);
        assert_eq!(role[0].get::<_, i32>(6), 6);
        assert!(!role[0].get::<_, bool>(7));
        assert!(role[0].get::<_, bool>(8));
        assert!(!role[0].get::<_, bool>(9));

        // A chat signs in as it, with the plugin's defaults, over verified
        // TLS with the CA from its variable.
        let (_dir, plugins) =
            plugins_file("pg-provisioned", "- id: session-persistence-postgres\n");
        let (address, server) = serve(vec![streamed(&anthropic_text("Stored."))]);
        let output = run(
            &["chat"],
            &[
                ("ANTHROPIC_API_KEY", "test-key".to_owned()),
                ("ANTHROPIC_BASE_URL", format!("http://{address}")),
                ("KARAKA_PLUGINS", plugins.display().to_string()),
                ("KARAKA_DATABASE_URL", login.to_owned()),
                ("KARAKA_DATABASE_SSL_CA", proxy.ca.replace('\n', "\\n")),
            ],
            "remember this\n",
        );
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert_eq!(text(&output.stdout), "Stored.\n");
        server.join().unwrap();
        let stored = runtime
            .block_on(admin.query(
                "select count(*) from public.karaka_events where session_id = 'chat'",
                &[],
            ))
            .unwrap();
        assert!(stored[0].get::<_, i64>(0) > 0);

        // A second run changes nothing, and writes no file.
        let again = dir.join("again.env");
        let output = run(
            &["provision-postgres", &again.display().to_string()],
            &env,
            "",
        );
        assert!(!output.status.success());
        assert_eq!(text(&output.stdout), "");
        assert_eq!(
            text(&output.stderr),
            "Karaka login provisioning did not finish. Any generated credential file was retained. Check the role before retrying.\n\
             The Karaka login already exists; this command does not rotate credentials.\n"
        );
        assert!(!again.exists());
        // A database error says only its code.
        runtime
            .block_on(admin.batch_execute(Provisioned::CLEANUP))
            .unwrap();
        let output = run(
            &["provision-postgres", &again.display().to_string()],
            &env,
            "",
        );
        assert!(!output.status.success());
        assert_eq!(
            text(&output.stderr),
            "Karaka login provisioning did not finish. Any generated credential file was retained. Check the role before retrying.\n\
             Database error code: 42P01\n"
        );
        // The file was written before the grants failed, and kept.
        assert!(again.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

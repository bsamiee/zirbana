use core::net::SocketAddr;
use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;

use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use zirbana_state::StateKey;

use super::mcp::Client;
use super::{Answer, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const MARK: &str = "hunter2";

const PROBE: [&str; 8] = ["--name", "cart", "--location", "office", "--namespace", "tools", "--environment", "production"];

const REQUESTS: [(&str, &[&str]); 28] = [
    ("apply", &["apply", "production"]),
    ("backup create", &["backup", "create", "production"]),
    ("backup list", &["backup", "list", "production"]),
    ("backup test", &["backup", "test", "production", "main", "web_db"]),
    ("config", &["config"]),
    ("connect", &["connect", "machine:web", "production"]),
    ("cost", &["cost", "production"]),
    ("daemon restart", &["daemon", "restart", "daemon:sync", "production"]),
    ("daemon status", &["daemon", "status", "daemon:sync", "production"]),
    ("delivery", &["delivery"]),
    ("destroy", &["destroy", "production", "--workloads", "--out", "destroy.json"]),
    ("exec", &["exec", "app:site", "--", "true"]),
    ("generate", &["generate"]),
    ("logs", &["logs", "app:web", "production"]),
    ("metrics", &["metrics", "production"]),
    ("plan", &["plan", "production", "--out", "plan.json"]),
    ("rollback", &["rollback", "production", "--out", "rollback.json"]),
    ("state adopt", &["state", "adopt", "production", "machine:web"]),
    ("state history", &["state", "history", "production"]),
    ("state inspect", &["state", "inspect", "production"]),
    ("state move", &["state", "move", "--to", "local"]),
    ("state repair", &["state", "repair", "production"]),
    ("state settle", &["state", "settle", "production", "0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55", "--absent"]),
    ("state share", &["state", "share", "readers.txt"]),
    ("state unlock", &["state", "unlock", "production"]),
    ("telemetry query", &["telemetry", "query"]),
    ("telemetry releases", &["telemetry", "releases", "production", "--otlp"]),
    ("telemetry retention", &["telemetry", "retention"]),
];

fn echoing() -> io::Result<SocketAddr> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    thread::spawn(move || {
        listener.incoming().flatten().try_for_each(|mut asked| {
            let head = BufReader::new(&asked).lines().take_while(|line| line.as_ref().is_ok_and(|line| !line.is_empty())).collect::<io::Result<Vec<_>>>()?.join("\n");
            write!(asked, "HTTP/1.1 403 Forbidden\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{head}", head.len())
        })
    });
    Ok(address)
}

fn backend(address: SocketAddr, state: &str) -> io::Result<Project> {
    let store = format!(r#"{{ "s3Compatible": {{ bucket: "studio", endpoint: "http://{address}", region: "here" }} }}"#);
    Project::declaring(&format!(
        r#"{} apps: [
            {{ id: "app:web", source: {{ node: {{ path: "./web" }} }}, resources: {{ db: {{ postgres: {{}} }} }}, settings: {{ stripeKey: {{ secret: {{}} }} }} }},
            {{ id: "app:site", source: {{ node: {{ path: "./site" }} }}, settings: {{ stripeKey: {{ secret: {{}} }} }} }},
        ],
        environments: [{{
            id: "environment:production", backup: {{ store: {store} }}, daemons: [{{ id: "daemon:sync", command: ["/bin/sync"] }}],
            instances: [{{ id: "instance:main", service: "postgres", serves: ["app:web"] }}],
            machines: [{{ id: "machine:web", capacity: {{ ssh: {{ host: "127.0.0.1", port: 1 }} }} }}],
            place: ["app:web/process:web", "app:site/process:web", "instance:main", "daemon:sync"].map(workload => ({{ workload, on: "machine:web" }})),
        }}]"#,
        state.replace("<store>", &store),
    ))
}

fn files(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = fs_err::read_dir(folder)?.map(|entry| {
        let entry = entry?;
        if entry.file_type()?.is_dir() { files(&entry.path()) } else { Ok(vec![entry.path()]) }
    });
    entries.collect::<io::Result<Vec<_>>>().map(|found| found.into_iter().flatten().collect())
}

fn revealed(bytes: &[u8], secrets: &[&str]) -> Option<String> {
    let at = secrets.iter().find_map(|secret| bytes.windows(secret.len()).position(|held| held == secret.as_bytes()))?;
    Some(String::from_utf8_lossy(bytes.get(at.saturating_sub(200)..bytes.len().min(at + 40))?).into_owned())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn every_request_is_asked_with_secrets() -> io::Result<()> {
    let project = Project::declaring("")?;
    let listed = Client::start(&project)?.request("tools/list", &json!({}))?;
    let tools = listed.pointer("/result/tools").and_then(Value::as_array).into_iter().flatten().filter_map(|tool| tool.get("name")?.as_str());
    let asked = REQUESTS.map(|(name, _)| name).into_iter().chain(["telemetry probe", "telemetry slo"]).map(|name| name.replace(' ', "-"));
    assert_eq!(tools.map(str::to_owned).collect::<BTreeSet<_>>(), asked.collect());
    Ok(())
}

#[rstest]
#[case::local("")]
#[case::shared("state: <store>,")]
fn no_request_writes_a_secret_it_was_given(#[case] state: &str) -> io::Result<()> {
    let address = echoing()?;
    let root = StateKey::generate();
    let root = root.expose_secret();
    let environment = ["ZIRBANA_APP_WEB__STRIPE_KEY", "ZIRBANA_APP_SITE__STRIPE_KEY", "ZIRBANA_MACHINE_WEB_KEY", "S3_SECRET_ACCESS_KEY", "PGPASSWORD", "GITHUB_TOKEN"];
    let registry = json!({ "auths": { "registry.example": { "username": "team", "password": MARK } } }).to_string();
    let running = REQUESTS.map(|(name, arguments)| {
        let project = backend(address, state)?;
        fs_err::write(project.path("readers.txt"), root)?;
        let mut command = project.engine(arguments);
        command.args(["-vvvv", "--timeout", "20s"]).envs(environment.map(|variable| (variable, MARK))).env("S3_ACCESS_KEY_ID", "team").env("ZIRBANA_ROOT_KEY", root);
        command.env("DOCKER_AUTH_CONFIG", &registry).env("OTEL_EXPORTER_OTLP_ENDPOINT", format!("http://{address}")).env("OTEL_EXPORTER_OTLP_HEADERS", format!("authorization={MARK}"));
        let written = [tempfile::NamedTempFile::new()?, tempfile::NamedTempFile::new()?];
        let engine = command.stdout(Stdio::from(written[0].reopen()?)).stderr(Stdio::from(written[1].reopen()?)).spawn()?;
        Ok::<_, io::Error>((name, project, written, engine))
    });
    let found = running.into_iter().map(|running| {
        let (name, project, written, mut engine) = running?;
        engine.wait()?;
        fs_err::remove_file(project.path("readers.txt"))?;
        let saved = [files(project.folder.path())?, files(project.home.path())?, written.iter().map(|file| file.path().to_owned()).collect()].concat();
        let read = saved.into_iter().map(|path| Ok(revealed(&fs_err::read(&path)?, &[MARK, root.trim()]).map(|text| (name, path, text))));
        read.collect::<io::Result<Vec<_>>>()
    });
    let found = found.collect::<io::Result<Vec<_>>>()?.into_iter().flatten().flatten().collect::<Vec<_>>();
    assert_eq!(found, []);
    Ok(())
}

#[rstest]
#[case::sent_header(&["telemetry", "probe", "http://team:hunter2@127.0.0.1:1/?token=hunter2", "--header", "Authorization: Bearer hunter2", "-vvvv"])]
#[case::webhook(&["telemetry", "slo", "--target", "0.9", "--alert", "fast=0.02:5m:1h", "--webhook", "http://127.0.0.1:1/hunter2", "-vvvv"])]
fn a_secret_in_an_argument_is_never_printed_back(#[case] arguments: &[&str]) -> io::Result<()> {
    let project = Project::declaring("")?;
    let answer = Answer::of(project.engine(arguments).args(PROBE.into_iter().filter(|_| arguments.first() == Some(&"telemetry"))))?;
    assert_eq!([&answer.stdout, &answer.stderr].map(|text| revealed(text.as_bytes(), &[MARK])), [None, None]);
    Ok(())
}

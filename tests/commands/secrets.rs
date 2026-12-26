use core::{error::Error, iter, net::SocketAddr};
use std::{collections::BTreeSet, env, io, os::unix::fs::PermissionsExt, sync::OnceLock, thread};

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{StreamExt, TryStreamExt, stream};
use http::{StatusCode, header::AUTHORIZATION};
use itertools::Itertools;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use tokio::process::Command;
use walkdir::WalkDir;
use zirbana::reference::{Address, LOCAL};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, connected, reply};
use zirbana_deployment::state::Snapshot;
use zirbana_provisioning::{execution::Outputs, graph::Action};
use zirbana_state::StateKey;

use super::{CommandOutput, Project, http_refusal, mcp::Client, parse_json};

// --- [VALUES] --------------------------------------------------------------------------

const MARK: &str = "confidential-";

const PROBED: [&str; 8] = ["--name", "cart", "--location", "office", "--namespace", "tools", "--environment", "production"];

const ID: &str = "0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55";

const REQUESTS: &[(&str, &[&str])] = &[
    ("alert acknowledge", &["production", ID, "--machine", "web"]),
    ("alert list", &["production"]),
    ("alert silence", &["production", "--for", "1h", "--rule", "disk"]),
    ("apply", &["production"]),
    ("backup create", &["production"]),
    ("backup forget", &["production", ID]),
    ("backup list", &["production"]),
    ("backup prune", &["production"]),
    ("backup remove", &["production", "main", "shop_db", ID]),
    ("backup restore", &["production", "main"]),
    ("backup test", &["production", "main", "shop_db"]),
    ("config", &[]),
    ("connect", &["machine:web", "production"]),
    ("controller install", &["production", "machine:web"]),
    ("controller remove", &["production", "machine:web"]),
    ("controller status", &["production"]),
    ("controller update", &["production"]),
    ("cost", &["production"]),
    ("daemon restart", &["daemon:sync", "production"]),
    ("daemon status", &["daemon:sync", "production"]),
    ("delivery", &["--repository", "trial/shop", "--environment", "production"]),
    ("destroy", &["production", "--workloads", "--out", "destroy.json"]),
    ("drift", &["production"]),
    ("exec", &["app:web", "--", "printenv", "ZIRBANA_STRIPE_KEY"]),
    ("generate", &[]),
    ("init", &[]),
    ("inventory", &["production"]),
    ("logs", &["app:shop", "production"]),
    ("maintain", &["production"]),
    ("metrics", &["production", "--retain", "--otlp"]),
    ("plan", &["production", "--out", "plan.json"]),
    ("preview list", &["production"]),
    ("preview remove", &["production", "preview-1"]),
    ("prune", &[]),
    ("queue cancel", &["queue:orders", "production", "--job", ID]),
    ("queue conflicts", &["queue:orders", "production"]),
    ("queue dead", &["queue:orders", "production"]),
    ("queue discard", &["queue:orders", "production", "--job", ID, "--finished", "2026-12-24T03:00:00Z"]),
    ("queue pause", &["queue:orders", "production"]),
    ("queue release", &["queue:orders", "production", "--job", ID, "--finished", "2026-12-24T03:00:00Z"]),
    ("queue replay", &["queue:orders", "production", "--job", ID, "--finished", "2026-12-24T03:00:00Z"]),
    ("queue resolve", &["queue:orders", "production", "--message", ID, "--resolution", "discard"]),
    ("queue seek", &["app:shop/stream:events", "production", "--group", "invoices", "--position", "end"]),
    ("queue status", &["queue:orders", "production"]),
    ("queue version", &["queue:orders", "production", "--worker-version", "candidate"]),
    ("rebind", &["former"]),
    ("repeat", &["app:shop/process:serve", "production"]),
    ("reindex", &["production"]),
    ("release resume", &["production"]),
    ("rollback", &["production", "--out", "rollback.json"]),
    ("rotate", &["production", "instance:main"]),
    ("run cancel", &[ID, "production"]),
    ("run follow", &[ID, "production"]),
    ("run resume", &[ID, "production"]),
    ("state adopt", &["production", "machine:web"]),
    ("state history", &["production"]),
    ("state inspect", &["production"]),
    ("state move", &["--to", r#"{"postgresStore":{"url":"postgresql://trial@127.0.0.1:1/state"}}"#]),
    ("state repair", &["production"]),
    ("state settle", &["production", ID, "--absent"]),
    ("state share", &["readers.txt"]),
    ("state unlock", &["production"]),
    ("telemetry alert", &["production", "--end", "host.name=web", "--webhook", "http://127.0.0.1:1/confidential-webhook"]),
    ("telemetry probe", &["http://trial:confidential-password@127.0.0.1:1/?token=confidential-query", "--header", "authorization:confidential-header"]),
    ("telemetry query", &[]),
    ("telemetry releases", &["production", "--otlp"]),
    ("telemetry retention", &[]),
    ("telemetry slo", &["pages", "--target", "0.9", "--alert", "fast=0.02:5m:1h", "--webhook", "http://127.0.0.1:1/confidential-webhook"]),
    ("up", &[]),
    ("workload run", &["app:shop/process:serve", "production"]),
    ("workload runs", &["app:shop/process:serve", "production"]),
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Echoing;

#[async_trait]
impl Cloud for Echoing {
    async fn answer(&self, mut request: Request<Bytes>) -> Reply {
        request.headers_mut().remove(AUTHORIZATION);
        reply(StatusCode::FORBIDDEN, format!("{request:?}"))
    }

    async fn reset(&self) -> Outcome { Ok(()) }

    fn is_near(&self) -> bool { false }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn login() -> String { STANDARD.encode(format!("trial:{MARK}registry")) }

fn root_key() -> &'static str {
    static KEY: OnceLock<String> = OnceLock::new();
    KEY.get_or_init(|| StateKey::generate().expose_secret().trim().to_owned())
}

fn marked(bytes: &[u8]) -> BTreeSet<String> {
    let text = String::from_utf8_lossy(bytes).replace(&login(), &format!("{MARK}registry")).replace(root_key(), &format!("{MARK}root-key"));
    text.split(MARK).skip(1).map(|rest| rest.chars().take_while(|letter| matches!(letter, 'a'..='z' | '-')).collect()).collect()
}

fn declared(peer: SocketAddr, state: &Value) -> Value {
    let store = |bucket: &str| json!({ "s3Compatible": { "bucket": bucket, "endpoint": format!("http://{peer}"), "region": "here" } });
    let image = |name: &str| format!("{peer}/{name}@sha256:{}", "0".repeat(64));
    let container = |place: &str| json!({ "id": "container:cache", "image": image("cache"), "env": { "TOKEN": format!("{MARK}{place}") } });
    let machines = [
        ("web", json!({ "ssh": { "host": "127.0.0.1", "port": 1 } })),
        ("aws", json!({ "aws.ec2": { "region": "us-west-2", "instanceType": "c8g.large" } })),
        ("edge", json!({ "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "nyc3" } })),
        ("google", json!({ "google.compute": { "project": "trial", "zone": "us-west1-a", "machineType": "e2-small" } })),
        ("vps", json!({ "hostinger.vps": { "plan": "KVM 2" } })),
    ];
    let mut document = json!({
        "network": { "tailscale.tailnet": { "tailnet": "example.org" } },
        "telemetry": { "endpoint": format!("http://trial:{MARK}collector@{peer}"), "headers": { "x-api-key": "OTLP_API_KEY" } },
        "apps": [
            { "id": "app:web", "source": { "node": { "path": "./web" } }, "settings": { "stripeKey": { "secret": {} } }, "processes": { "web": { "entry": ["node", "server.ts"] } } },
            { "id": "app:shop", "source": { "image": { "reference": image("shop") } }, "processes": { "serve": { "entry": ["serve"] } }, "resources": { "db": { "postgres": {} } } }
        ],
        "local": { "containers": [container("local-container")] },
        "environments": [{
            "id": "environment:production",
            "machines": machines.map(|(name, capacity)| json!({ "id": format!("machine:{name}"), "capacity": capacity })),
            "containers": [container("container")],
            "instances": [{ "id": "instance:main", "service": "postgres", "serves": ["app:shop"] }],
            "daemons": [{ "id": "daemon:sync", "command": ["/bin/sh", "-c", "exit"], "env": { "TOKEN": format!("{MARK}daemon") } }],
            "backup": { "store": store("archives") },
            "prometheus": [{ "endpoint": format!("http://trial:{MARK}scrape@{peer}/metrics?token={MARK}scrape-query"), "service": "web" }],
            "alerts": [{ "rule": "disk=above:0.9:10m:3m", "metric": "system.filesystem.utilization" }]
        }]
    });
    if let Some(members) = document.as_object_mut().filter(|_| state.as_bool() == Some(true)) {
        members.insert("state".to_owned(), store("state"));
    }
    document
}

fn supplied(peer: SocketAddr) -> impl Iterator<Item = (&'static str, String)> {
    let plain = [("AWS_ACCESS_KEY_ID", "trial"), ("S3_ACCESS_KEY_ID", "trial"), ("ZIRBANA_LOG", "trace")].map(|(name, value)| (name, value.to_owned()));
    let secrets = [
        ("AWS_SECRET_ACCESS_KEY", "aws"),
        ("AWS_SESSION_TOKEN", "aws-session"),
        ("DIGITALOCEAN_TOKEN", "digitalocean"),
        ("GITHUB_TOKEN", "github"),
        ("HOSTINGER_API_TOKEN", "hostinger\n"),
        ("OTLP_API_KEY", "header"),
        ("PGPASSWORD", "store"),
        ("S3_SECRET_ACCESS_KEY", "archives"),
        ("S3_SESSION_TOKEN", "archives-session"),
        ("TAILSCALE_API_KEY", "tailscale"),
        ("ZIRBANA_APP_WEB__STRIPE_KEY", "stripe"),
        ("ZIRBANA_MACHINE_WEB_KEY", "machine"),
    ];
    let secrets = secrets.map(|(name, place)| (name, format!("{MARK}{place}")));
    let account = json!({ "type": "service_account", "project_id": "trial", "client_email": "trial@example.com", "private_key_id": "trial", "private_key": format!("{MARK}google") });
    let documents = [("DOCKER_AUTH_CONFIG", json!({ "auths": { peer.to_string(): { "auth": login() } } })), ("GOOGLE_SERVICE_ACCOUNT_JSON", account)];
    let documents = documents.map(|(name, document)| (name, document.to_string()));
    plain.into_iter().chain(secrets).chain(documents).chain([
        ("OTEL_EXPORTER_OTLP_ENDPOINT", format!("http://{peer}")),
        ("OTEL_EXPORTER_OTLP_HEADERS", format!("authorization={MARK}exporter")),
        ("ZIRBANA_ROOT_KEY", root_key().to_owned()),
    ])
}

fn recorded(state: &mut Snapshot) -> Result<(), Box<dyn Error>> {
    let shares = json!({ "shop_db": { "login": { "password": format!("{MARK}login") } } });
    let server = json!({ "secrets": { "password": format!("{MARK}administrator") }, "ports": {}, "shares": shares });
    let launch = json!({ "image": "debian/13", "remote": format!("https://trial:{MARK}images@images.invalid") });
    let guest = json!({ "id": "machine:guest", "capacity": { "incus.machine": { "endpoint": { "unix": "/run/incus.socket" }, "project": "trial", "launch": launch } } });
    let declared = json!({ "id": "environment:production", "machines": [guest] });
    *state = serde_path_to_error::deserialize(json!({ "release_key": format!("{MARK}release-key"), "services": { "instances": { "main": server } }, "declared": declared }))?;
    let address = "app:shop/database:db".parse::<Address>()?;
    let database = state.records.entry(address.clone()).or_default();
    database.intend(&address, Action::Create, json!({ "name": "shop_db" }), Value::Null, None)?;
    database.complete(Outputs::default().with_secret("password", format!("{MARK}output").into()));
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::text(false, None)]
#[case::json(false, Some("--json"))]
#[case::shared_store(true, None)]
fn a_secret_leaves_only_through_the_state_and_a_command_that_asks_for_it(#[case] is_shared: bool, #[case] form: Option<&str>) -> Result<(), Box<dyn Error>> {
    let peer = http_refusal("403 Forbidden")?;
    let document = declared(peer, &is_shared.into());
    let is_offered = |name: &str| form.is_none() || !["config", "connect", "exec", "logs"].contains(&name);
    let asked = REQUESTS.iter().copied().filter(|(name, _)| is_offered(name)).map(|(name, arguments)| {
        let project = Project::declaring(&format!("...{document}"))?;
        fs_err::write(project.path("readers.txt"), format!("{MARK}reader"))?;
        if !is_shared {
            project.update_state("production", recorded)?;
            project.update_state(LOCAL, recorded)?;
        }
        let streams = [NamedTempFile::new()?, NamedTempFile::new()?];
        let mut command = project.engine(&name.split(' ').collect::<Vec<_>>());
        command.args(form).args(PROBED.iter().filter(|_| ["telemetry probe", "telemetry slo"].contains(&name))).args(arguments).envs(supplied(peer));
        command.stdout(streams[0].reopen()?).stderr(streams[1].reopen()?);
        Ok::<_, Box<dyn Error>>(((name, project, streams), Command::from(command)))
    });
    let (asked, commands): (Vec<_>, Vec<_>) = asked.collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
    let mut statuses = Vec::new();
    connected(Echoing, |internet, runtime| {
        let trusted = env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?;
        let answers = stream::iter(commands).map(async |mut command| command.env("HTTPS_PROXY", &internet.address).env("SSL_CERT_FILE", &trusted).kill_on_drop(true).status().await);
        statuses = runtime.block_on(answers.buffered(thread::available_parallelism()?.get()).try_collect())?;
        Ok(())
    })?;
    let stated = marked(document.to_string().as_bytes());
    let (mut leaks, mut unfinished) = (Vec::new(), Vec::new());
    for ((name, project, streams), ended) in iter::zip(asked, statuses) {
        let [stdout, stderr] = streams.each_ref().map(|stream| fs_err::read(stream.path()));
        let (stdout, stderr) = (stdout?, stderr?);
        let requested = match name {
            "config" => stated.clone(),
            "exec" => BTreeSet::from(["stripe".to_owned()]),
            _ => BTreeSet::new(),
        };
        let is_whole = if requested.is_empty() { ended.code().is_some_and(|code| code != 64) } else { ended.success() };
        if !is_whole || !marked(&stdout).is_superset(&requested) {
            unfinished.push((name, ended.to_string(), [&stdout, &stderr].map(|text| String::from_utf8_lossy(text.get(text.len().saturating_sub(400)..).unwrap_or_default()).into_owned())));
        }
        let files = [&project.folder, &project.home].into_iter().flat_map(WalkDir::new).filter_ok(|entry| entry.file_type().is_file()).map(|entry| {
            let path = entry?.into_path();
            let is_private = fs_err::metadata(&path)?.permissions().mode() % 0o100 == 0;
            let is_kept = (is_private && path.starts_with(&project.home)) || ["backend.ts", "readers.txt"].iter().any(|file| path.ends_with(file));
            Ok::<_, Box<dyn Error>>((path.display().to_string(), if is_kept { BTreeSet::new() } else { marked(&fs_err::read(&path)?) }))
        });
        let printed = [("standard output".to_owned(), &marked(&stdout) - &requested), ("standard error".to_owned(), marked(&stderr))];
        let places = printed.into_iter().chain(files.collect::<Result<Vec<_>, _>>()?);
        leaks.extend(places.flat_map(|(place, secrets)| secrets.into_iter().map(move |secret| (place.clone(), secret))).map(|(place, secret)| format!("`{name}` let `{secret}` out in {place}")));
    }
    assert_eq!(leaks, Vec::<String>::new(), "secrets that left the engine");
    assert_eq!(unfinished, [], "requests that did not end, or did not show the secret they are asked for, with their status and the end of both streams");
    Ok(())
}

#[rstest]
fn a_store_that_repeats_the_token_it_refuses_still_says_why(#[values(&["state", "inspect", "production"], &["backup", "list", "production"])] arguments: &[&str]) -> io::Result<()> {
    let peer = http_refusal("400 Bad Request")?;
    let is_shared = arguments.first() == Some(&"state");
    let project = Project::declaring(&format!("...{}", declared(peer, &is_shared.into())))?;
    let answer = CommandOutput::capture(project.engine(arguments).envs(supplied(peer)))?;
    let is_explained = ["BadRequest", "The request is refused."].iter().all(|stated| answer.stderr.contains(stated));
    assert_eq!((is_explained, marked(answer.stderr.as_bytes())), (true, BTreeSet::new()), "{}", answer.stderr);
    Ok(())
}

#[test]
fn a_refused_role_login_repeats_no_token_in_the_log_a_command_starts_with() -> io::Result<()> {
    let peer = http_refusal("403 Forbidden")?;
    let project = Project::declaring(r#"state: { "aws.s3": { bucket: "studio", region: "us-west-2" } }"#)?;
    let login = format!(
        "[default]\nrole_arn = arn:aws:iam::123456789012:role/trial\nsource_profile = base\n[profile base]\naws_access_key_id = trial\naws_secret_access_key = {MARK}source\naws_session_token \
            = {MARK}source-session\n"
    );
    fs_err::create_dir_all(project.home.path().join(".aws"))?;
    fs_err::write(project.home.path().join(".aws/config"), login)?;
    let answer = CommandOutput::capture(project.engine(&["state", "inspect", "production"]).envs([("AWS_ENDPOINT_URL_STS", format!("http://{peer}")), ("ZIRBANA_ROOT_KEY", root_key().to_owned())]))?;
    assert_eq!((answer.status, marked(answer.stderr.as_bytes())), (Some(77), BTreeSet::new()), "{}", answer.stderr);
    Ok(())
}

#[test]
fn every_tool_is_asked_with_secrets() -> io::Result<()> {
    let listed = Client::start(&Project::declaring("")?)?.request("tools/list", &json!({}))?;
    let tools = listed.pointer("/result/tools").and_then(Value::as_array).into_iter().flatten().filter_map(|tool| tool.get("name")?.as_str());
    assert_eq!(tools.map(str::to_owned).collect::<BTreeSet<_>>(), REQUESTS.iter().map(|&(name, _)| name).chain(["down"]).map(|name| name.replace(' ', "-")).collect());
    Ok(())
}

#[rstest]
#[case::before_the_first_apply(false)]
#[case::beside_the_key_of_the_state(true)]
fn a_saved_plan_without_readers_holds_no_recorded_secret_and_applies(#[case] is_recorded: bool) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(r#"environments: [{ id: "environment:production" }]"#)?;
    is_recorded.then(|| project.update_state("production", recorded)).transpose()?;
    let planned = CommandOutput::capture(&mut project.engine(&["plan", "production", "--json", "--out", "release.json"]))?;
    assert_eq!((planned.status, marked(planned.stdout.as_bytes()), marked(&fs_err::read(project.path("release.json"))?)), (Some(0), BTreeSet::new(), BTreeSet::new()), "{}", planned.stderr);
    let applied = CommandOutput::capture(&mut project.engine(&["apply", "--plan", "release.json"]))?;
    assert_eq!(applied.status, Some(0), "{}", applied.stderr);
    Ok(())
}

#[test]
fn one_secret_in_two_checkouts_has_no_digest_in_common() -> io::Result<()> {
    let digests = || {
        let project = Project::declaring(r#"local: { containers: [{ id: "container:cache", image: "busybox:1.37.0", env: { TOKEN: "guess" } }] }"#)?;
        let planned = CommandOutput::capture(&mut project.engine(&["plan", "--json"]))?;
        let changes = parse_json(&planned.stdout)?.get("changes").and_then(Value::as_array).cloned().unwrap_or_default();
        let work = changes.iter().find(|change| change.get("address").and_then(Value::as_str) == Some("container:cache")).and_then(|change| change.get("work"));
        work.map(Value::to_string).ok_or_else(|| io::Error::other(planned.stdout.clone()))
    };
    assert_ne!(digests()?, digests()?, "whoever reads a report can try each value until its digest fits");
    Ok(())
}

#[test]
fn two_saved_plans_of_one_definition_have_no_digest_of_it_in_common() -> io::Result<()> {
    let digest = || {
        let local = r#"local: { containers: [{ id: "container:cache", image: "busybox:1.37.0", env: { TOKEN: "guess" } }] }"#;
        let project = Project::declaring(&format!(r#"{local}, environments: [{{ id: "environment:production" }}]"#))?;
        let planned = CommandOutput::capture(&mut project.engine(&["plan", "production", "--out", "release.json"]))?;
        let saved = parse_json(&fs_err::read_to_string(project.path("release.json"))?)?;
        saved.pointer("/deployment/definition").cloned().ok_or_else(|| io::Error::other(planned.stderr))
    };
    assert_ne!(digest()?, digest()?, "whoever knows the rest of the definition can try each value until the digest fits");
    Ok(())
}

#[rstest]
#[case::store_address(
    json!({ "state": { "s3Compatible": { "bucket": "journal", "endpoint": "http://trial:confidential-word@state.invalid", "region": "here" } } }),
    &["state", "inspect", "production"],
    "journal"
)]
#[case::store_url(json!({ "state": { "postgresStore": { "url": "postgresql://trial:confidential-word/x@state.invalid/studio" } } }), &["plan"], "state.postgresStore.url")]
#[case::login_in_a_repository(json!({ "registry": "trial:confidential-word@registry.invalid/shop" }), &["plan"], "registry")]
#[case::secret_in_place_of_its_reference(
    json!({ "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } }, "settings": { "stripeKey": { "secret": "confidential-word" } } }] }),
    &["plan"],
    "settings.stripeKey"
)]
#[case::variable_no_process_can_hold(
    json!({ "local": { "containers": [{ "id": "container:cache", "image": "busybox", "env": { "TOKEN": "confidential-word\0" } }] } }),
    &["plan"],
    "env.TOKEN"
)]
#[case::store_in_an_argument(json!({}), &["state", "move", "--to", r#"{"postgresStore":{"url":"postgresql://trial:confidential-word@state.invalid/studio"}}"#], "--to")]
#[case::header_without_a_name(json!({}), &["telemetry", "probe", "http://127.0.0.1:1", "--header", "confidential-word"], "--header")]
#[case::endpoint(json!({}), &["telemetry", "probe", "http://trial:confidential-word@127.0.0.1:99999"], "<ENDPOINT>")]
#[case::webhook(json!({}), &["telemetry", "slo", "pages", "--target", "0.9", "--webhook", "http://127.0.0.1:99999/confidential-word"], "--webhook")]
#[case::duty_of_a_service(json!({}), &["internal", "maintain", "--help"], "ZIRBANA_MAINTENANCE")]
fn what_is_refused_or_explained_names_the_place_of_a_secret_and_never_its_value(#[case] declared: Value, #[case] arguments: &[&str], #[case] place: &str) -> io::Result<()> {
    let project = Project::declaring(&format!("...{declared}"))?;
    let answer = CommandOutput::capture(project.engine(arguments).args(PROBED.iter().filter(|_| arguments.first() == Some(&"telemetry"))).env("ZIRBANA_MAINTENANCE", "confidential-word"))?;
    let printed = [answer.stdout.as_str(), &answer.stderr].concat();
    assert_eq!((printed.contains(place), marked(printed.as_bytes())), (true, BTreeSet::new()), "{printed}");
    Ok(())
}

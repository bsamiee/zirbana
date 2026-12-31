use core::{error::Error, future::ready};
use std::collections::{BTreeMap, BTreeSet};
use std::{env, io, os::unix::fs::PermissionsExt, sync::OnceLock};

use async_trait::async_trait;
use axum::http::{StatusCode, header::AUTHORIZATION};
use axum::{Router, extract};
use base64::{Engine, engine::general_purpose::STANDARD};
use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::{process::Command, task::JoinSet};
use uuid::Uuid;
use walkdir::WalkDir;
use zirbana::literal;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, online, reply};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::record::{Credentials, Instance, ShareCredentials};
use zirbana_deployment::state::work::Secrets;
use zirbana_deployment::state::work::registration::{Daemon, Executable, Program, Registration};
use zirbana_faults::wire::served;
use zirbana_placement::catalog::Generated;
use zirbana_provisioning::{outputs::Outputs, record};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Service, ServiceId};
use zirbana_state::StateKey;
use zirbana_state::records::Fingerprint;

use super::{CommandOutput, Project, parse_json};

// --- [VALUES] --------------------------------------------------------------------------

const MARK: &str = "confidential-";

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

async fn refusing(status: StatusCode) -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let code = status.canonical_reason().unwrap_or(status.as_str()).replace(' ', "");
    let router = Router::new().fallback(move |request: extract::Request| {
        let headers = request.headers().iter().format_with("\n", |(name, value), out| out(&format_args!("{name}: {}", String::from_utf8_lossy(value.as_bytes()))));
        let body = format!("<Error><Code>{code}</Code><Message><![CDATA[{} {}\n{headers}]]></Message></Error>", request.method(), request.uri());
        ready((status, body))
    });
    let (endpoint, serving) = served(router).await?;
    Ok((endpoint.replace("http://", ""), serving))
}

fn declared(peer: &str, shared: bool) -> Value {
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
    json!({
        "state": shared.then(|| store("state")),
        "mesh": { "tailscale.tailnet": { "tailnet": "example.org" } },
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
    })
}

fn supplied(peer: &str) -> impl Iterator<Item = (&'static str, String)> {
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
    let documents = [("DOCKER_AUTH_CONFIG", json!({ "auths": { (peer): { "auth": login() } } })), ("GOOGLE_SERVICE_ACCOUNT_JSON", account)];
    let documents = documents.map(|(name, document)| (name, document.to_string()));
    plain.into_iter().chain(secrets).chain(documents).chain([
        ("OTEL_EXPORTER_OTLP_ENDPOINT", format!("http://{peer}")),
        ("OTEL_EXPORTER_OTLP_HEADERS", format!("authorization={MARK}exporter")),
        ("ZIRBANA_ROOT_KEY", root_key().to_owned()),
    ])
}

fn guessable() -> Value {
    let cache = json!({ "id": "container:cache", "image": "busybox:1.37.0", "env": { "TOKEN": "guess" } });
    json!({ "local": { "containers": [cache] }, "environments": [{ "id": "environment:production" }] })
}

fn recorded(state: &mut Snapshot) -> Result<(), Box<dyn Error>> {
    let object = json!({ "instance": "main", "share": "shop_db", "content": { "database": "shop_db" }, "has_certificate": false });
    let credential = json!({ "database": { "login": { "user": "login", "password": format!("{MARK}grant") }, "reader": null, "pool": null } });
    let login = json!({ "generation": Uuid::nil(), "server": object, "credential": credential, "readers": null, "stage": { "active": { "copies": 1, "reservedConnections": 1 } } });
    let lease = json!({ "terms": { "access": "read", "fields": {} }, "permit": "offered", "uses": [], "hosts": [], "logins": [login] });
    let grants = json!({ "app:shop/database:db": { "identity": Uuid::max(), "rotation": null, "leases": [[[Uuid::nil(), "billing/production"], lease]] } });
    let launch = json!({ "image": "debian/13", "remote": format!("https://trial:{MARK}images@images.invalid") });
    let guest = json!({ "id": "machine:guest", "capacity": { "incus.machine": { "endpoint": { "unix": "/run/incus.socket" }, "project": "trial", "launch": launch } } });
    let endpoint = |name: &str| format!("https://trial:{MARK}{name}@{name}.invalid/?token={MARK}{name}-query");
    let declared = json!({
        "id": "environment:production",
        "machines": [guest],
        "secrets": { "application": { "openBao": { "endpoint": endpoint("vault"), "mount": "kv", "path": "shop" } } },
        "monitoring": { "heartbeat": { "endpoint": endpoint("heartbeat"), "every": "1m" } },
        "collection": { "stores": [{ "on": "machine:guest", "listen": "127.0.0.1:4318", "endpoint": endpoint("store") }] },
        "receivers": [{ "name": "ops", "transport": { "alertWebhook": { "endpoint": endpoint("webhook") } } }],
        "objectives": [{ "name": "site", "of": { "probe": { "endpoint": endpoint("objective"), "every": "1m" } }, "target": 0.99, "window": "1h" }],
        "overrides": [{ "app": "app:shop", "resources": { "db": { "endpoint": { "fields": { "url": format!("postgres://trial:{MARK}override@db.invalid/shop") }, "owner": "billing" } } } }]
    });
    *state = serde_path_to_error::deserialize(json!({ "release_key": format!("{MARK}release-key"), "grants": grants, "declared": declared }))?;
    let secret = |name: &str| SecretString::from(format!("{MARK}{name}"));
    let rotated = json!({ "shop_db": { "user": "shop_db_next", "object": "shop_db", "password": format!("{MARK}rotated") } });
    let server = Instance {
        secrets: [(Generated::Password, secret("administrator"))].into(),
        shares: [("shop_db".to_owned(), ShareCredentials::Login { password: secret("login") })].into(),
        credentials: Credentials::deserialize(json!({ "logins": rotated }))?,
        ..
    };
    state.services.instances.insert(literal!(Name, "main").into(), server);
    let environment = BTreeMap::from([("TOKEN".to_owned(), format!("{MARK}command"))]);
    let service = Service { id: ServiceId::new("sync".to_owned(), Scope::User), program: "/bin/sh".to_owned(), environment, .. };
    let executable = Executable::Daemon(Box::new(Daemon { service, program: Program::Installed }));
    let registration = Registration { registered: Timestamp::UNIX_EPOCH, credentials: BTreeSet::new(), target: None, schedule: None, timeout: None, executable };
    let outcome = record::Outcome { at: Timestamp::UNIX_EPOCH, result: Ok(Outputs::default().with_secrets(Secrets::Process(Some(registration)))) };
    state.place(&"app:shop/database:db".parse()?, record::Request { outcome: Some(outcome), ..record::Request::completed((), ()) });
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn only_config_and_the_requested_program_print_their_inputs() -> Outcome {
    const PEER: &str = "peer.invalid:1";
    let document = declared(PEER, false);
    let project = Project::declaring(&document)?;
    project.update_state("production", recorded).await?;
    let capture = |arguments: &[&str]| CommandOutput::capture(project.engine(arguments).envs(supplied(PEER)));
    let config = capture(&["config"])?;
    let program = capture(&["exec", "app:web", "--", "printenv", "ZIRBANA_STRIPE_KEY"])?;
    let text = capture(&["state", "inspect", "production"])?;
    let json = capture(&["state", "inspect", "production", "--json"])?;
    let printed = [&config, &program, &text, &json].map(|answer| (answer.status, marked(answer.stdout.as_bytes()), marked(answer.stderr.as_bytes())));
    let expected = [marked(document.to_string().as_bytes()), BTreeSet::from(["stripe".to_owned()]), BTreeSet::new(), BTreeSet::new()];
    assert_eq!(printed, expected.map(|inputs| (Ok(ExitCode::Ok), inputs, BTreeSet::new())), "{program:?}\n{text:?}\n{json:?}");
    assert!(parse_json(&json.stdout)?.pointer("/state/contents/declared").is_some_and(Value::is_object));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_failed_probe_keeps_credentials_out_of_its_report_and_history() -> Outcome {
    let (peer, _refusing) = refusing(StatusCode::FORBIDDEN).await?;
    let project = Project::new(&[])?;
    let endpoint = format!("http://trial:{MARK}password@{peer}/?token={MARK}query");
    let history = "observations.sqlite3";
    let header = format!("authorization:{MARK}header");
    let probe = project.probing(["probe", &endpoint, "--header", &header, "--history", history, "--json"]).output()?;
    assert_eq!((ExitCode::try_from(probe.status), marked(&probe.stdout), marked(&probe.stderr)), (Ok(ExitCode::Unavailable), BTreeSet::new(), BTreeSet::new()), "{probe:?}");
    assert!(marked(&fs_err::read(project.path(history))?).is_empty());
    Ok(())
}

#[test]
fn a_supplier_refusal_cannot_copy_credentials_into_a_plan_or_its_diagnostics() -> Outcome {
    online(Echoing, async |internet| {
        let (peer, _refusing) = refusing(StatusCode::FORBIDDEN).await?;
        let project = Project::declaring(&declared(&peer, false))?;
        let trusted = env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?;
        let mut command = Command::from(project.engine(&["plan", "production", "--out", "plan.json", "--json"]));
        let answer = command.envs(supplied(&peer)).env("HTTPS_PROXY", &internet.address).env("SSL_CERT_FILE", trusted).kill_on_drop(true).output().await?;
        assert!(internet.connections() > 0 && ExitCode::try_from(answer.status).is_ok_and(|status| status != ExitCode::Usage), "{answer:?}");
        assert_eq!((marked(&answer.stdout), marked(&answer.stderr)), (BTreeSet::new(), BTreeSet::new()));
        let definition = project.path("backend.json");
        let mut files = [&project.folder, &project.home].into_iter().flat_map(WalkDir::new).filter_ok(|entry| entry.file_type().is_file() && entry.path() != definition);
        files.try_for_each(|file| {
            let path = file?.into_path();
            let private = path.starts_with(&project.home) && fs_err::metadata(&path)?.permissions().mode() % 0o100 == 0;
            assert!(private || marked(&fs_err::read(&path)?).is_empty(), "plan wrote a secret to {}", path.display());
            Ok::<_, Box<dyn Error>>(())
        })
    })
}

#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_store_refusal_keeps_its_class_without_echoing_the_token(#[values(&["state", "inspect", "production"], &["backup", "list", "production"])] arguments: &[&str]) -> io::Result<()> {
    let (peer, _refusing) = refusing(StatusCode::BAD_REQUEST).await?;
    let is_shared = arguments.first() == Some(&"state");
    let project = Project::declaring(&declared(&peer, is_shared))?;
    let answer = CommandOutput::capture(project.engine(arguments).envs(supplied(&peer)))?;
    assert_eq!((answer.status, marked(answer.stdout.as_bytes()), marked(answer.stderr.as_bytes())), (Ok(ExitCode::DataErr), BTreeSet::new(), BTreeSet::new()), "{answer:?}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_refused_role_login_repeats_no_token_in_the_log_a_command_starts_with() -> io::Result<()> {
    let (peer, _refusing) = refusing(StatusCode::FORBIDDEN).await?;
    let project = Project::declaring(&json!({ "state": { "aws.s3": { "bucket": "studio", "region": "us-west-2" } } }))?;
    let login = format!(
        "[default]\nrole_arn = arn:aws:iam::123456789012:role/trial\nsource_profile = base\n[profile base]\naws_access_key_id = trial\naws_secret_access_key = {MARK}source\naws_session_token \
            = {MARK}source-session\n"
    );
    fs_err::create_dir_all(project.home.path().join(".aws"))?;
    fs_err::write(project.home.path().join(".aws/config"), login)?;
    let answer = CommandOutput::capture(project.engine(&["state", "inspect", "production"]).envs([("AWS_ENDPOINT_URL_STS", format!("http://{peer}")), ("ZIRBANA_ROOT_KEY", root_key().to_owned())]))?;
    assert_eq!((answer.status, marked(answer.stdout.as_bytes()), marked(answer.stderr.as_bytes())), (Ok(ExitCode::NoPerm), BTreeSet::new(), BTreeSet::new()), "{answer:?}");
    Ok(())
}

#[rstest]
#[case::before_the_first_apply(false)]
#[case::beside_the_key_of_the_state(true)]
#[tokio::test]
async fn a_saved_plan_without_exporters_applies_without_opening_the_application_source(#[case] is_recorded: bool) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(&json!({
        "secrets": { "application": { "sealedFile": { "file": "app.age", "identity": "APP_IDENTITY" } } },
        "telemetry": { "endpoint": "https://collector.example.org", "headers": { "authorization": "OTLP_TOKEN" } },
        "environments": [{ "id": "environment:production" }]
    }))?;
    if is_recorded {
        project.update_state("production", recorded).await?;
    }
    let planned = CommandOutput::capture(&mut project.engine(&["plan", "production", "--json", "--out", "release.json"]))?;
    assert_eq!(planned.status, Ok(ExitCode::Ok), "{}", planned.stderr);
    let saved = fs_err::read(project.path("release.json"))?;
    assert_eq!((marked(planned.stdout.as_bytes()), marked(&saved)), (BTreeSet::new(), BTreeSet::new()));
    let applied = CommandOutput::capture(&mut project.engine(&["apply", "--plan", "release.json"]))?;
    assert_eq!(applied.status, Ok(ExitCode::Ok), "{}", applied.stderr);
    Ok(())
}

#[test]
fn whoever_reads_two_reports_cannot_match_a_guessed_value_against_a_digest() -> io::Result<()> {
    let digests = || {
        let project = Project::declaring(&guessable())?;
        let planned = CommandOutput::capture(&mut project.engine(&["plan", "--json"]))?.report::<Value>(ExitCode::Ok)?;
        let changes = planned.get("changes").and_then(Value::as_array).into_iter().flatten();
        let secret = changes.filter(|change| change["address"] == "container:cache").find_map(|change| change.pointer("/work/program/environment"));
        let saving = CommandOutput::capture(&mut project.engine(&["plan", "production", "--out", "release.json"]))?;
        assert_eq!(saving.status, Ok(ExitCode::Ok), "{saving:?}");
        let saved = parse_json(&fs_err::read_to_string(project.path("release.json"))?)?;
        let held = [("secret of a container", secret), ("definition of a saved plan", saved.pointer("/plan/deployment/definition"))];
        let read = |(subject, digest): (&'static str, Option<&Value>)| {
            let digest = digest.ok_or_else(|| io::Error::other(format!("no digest of the {subject} in {planned} or {saved}")))?;
            Ok::<_, io::Error>((subject, Fingerprint::deserialize(digest).map_err(io::Error::other)?))
        };
        held.into_iter().map(read).collect::<io::Result<BTreeSet<_>>>()
    };
    assert_eq!(&digests()? & &digests()?, BTreeSet::new(), "digests that two checkouts of one definition share");
    Ok(())
}

#[rstest]
#[case::store_address(
    json!({ "state": { "s3Compatible": { "bucket": "journal", "endpoint": "http://trial:confidential-word@state.invalid", "region": "here" } } }),
    &["state", "inspect", "production"]
)]
#[case::store_url(json!({ "state": { "postgresStore": { "url": "postgresql://trial:confidential-word/x@state.invalid/studio" } } }), &["plan"])]
#[case::login_in_a_repository(json!({ "registry": "trial:confidential-word@registry.invalid/shop" }), &["plan"])]
#[case::secret_in_place_of_its_reference(
    json!({ "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } }, "settings": { "stripeKey": { "secret": "confidential-word" } } }] }),
    &["plan"]
)]
#[case::variable_no_process_can_hold(
    json!({ "local": { "containers": [{ "id": "container:cache", "image": "busybox", "env": { "TOKEN": "confidential-word\0" } }] } }),
    &["plan"]
)]
#[case::store_in_an_argument(json!({}), &["state", "move", "--to", r#"{"postgresStore":{"url":"postgresql://trial:confidential-word@state.invalid/studio"}}"#])]
#[case::header_without_a_name(json!({}), &["telemetry", "probe", "http://127.0.0.1:1", "--header", "confidential-word"])]
#[case::endpoint(json!({}), &["telemetry", "probe", "http://trial:confidential-word@127.0.0.1:99999"])]
#[case::webhook(json!({}), &["telemetry", "slo", "pages", "--target", "0.9", "--webhook", "http://127.0.0.1:99999/confidential-word"])]
fn refusals_never_reproduce_secret_inputs(#[case] declared: Value, #[case] arguments: &[&str]) -> io::Result<()> {
    let project = Project::declaring(&declared)?;
    let mut command = match arguments {
        ["telemetry", request @ ..] => project.probing(request.iter().copied()),
        _ => project.engine(arguments),
    };
    let answer = CommandOutput::capture(&mut command)?;
    let printed = [answer.stdout.as_str(), &answer.stderr].concat();
    assert_eq!((answer.status.map(|code| code == ExitCode::Ok), marked(printed.as_bytes())), (Ok(false), BTreeSet::new()), "{printed}");
    Ok(())
}

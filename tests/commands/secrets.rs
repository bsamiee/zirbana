use core::{assert_matches, error::Error, future::ready};
use std::{collections::BTreeSet, env, io, os::unix::fs::PermissionsExt, sync::OnceLock};

use async_trait::async_trait;
use axum::http::{StatusCode, header::AUTHORIZATION};
use axum::{Router, extract};
use base64::{Engine, engine::general_purpose::STANDARD};
use itertools::Itertools;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::{process::Command, task::JoinSet};
use uuid::Uuid;
use walkdir::WalkDir;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, online, reply};
use zirbana_deployment::FailureClass;
use zirbana_deployment::requests::{Failure, OperationResult};
use zirbana_deployment::rotation::{Phase, Rotated};
use zirbana_deployment::state::Snapshot;
use zirbana_faults::wire::served;
use zirbana_provisioning::{graph::Action, outputs::Outputs};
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
    let shares = json!({ "shop_db": { "login": { "password": format!("{MARK}login") } } });
    let server = json!({ "secrets": { "password": format!("{MARK}administrator") }, "ports": {}, "shares": shares });
    let launch = json!({ "image": "debian/13", "remote": format!("https://trial:{MARK}images@images.invalid") });
    let guest = json!({ "id": "machine:guest", "capacity": { "incus.machine": { "endpoint": { "unix": "/run/incus.socket" }, "project": "trial", "launch": launch } } });
    let endpoint = |name: &str| format!("https://trial:{MARK}{name}@{name}.invalid/?token={MARK}{name}-query");
    let declared = json!({
        "id": "environment:production",
        "machines": [guest],
        "secrets": { "application": { "openBao": { "endpoint": endpoint("vault"), "mount": "kv", "path": "shop" } } },
        "monitoring": { "heartbeat": { "endpoint": endpoint("heartbeat"), "every": "1m" } },
        "collection": { "store": { "on": "machine:guest", "listen": "127.0.0.1:4318", "endpoint": endpoint("store") } },
        "receivers": [{ "name": "ops", "transport": { "alertWebhook": { "endpoint": endpoint("webhook") } } }],
        "objectives": [{ "name": "site", "endpoint": endpoint("objective"), "target": 0.99, "window": "1h", "every": "1m" }],
        "overrides": [{ "app": "app:shop", "resources": { "db": { "endpoint": { "fields": { "url": format!("postgres://trial:{MARK}override@db.invalid/shop") }, "owner": "billing" } } } }]
    });
    *state = serde_path_to_error::deserialize(json!({ "release_key": format!("{MARK}release-key"), "services": { "instances": { "main": server } }, "declared": declared }))?;
    let address = "app:shop/database:db".parse::<Address>()?;
    let database = state.records.entry(address.clone()).or_default();
    database.intend(&address, Action::Create, json!({ "name": "shop_db" }), Value::Null, None)?;
    database.complete(Outputs::default().with_secret("password", format!("{MARK}output").into()));
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn only_config_and_the_requested_program_print_their_inputs() -> Outcome {
    let (peer, _refusing) = refusing(StatusCode::FORBIDDEN).await?;
    let document = declared(&peer, false);
    let project = Project::declaring(&document)?;
    project.update_state("production", recorded).await?;
    let capture = |arguments: &[&str]| CommandOutput::capture(project.engine(arguments).envs(supplied(&peer)));
    let config = capture(&["config"])?;
    let program = capture(&["exec", "app:web", "--", "printenv", "ZIRBANA_STRIPE_KEY"])?;
    let text = capture(&["state", "inspect", "production"])?;
    let json = capture(&["state", "inspect", "production", "--json"])?;
    for (answer, expected) in [(&config, marked(document.to_string().as_bytes())), (&program, BTreeSet::from(["stripe".to_owned()])), (&text, BTreeSet::new()), (&json, BTreeSet::new())] {
        assert_eq!((answer.status, marked(answer.stdout.as_bytes()), marked(answer.stderr.as_bytes())), (Ok(ExitCode::Ok), expected, BTreeSet::new()), "{answer:?}");
    }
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

#[tokio::test]
async fn a_rotation_that_ends_former_logins_goes_on_without_addresses_and_is_neither_replaced_nor_withdrawn() -> Result<(), Box<dyn Error>> {
    #[derive(Debug, Deserialize)]
    #[serde(tag = "kind", content = "value", rename_all = "camelCase")]
    enum Report {
        Rotated(Rotated),
    }

    let project = Project::declaring(&json!({ "environments": [{ "id": "environment:production", "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } }] }] }))?;
    let machine = "machine:web".parse::<Address>()?;
    let id = Uuid::new_v4();
    let retiring = json!({ "rotation": {
        "id": id, "phase": Phase::Retiring, "requested": [&machine], "addresses": [&machine], "apps": [],
        "services": [], "machines": {}, "unsupported": { (machine.to_string()): "the former login is shared" }
    } });
    let recording = project.update_state("production", |state| {
        *state = serde_path_to_error::deserialize(retiring)?;
        Ok(())
    });
    recording.await?;
    let other = project.invoke::<Report>("rotate", json!({ "environment": "production", "addresses": ["machine:api"] }))?;
    assert_matches!(other, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, partial: None, .. }) });
    let withdrawn = project.invoke::<Report>("rotate", json!({ "environment": "production", "withdraw": true, "apply": true }))?;
    assert_matches!(withdrawn, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, partial: None, .. }) });
    let continued = project.invoke::<Report>("rotate", json!({ "environment": "production", "apply": true }))?;
    assert_matches!(&continued, OperationResult::Failed { failure: deref!(Failure { partial: Some(Report::Rotated(receipt)), .. }) } if receipt.id == id && receipt.phase == Phase::Complete && receipt.unsupported.contains_key(&machine));
    Ok(())
}

#[test]
fn one_secret_in_two_checkouts_has_no_digest_in_common() -> io::Result<()> {
    let digests = || {
        let project = Project::declaring(&guessable())?;
        let planned = CommandOutput::capture(&mut project.engine(&["plan", "--json"]))?;
        let plan = parse_json(&planned.stdout)?;
        let changes = plan.get("changes").and_then(Value::as_array).into_iter().flatten();
        let work = changes.filter(|change| change["address"] == "container:cache").find_map(|change| change.pointer("/work/environment"));
        Fingerprint::deserialize(work.ok_or_else(|| io::Error::other(planned.stdout))?).map_err(io::Error::other)
    };
    assert_ne!(digests()?, digests()?, "whoever reads a report can try each value until its digest fits");
    Ok(())
}

#[test]
fn two_saved_plans_of_one_definition_have_no_digest_of_it_in_common() -> io::Result<()> {
    let digest = || {
        let project = Project::declaring(&guessable())?;
        let planned = CommandOutput::capture(&mut project.engine(&["plan", "production", "--out", "release.json"]))?;
        let saved = parse_json(&fs_err::read_to_string(project.path("release.json"))?)?;
        Fingerprint::deserialize(saved.pointer("/plan/deployment/definition").ok_or_else(|| io::Error::other(planned.stderr))?).map_err(io::Error::other)
    };
    assert_ne!(digest()?, digest()?, "whoever knows the rest of the definition can try each value until the digest fits");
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
#[case::duty_of_a_service(json!({}), &["internal", "maintain", "--help"])]
fn refusals_and_help_never_reproduce_secret_inputs(#[case] declared: Value, #[case] arguments: &[&str]) -> io::Result<()> {
    let project = Project::declaring(&declared)?;
    let mut command = match arguments {
        ["telemetry", request @ ..] => project.probing(request.iter().copied()),
        _ => project.engine(arguments),
    };
    let answer = CommandOutput::capture(command.env("ZIRBANA_MAINTENANCE", "confidential-word"))?;
    let printed = [answer.stdout.as_str(), &answer.stderr].concat();
    assert_eq!((answer.status.map(|code| code == ExitCode::Ok), marked(printed.as_bytes())), (Ok(arguments.contains(&"--help")), BTreeSet::new()), "{printed}");
    Ok(())
}

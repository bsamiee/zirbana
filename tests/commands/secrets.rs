use std::collections::{BTreeMap, BTreeSet};
use std::process::Output;
use std::{io, sync::OnceLock};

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
use walkdir::{WalkDir, os::unix::PermissionsExt};
use zirbana::decoding::read;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana_accounts_tests::{Answers, Cloud, Outcome, online, reply};
use zirbana_declarations::{
    Backend, Binding, ExternalEndpoint, ExternalEndpointFields, Heartbeat, Process, ResourceKind, S3Compatible, SecretSources, Unnamed, alert, alert_receiver, alert_webhook, app, aws, backend,
    backups, collection, container, daemon, digitalocean, environment, google, hostinger, image, incus, instance, local, machine, monitoring, node, objective, observation_store, open_bao, override_,
    postgres, postgres_store, probe, s3_compatible, scrape, sealed_file, secret, ssh, tailscale, telemetry,
};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::logins::{Credential, Login, PasswordLogin, Phase, Renewal};
use zirbana_deployment::state::record::Instance;
use zirbana_deployment::state::work::Secrets;
use zirbana_deployment::state::work::registration::{Daemon, Executable, Program, Registration};
use zirbana_faults::wire::served;
use zirbana_provisioning::{outputs::Outputs, record};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Service, ServiceId};
use zirbana_state::records::Fingerprint;
use zirbana_state::{Sealed, StateKey};

use super::{Invocation, Project, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const MARK: &str = "confidential-";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn marked(bytes: &[u8]) -> BTreeSet<String> {
    let text = String::from_utf8_lossy(bytes).replace(&login(), &format!("{MARK}registry")).replace(root_key(), &format!("{MARK}root-key"));
    text.split(MARK).skip(1).map(|rest| rest.chars().take_while(|letter| matches!(letter, 'a'..='z' | '-')).collect()).collect()
}

fn printed(output: &Output) -> [BTreeSet<String>; 2] { [&output.stdout, &output.stderr].map(|stream| marked(stream)) }

async fn refuses_without_a_secret(command: &mut Command, status: ExitCode) -> Outcome {
    let output = command.within(WITHIN).await?;
    assert_eq!((ExitCode::try_from(output.status)?, printed(&output)), (status, [BTreeSet::new(), BTreeSet::new()]), "{output:?}");
    Ok(())
}

fn saved_plan(project: &Project) -> Outcome<Value> {
    let file = read::<Value>(&fs_err::read(project.path("release.json"))?)?;
    let (_, plan) = Sealed::<(Value, Value)>::deserialize(file.get("plan").ok_or("the file holds no plan")?)?.open(None)?;
    Ok(plan)
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [CREDENTIALS]

fn login() -> String { STANDARD.encode(format!("trial:{MARK}registry")) }

fn root_key() -> &'static str {
    static KEY: OnceLock<String> = OnceLock::new();
    KEY.get_or_init(|| StateKey::generate().expose_secret().trim().to_owned())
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
    let account = json!({ "type": "service_account", "project_id": "trial", "client_email": "trial@example.com", "private_key_id": "trial", "private_key": format!("{MARK}google") });
    plain.into_iter().chain(secrets.map(|(name, place)| (name, format!("{MARK}{place}")))).chain([
        ("DOCKER_AUTH_CONFIG", json!({ "auths": { (peer): { "auth": login() } } }).to_string()),
        ("GOOGLE_SERVICE_ACCOUNT_JSON", account.to_string()),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", format!("http://{peer}")),
        ("OTEL_EXPORTER_OTLP_HEADERS", format!("authorization={MARK}exporter")),
        ("ZIRBANA_ROOT_KEY", root_key().to_owned()),
    ])
}

// --- [PEERS]

async fn refusing(status: StatusCode) -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let code = status.canonical_reason().unwrap_or(status.as_str()).replace(' ', "");
    let router = Router::new().fallback(async move |request: extract::Request| {
        let headers = request.headers().iter().format_with("\n", |(name, value), out| out(&format_args!("{name}: {}", String::from_utf8_lossy(value.as_bytes()))));
        (status, format!("<Error><Code>{code}</Code><Message><![CDATA[{} {}\n{headers}]]></Message></Error>", request.method(), request.uri()))
    });
    let (endpoint, serving) = served(router).await?;
    Ok((endpoint.replace("http://", ""), serving))
}

// --- [DEFINITIONS]

fn store(peer: &str, bucket: &str) -> S3Compatible { s3_compatible(bucket, format!("http://{peer}"), "here") }

fn declared(peer: &str) -> Backend {
    let pinned = |name: &str| format!("{peer}/{name}@sha256:{}", "0".repeat(64));
    let cache = |place: &str| container("cache", pinned("cache")).env("TOKEN", format!("{MARK}{place}"));
    let web = app("web", node("./web")).settings("stripeKey", secret(Unnamed)).processes("web", Process::new().entry(["node", "server.ts"]));
    let shop = app("shop", image(pinned("shop"))).processes("serve", Process::new().entry(["serve"])).resources("db", postgres());
    let machines = [
        machine("web", ssh("127.0.0.1").port(1)),
        machine("aws", aws::ec2("c8g.large", "us-west-2")),
        machine("edge", digitalocean::droplet("s-1vcpu-1gb").region("nyc3")),
        machine("google", google::compute("trial", "us-west1-a", "e2-small")),
        machine("vps", hostinger::vps("KVM 2")),
    ];
    let production = environment("production")
        .machines(machines)
        .containers(cache("container"))
        .instances(instance(ResourceKind::Postgres, "main").serves(&shop))
        .daemons(daemon("sync", ["/bin/sh", "-c", "exit"]).env("TOKEN", format!("{MARK}daemon")))
        .backup(backups(store(peer, "archives")))
        .prometheus(scrape(format!("http://trial:{MARK}scrape@{peer}/metrics?token={MARK}scrape-query"), "web"))
        .alerts(alert("disk=above:0.9:10m:3m", "system.filesystem.utilization"));
    backend("tools")
        .mesh(tailscale::tailnet("example.org"))
        .telemetry(telemetry(format!("http://trial:{MARK}collector@{peer}")).headers("x-api-key", "OTLP_API_KEY"))
        .apps([web, shop])
        .local(local().containers(cache("local-container")))
        .environments(production)
}

fn recorded() -> Outcome<Snapshot> {
    let object = json!({ "instance": "main", "share": "shop_db", "content": { "database": "shop_db" }, "has_certificate": false });
    let granted = json!({ "database": { "login": { "user": "login", "password": format!("{MARK}grant") }, "reader": null, "pool": null } });
    let lent = json!({ "generation": Uuid::nil(), "server": object, "credential": granted, "readers": null, "stage": { "active": { "copies": 1, "reservedConnections": 1 } } });
    let terms = json!({ "access": "read", "fields": [] });
    let lease = json!({ "identity": Uuid::max(), "rotation": null, "terms": terms, "permit": "offered", "uses": [], "hosts": [], "logins": [lent] });
    let grants = json!([[["app:shop/database:db", Uuid::nil(), "billing/production"], lease]]);
    let mut state = serde_path_to_error::deserialize::<_, Snapshot>(json!({ "release_key": format!("{MARK}release-key"), "grants": grants }))?;

    let endpoint = |name: &str| format!("https://trial:{MARK}{name}@{name}.invalid/?token={MARK}{name}-query");
    let launch = incus::Launch::new("debian/13").remote(format!("https://trial:{MARK}images@images.invalid"));
    let guest = machine("guest", incus::machine(incus::Endpoint::unix("/run/incus.socket"), "trial").launch(launch));
    let elsewhere = ExternalEndpoint::new(ExternalEndpointFields::new().url(format!("postgres://trial:{MARK}override@db.invalid/shop")), "billing");
    let production = environment("production")
        .machines(&guest)
        .secrets(SecretSources::new().application(open_bao(endpoint("vault"), "kv", "shop")))
        .monitoring(monitoring().heartbeat(Heartbeat::new(endpoint("heartbeat"), "1m")))
        .collection(collection().stores(observation_store(&guest, "127.0.0.1:4318", endpoint("store"))))
        .receivers(alert_receiver("ops", alert_webhook(endpoint("webhook"))))
        .objectives(objective("site", probe(endpoint("objective"), "1m"), 0.99, "1h"))
        .overrides(override_(app("shop", node("./shop"))).resources("db", Binding::endpoint(elsewhere)));
    state.declared = Some(Box::new(Environment::deserialize(production.document()?)?));

    let credential = |name: &str| Credential::Password(PasswordLogin { user: name.to_owned(), password: SecretString::from(format!("{MARK}{name}")).into() });
    let next = Some(Renewal { credential: credential("rotated"), generation: Uuid::nil(), phase: Phase::Moving, owners: ["app:shop/database:db".parse()?].into(), .. });
    let server = Instance {
        administrator: Some(Login::new(credential("administrator"))),
        encryption_key: Some(SecretString::from(format!("{MARK}key")).into()),
        logins: [("shop_db".to_owned(), Login { next, ..Login::new(credential("login")) })].into(),
        ..
    };
    state.services.instances.insert(literal!(Name, "main").into(), server);

    let environment = BTreeMap::from([("TOKEN".to_owned(), format!("{MARK}command"))]);
    let service = Service { id: ServiceId::new("sync".to_owned(), Scope::User), program: "/bin/sh".to_owned(), environment, .. };
    let executable = Executable::Daemon(Box::new(Daemon { service, program: Program::Installed }));
    let registration = Registration { registered: Timestamp::UNIX_EPOCH, credentials: BTreeSet::new(), target: None, schedule: None, timeout: None, executable };
    let completed = record::State::Completed { at: Timestamp::UNIX_EPOCH, outputs: Outputs::default().with_secrets(Secrets::Process(Some(registration))) };
    state.place(&"app:shop/database:db".parse()?, record::Request { state: completed, ..record::Request::completed((), ()) });
    Ok(state)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OUTPUTS]

#[tokio::test]
async fn only_config_and_the_requested_program_print_their_inputs() -> Outcome {
    const PEER: &str = "peer.invalid:1";
    let declared = declared(PEER);
    let project = Project::declaring(&declared)?;
    let snapshot = recorded()?;
    project.update_state("production", |state| *state = snapshot).await?;
    let asked = async |arguments: &[&str]| project.engine(arguments).envs(supplied(PEER)).within(WITHIN).await;
    let inspect = ["state", "inspect", "production", "--json"];
    let answers = [asked(&["config"]).await?, asked(&["exec", "app:web", "--", "printenv", "ZIRBANA_STRIPE_KEY"]).await?, asked(&inspect[..3]).await?, asked(&inspect).await?];
    let expected = [marked(declared.document()?.to_string().as_bytes()), ["stripe".to_owned()].into(), BTreeSet::new(), BTreeSet::new()];
    assert_eq!(answers.each_ref().map(|answer| (answer.status.success(), printed(answer))), expected.map(|inputs| (true, [inputs, BTreeSet::new()])), "{answers:?}");
    let [.., inspected] = &answers;
    assert!(read::<Value>(&inspected.stdout)?["state"]["contents"]["declared"].is_object(), "the inspection shows the recorded environment");
    Ok(())
}

// --- [REFUSALS]

#[tokio::test]
async fn a_failed_probe_keeps_credentials_out_of_its_report_and_history() -> Outcome {
    let ((peer, _refusing), project) = (refusing(StatusCode::FORBIDDEN).await?, Project::new(&[])?);
    for peer in [peer.as_str(), "127.0.0.1:1"] {
        let (endpoint, header) = (format!("http://trial:{MARK}password@{peer}/?token={MARK}query"), format!("authorization:{MARK}header"));
        let probe = ["probe", &endpoint, "--header", &header, "--history", "observations.sqlite3", "--json"];
        refuses_without_a_secret(&mut project.probing(&probe), ExitCode::Unavailable).await?;
    }
    assert_eq!(marked(&fs_err::read(project.path("observations.sqlite3"))?), BTreeSet::new());
    Ok(())
}

#[test]
fn a_supplier_refusal_cannot_copy_credentials_into_a_plan_or_its_diagnostics() -> Outcome {
    let echoing = Answers(|_| None).answering(usize::MAX, |request| {
        let mut echoed = request.clone();
        echoed.headers_mut().remove(AUTHORIZATION);
        Some(reply(StatusCode::FORBIDDEN, format!("{echoed:?}")))
    });
    online(echoing.in_real_time(), async |internet| {
        let (peer, _refusing) = refusing(StatusCode::FORBIDDEN).await?;
        let project = Project::declaring(&declared(&peer))?;
        let output = project.engine(&["plan", "production", "--out", "plan.json", "--json"]).envs(supplied(&peer)).within(WITHIN).await?;
        assert!(internet.connections() > 0 && ExitCode::try_from(output.status)? != ExitCode::Usage, "{output:?}");
        assert_eq!(printed(&output), [BTreeSet::new(), BTreeSet::new()]);
        let written = [&project.folder, &project.home].into_iter().flat_map(WalkDir::new).filter_ok(|entry| entry.file_type().is_file() && entry.file_name() != "backend.json");
        let shared = written.filter_map_ok(|file| {
            let is_private = file.path().starts_with(&project.home) && file.metadata().is_ok_and(|held| held.permissions().mode() % 0o100 == 0);
            (!is_private).then(|| file.into_path())
        });
        for file in shared {
            let file = file?;
            assert_eq!(marked(&fs_err::read(&file)?), BTreeSet::new(), "the plan wrote a secret to {}", file.display());
        }
        Ok(())
    })
}

#[rstest]
#[case::state(|peer: &str| declared(peer).state(store(peer, "state")), &["state", "inspect", "production"])]
#[case::archives(declared, &["backup", "list", "production"])]
#[tokio::test]
async fn a_store_refusal_keeps_its_class_without_echoing_the_token(#[case] declared: fn(&str) -> Backend, #[case] arguments: &[&str]) -> Outcome {
    let (peer, _refusing) = refusing(StatusCode::BAD_REQUEST).await?;
    let project = Project::declaring(&declared(&peer))?;
    refuses_without_a_secret(project.engine(arguments).envs(supplied(&peer)), ExitCode::DataErr).await
}

#[tokio::test]
async fn a_refused_role_login_repeats_no_token_in_the_log_a_command_starts_with() -> Outcome {
    let (peer, _refusing) = refusing(StatusCode::FORBIDDEN).await?;
    let project = Project::declaring(&backend("tools").state(aws::s3("studio").region("us-west-2")))?;
    let login = format!(
        "[default]\nrole_arn = arn:aws:iam::123456789012:role/trial\nsource_profile = base\n[profile base]\naws_access_key_id = trial\naws_secret_access_key = {MARK}source\n\
            aws_session_token = {MARK}source-session\n"
    );
    fs_err::create_dir_all(project.home.path().join(".aws"))?;
    fs_err::write(project.home.path().join(".aws/config"), login)?;
    let variables = [("AWS_ENDPOINT_URL_STS", format!("http://{peer}")), ("ZIRBANA_ROOT_KEY", root_key().to_owned())];
    refuses_without_a_secret(project.engine(&["state", "inspect", "production"]).envs(variables), ExitCode::NoPerm).await
}

#[rstest]
#[case::store_address(backend("tools").state(s3_compatible("journal", "http://trial:confidential-word@state.invalid", "here")), &["state", "inspect", "production"])]
#[case::store_url(backend("tools").state(postgres_store("postgresql://trial:confidential-word/x@state.invalid/studio")), &["plan"])]
#[case::login_in_a_repository(backend("tools").registry("trial:confidential-word@registry.invalid/shop"), &["plan"])]
#[case::secret_in_place_of_its_reference(backend("tools").apps(app("web", node("./web")).processes("web", Process::new().env("TOKEN", secret("confidential-word")))), &["plan"])]
#[case::variable_no_process_can_hold(backend("tools").local(local().containers(container("cache", "busybox").env("TOKEN", "confidential-word\0"))), &["plan"])]
#[case::store_in_an_argument(backend("tools"), &["state", "move", "--to", r#"{"postgresStore":{"url":"postgresql://trial:confidential-word@state.invalid/studio"}}"#])]
#[case::header_without_a_name(backend("tools"), &["telemetry", "probe", "http://127.0.0.1:1", "--header", "confidential-word"])]
#[case::endpoint(backend("tools"), &["telemetry", "probe", "http://trial:confidential-word@127.0.0.1:99999"])]
#[case::webhook(backend("tools"), &["telemetry", "slo", "pages", "--target", "0.9", "--webhook", "http://127.0.0.1:99999/confidential-word"])]
#[tokio::test]
async fn refusals_never_reproduce_secret_inputs(#[case] declared: Backend, #[case] arguments: &[&str]) -> Outcome {
    let project = Project::declaring(&declared)?;
    let mut command = match arguments {
        ["telemetry", request @ ..] => project.probing(request),
        _ => project.engine(arguments),
    };
    let output = command.within(WITHIN).await?;
    assert_eq!((output.status.success(), printed(&output)), (false, [BTreeSet::new(), BTreeSet::new()]), "{output:?}");
    Ok(())
}

// --- [PLANS]

#[rstest]
#[case::before_the_first_apply(|| Outcome::Ok(Snapshot::default()))]
#[case::beside_the_key_of_the_state(recorded)]
#[tokio::test]
async fn a_saved_plan_without_exporters_applies_without_opening_the_application_source(#[case] recorded: fn() -> Outcome<Snapshot>) -> Outcome {
    let declared = backend("tools")
        .secrets(SecretSources::new().application(sealed_file("app.age", "APP_IDENTITY")))
        .telemetry(telemetry("https://collector.example.org").headers("authorization", "OTLP_TOKEN"))
        .environments(environment("production"));
    let project = Project::declaring(&declared)?;
    let snapshot = recorded()?;
    project.update_state("production", |state| *state = snapshot).await?;
    let planned = project.engine(&["plan", "production", "--json", "--out", "release.json"]).text().await?;
    assert_eq!([planned, saved_plan(&project)?.to_string()].map(|shown| marked(shown.as_bytes())), [BTreeSet::new(), BTreeSet::new()]);
    project.engine(&["apply", "--plan", "release.json"]).report().await?.whole()
}

#[tokio::test]
async fn whoever_reads_two_reports_cannot_match_a_guessed_value_against_a_digest() -> Outcome {
    let declared = backend("tools").local(local().containers(container("cache", "busybox:1.37.0").env("TOKEN", "guess"))).environments(environment("production"));
    let digests = async || -> Outcome<BTreeSet<(&'static str, Fingerprint)>> {
        let project = Project::declaring(&declared)?;
        let planned = project.engine(&["plan"]).answer::<Value>().await?;
        let mut changes = planned["changes"].as_array().into_iter().flatten();
        let secret = changes.find_map(|change| change.pointer("/work/program/environment").filter(|_| change["address"] == "container:cache"));
        project.engine(&["plan", "production", "--out", "release.json"]).text().await?;
        let saved = saved_plan(&project)?;
        let held = [("secret of a container", secret), ("definition of a saved plan", saved.pointer("/deployment/definition"))];
        held.into_iter().map(|(subject, digest)| Ok((subject, Fingerprint::deserialize(digest.ok_or_else(|| format!("no digest of the {subject} in {planned} or {saved}"))?)?))).collect()
    };
    assert_eq!(&digests().await? & &digests().await?, BTreeSet::new(), "digests that two checkouts of one definition share");
    Ok(())
}

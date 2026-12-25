use core::error::Error;
use core::net::SocketAddr;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use itertools::Itertools;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use walkdir::WalkDir;
use zirbana::reference::LOCAL;
use zirbana_deployment::state::Snapshot;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_state::StateKey;

use super::mcp::Client;
use super::{Answer, Project, answering, parsed};
use super::{Answer, Project, answering};

// --- [VALUES] --------------------------------------------------------------------------

const MARK: &str = "confidential-";

const PROBED: [&str; 8] = ["--name", "cart", "--location", "office", "--namespace", "tools", "--environment", "production"];

const REQUESTS: [(&str, &[&str]); 30] = [
    ("apply", &["production"]),
    ("backup create", &["production"]),
    ("backup list", &["production"]),
    ("backup test", &["production", "main", "shop_db"]),
    ("config", &[]),
    ("connect", &["machine:web", "production"]),
    ("cost", &["production"]),
    ("daemon restart", &["daemon:sync", "production"]),
    ("daemon status", &["daemon:sync", "production"]),
    ("delivery", &["--repository", "trial/shop", "--environment", "production"]),
    ("destroy", &["production", "--workloads", "--out", "destroy.json"]),
    ("exec", &["app:web", "--", "printenv", "ZIRBANA_STRIPE_KEY"]),
    ("generate", &[]),
    ("logs", &["app:shop", "production"]),
    ("metrics", &["production", "--retain", "--otlp"]),
    ("plan", &["production", "--out", "plan.json"]),
    ("rollback", &["production", "--out", "rollback.json"]),
    ("state adopt", &["production", "machine:web"]),
    ("state history", &["production"]),
    ("state inspect", &["production"]),
    ("state move", &["--to", r#"{"postgresStore":{"url":"postgresql://trial@127.0.0.1:1/state"}}"#]),
    ("state repair", &["production"]),
    ("state settle", &["production", "0c9f6d0e-5f0e-4a0b-9d0e-3f8d2c7b1a55", "--absent"]),
    ("state share", &["readers.txt"]),
    ("state unlock", &["production"]),
    ("telemetry probe", &["http://trial:confidential-password@127.0.0.1:1/?token=confidential-query", "--header", "authorization:confidential-header"]),
    ("telemetry query", &[]),
    ("telemetry releases", &["production", "--otlp"]),
    ("telemetry retention", &[]),
    ("telemetry slo", &["--target", "0.9", "--alert", "fast=0.02:5m:1h", "--webhook", "http://127.0.0.1:1/confidential-webhook"]),
];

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
        "telemetry": { "endpoint": format!("http://trial:{MARK}collector@{peer}") },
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
            "prometheus": [{ "endpoint": format!("http://{peer}/metrics"), "service": "web" }]
        }]
    });
    if let Some(members) = document.as_object_mut().filter(|_| state.as_bool() == Some(true)) {
        members.insert("state".to_owned(), store("state"));
    }
    document
}

fn supplied(peer: SocketAddr) -> impl Iterator<Item = (&'static str, String)> {
    let address = format!("http://{peer}");
    let plain = [("AWS_ACCESS_KEY_ID", "trial"), ("S3_ACCESS_KEY_ID", "trial"), ("HTTPS_PROXY", "http://127.0.0.1:1"), ("ZIRBANA_LOG", "trace")].map(|(name, value)| (name, value.to_owned()));
    let addresses = ["AWS_ENDPOINT_URL", "GITHUB_API_URL", "OTEL_EXPORTER_OTLP_ENDPOINT"].map(|name| (name, address.clone()));
    let secrets = [
        ("AWS_SECRET_ACCESS_KEY", "aws"),
        ("DIGITALOCEAN_TOKEN", "digitalocean\n"),
        ("GITHUB_TOKEN", "github"),
        ("HOSTINGER_API_TOKEN", "hostinger\n"),
        ("PGPASSWORD", "store"),
        ("S3_SECRET_ACCESS_KEY", "archives"),
        ("TAILSCALE_API_KEY", "tailscale\n"),
        ("ZIRBANA_APP_WEB__STRIPE_KEY", "stripe"),
        ("ZIRBANA_MACHINE_WEB_KEY", "machine"),
    ];
    let secrets = secrets.map(|(name, place)| (name, format!("{MARK}{place}")));
    let account = json!({ "type": "service_account", "project_id": "trial", "client_email": "trial@example.com", "private_key_id": "trial", "private_key": format!("{MARK}google") });
    let documents = [("DOCKER_AUTH_CONFIG", json!({ "auths": { peer.to_string(): { "auth": login() } } })), ("GOOGLE_SERVICE_ACCOUNT_JSON", account)];
    let documents = documents.map(|(name, document)| (name, document.to_string()));
    plain.into_iter().chain(addresses).chain(secrets).chain(documents).chain([("OTEL_EXPORTER_OTLP_HEADERS", format!("authorization={MARK}exporter")), ("ZIRBANA_ROOT_KEY", root_key().to_owned())])
}

fn recorded(state: &mut Snapshot) -> Result<(), Box<dyn Error>> {
    let shares = json!({ "shop_db": { "login": { "password": format!("{MARK}login") } } });
    let server = json!({ "secrets": { "password": format!("{MARK}administrator") }, "ports": {}, "shares": shares });
    *state = serde_path_to_error::deserialize(json!({ "release_key": format!("{MARK}release-key"), "services": { "instances": { "main": server } } }))?;
    let database = state.records.entry("app:shop/database:db".parse()?).or_default();
    database.intend(Action::Create, json!({ "name": "shop_db" }), Value::Null);
    database.complete(Outputs::default().with_secret("password", format!("{MARK}output").into()));
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::files_of_this_computer(false)]
#[case::shared_store(true)]
fn a_secret_leaves_only_through_the_state_and_a_command_that_asks_for_it(#[case] is_shared: bool) -> Result<(), Box<dyn Error>> {
    let peer = answering("403 Forbidden")?;
    let document = declared(peer, &is_shared.into());
    let reports = REQUESTS.into_iter().filter(|(name, _)| !["config", "connect", "exec", "logs"].contains(name)).map(|asked| (asked, Some("--json")));
    let started = REQUESTS.into_iter().map(|asked| (asked, None)).chain(reports).map(|((name, arguments), form)| {
        let project = Project::declaring(&format!("...{document}"))?;
        fs_err::write(project.path("readers.txt"), format!("{MARK}reader"))?;
        if !is_shared {
            project.record("production", recorded)?;
            project.record(LOCAL, recorded)?;
        }
        let written = NamedTempFile::new()?;
        let mut command = project.engine(&name.split(' ').collect::<Vec<_>>());
        command.args(form).args(PROBED.iter().filter(|_| ["telemetry probe", "telemetry slo"].contains(&name))).args(arguments).envs(supplied(peer)).env("ZIRBANA_TIMEOUT", "4s");
        let output = written.reopen()?;
        let engine = command.stdout(output.try_clone()?).stderr(output).spawn()?;
        Ok::<_, Box<dyn Error>>((name, project, written, engine))
    });
    let started = started.collect::<Vec<_>>();
    let stated = marked(document.to_string().as_bytes());
    let mut leaks = BTreeMap::new();
    for running in started {
        let (name, project, written, mut engine) = running?;
        assert_ne!(engine.wait()?.code(), Some(64), "`{name}` was asked as nobody can ask it: {}", fs_err::read_to_string(written.path())?);
        let asked = match name {
            "config" => stated.clone(),
            "exec" => BTreeSet::from(["stripe".to_owned()]),
            _ => BTreeSet::new(),
        };
        let printed = marked(&fs_err::read(written.path())?).symmetric_difference(&asked).cloned().collect::<BTreeSet<_>>();
        let files = [&project.folder, &project.home].into_iter().flat_map(WalkDir::new).filter_ok(|entry| entry.file_type().is_file()).map(|entry| {
            let path = entry?.into_path();
            let is_private = fs_err::metadata(&path)?.permissions().mode() % 0o100 == 0;
            let is_kept = (is_private && path.starts_with(&project.home)) || ["backend.ts", "readers.txt"].iter().any(|file| path.ends_with(file));
            Ok::<_, Box<dyn Error>>((path.clone(), if is_kept { BTreeSet::new() } else { marked(&fs_err::read(&path)?) }))
        });
        let exposed = files.collect::<Result<BTreeMap<_, _>, _>>()?.into_values().flatten();
        leaks.entry(name).or_insert_with(BTreeSet::new).extend(printed.into_iter().chain(exposed));
    }
    leaks.retain(|_, places| !places.is_empty());
    assert_eq!(leaks, BTreeMap::new(), "each request with the places whose secret it printed or saved");
    Ok(())
}

#[test]
fn every_tool_is_asked_with_secrets() -> io::Result<()> {
    let listed = Client::start(&Project::declaring("")?)?.request("tools/list", &json!({}))?;
    let tools = listed.pointer("/result/tools").and_then(Value::as_array).into_iter().flatten().filter_map(|tool| tool.get("name")?.as_str());
    assert_eq!(tools.map(str::to_owned).collect::<BTreeSet<_>>(), REQUESTS.map(|(name, _)| name.replace(' ', "-")).into());
    Ok(())
}

#[rstest]
#[case::before_the_first_apply(false)]
#[case::beside_the_key_of_the_state(true)]
fn a_saved_plan_without_readers_holds_no_recorded_secret_and_applies(#[case] is_recorded: bool) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(r#"environments: [{ id: "environment:production" }]"#)?;
    is_recorded.then(|| project.record("production", recorded)).transpose()?;
    let planned = Answer::of(&mut project.engine(&["plan", "production", "--json", "--out", "release.json"]))?;
    assert_eq!((planned.status, marked(planned.stdout.as_bytes()), marked(&fs_err::read(project.path("release.json"))?)), (Some(0), BTreeSet::new(), BTreeSet::new()), "{}", planned.stderr);
    let applied = Answer::of(&mut project.engine(&["apply", "--plan", "release.json"]))?;
    assert_eq!(applied.status, Some(0), "{}", applied.stderr);
    Ok(())
}

#[test]
fn one_secret_in_two_checkouts_has_no_digest_in_common() -> io::Result<()> {
    let digests = || {
        let project = Project::declaring(r#"local: { containers: [{ id: "container:cache", image: "busybox:1.37.0", env: { TOKEN: "guess" } }] }"#)?;
        let planned = Answer::of(&mut project.engine(&["plan", "--json"]))?;
        let changes = parsed(&planned.stdout)?.get("changes").and_then(Value::as_array).cloned().unwrap_or_default();
        let work = changes.iter().find(|change| change.get("address").and_then(Value::as_str) == Some("container:cache")).and_then(|change| change.get("work"));
        work.map(Value::to_string).ok_or_else(|| io::Error::other(planned.stdout.clone()))
    };
    assert_ne!(digests()?, digests()?, "whoever reads a report can try each value until its digest fits");
    Ok(())
}

#[rstest]
#[case::store_address(
    json!({ "state": { "s3Compatible": { "bucket": "journal", "endpoint": "http://trial:confidential-word@state.invalid", "region": "here" } } }),
    &["state", "inspect", "production"],
    "journal"
)]
fn what_is_refused_or_explained_names_the_place_of_a_secret_and_never_its_value(#[case] declared: Value, #[case] arguments: &[&str], #[case] place: &str) -> io::Result<()> {
    let project = Project::declaring(&format!("...{declared}"))?;
    let answer = Answer::of(project.engine(arguments).args(PROBED.iter().filter(|_| arguments.first() == Some(&"telemetry"))).env("ZIRBANA_MAINTENANCE", "confidential-word"))?;
    let printed = [answer.stdout.as_str(), &answer.stderr].concat();
    assert_eq!((printed.contains(place), marked(printed.as_bytes())), (true, BTreeSet::new()), "{printed}");
    Ok(())
}

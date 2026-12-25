use core::error::Error;
use core::net::{Ipv4Addr, SocketAddr};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::{env, io};

use axum::Router;
use axum::http::StatusCode;
use axum::http::header::WWW_AUTHENTICATE;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::time::timeout;
use walkdir::WalkDir;
use zirbana::reference::{Address, LOCAL};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::checkout;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::{Action, Graph, Reason};
use zirbana_state::{Files, Holder, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const BACKEND: &str = "tools";

const MARK: &str = "confidential-";

const CONNECTED: &str = "exec app:web -- printenv ZIRBANA_STRIPE_KEY";

const COMMANDS: [&str; 7] = [CONNECTED, "config", "connect app:shop/database:db", "connect machine:web production", "exec app:shop -- true", "internal maintain --help", "logs app:shop production"];

const REPORTS: [&str; 14] = [
    "apply production",
    "backup create production",
    "backup list production",
    "cost production",
    "daemon status daemon:sync production",
    "delivery promote --repository trial/shop --environment production",
    "destroy production --out removal.json",
    "metrics production --retain --otlp",
    "plan",
    "plan production",
    "rollback production",
    "state inspect production",
    "state repair production",
    "telemetry releases production --otlp",
];

// --- [TYPES] ---------------------------------------------------------------------------

struct Trial {
    root: TempDir,
    home: TempDir,
    variables: Vec<(&'static str, String)>,
}

impl Trial {
    fn new(variables: Vec<(&'static str, String)>) -> io::Result<Self> { Ok(Self { root: TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, home: TempDir::new_in("/tmp")?, variables }) }

    fn define(&self, declared: &Value) -> io::Result<()> {
        let version = env!("CARGO_PKG_VERSION");
        fs_err::write(self.root.path().join("backend.ts"), format!("export default {{ schema: \"{version}\", backend: \"{BACKEND}\", ...{declared} }};\n"))
    }

    fn state(&self, environment: &str) -> Result<PathBuf, Box<dyn Error>> {
        let project = checkout(&BACKEND.parse()?, &fs_err::canonicalize(&self.root)?);
        let held = if environment == LOCAL { Location::Checkout { project: &project.name } } else { Location::Directory(Directory::Store) };
        Ok(EngineHome::User(self.home.path()).path(held))
    }

    async fn record(&self, environment: &str, change: impl FnOnce(&mut Snapshot) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
        let [user, host, program, command] = ["1000", "laptop", "zirbana", "apply"].map(str::to_owned);
        let store = ClaimStore::new(Files::new(self.state(environment)?), &BACKEND.parse()?, None);
        let claim = store.open(&environment.parse()?, Scope::everything(), &Holder { user, host, program, command, started: Timestamp::UNIX_EPOCH }).await?;
        claim.update(change).await?;
        Ok(claim.release().await?)
    }

    async fn run(&self, arguments: &str) -> Result<Output, Box<dyn Error>> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        command.args(arguments.split(' ')).current_dir(&self.root).env_clear().envs(env::var_os("PATH").map(|path| ("PATH", path)));
        command.env("HOME", self.home.path()).env("DOCKER_HOST", format!("unix://{}", self.home.path().join("docker.sock").display()));
        command.env("ZIRBANA_LOG", "trace").envs(self.variables.iter().cloned()).stdin(Stdio::null()).kill_on_drop(true);
        Ok(timeout(Duration::from_secs(60), command.output()).await??)
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn login() -> String { STANDARD.encode(format!("trial:{MARK}registry")) }

fn marked(printed: &[u8]) -> BTreeSet<String> {
    let text = String::from_utf8_lossy(printed).replace(&login(), &format!("{MARK}registry"));
    text.split(MARK).skip(1).map(|rest| rest.chars().take_while(|letter| matches!(letter, 'a'..='z' | '-')).collect()).collect()
}

fn recorded(state: &mut Snapshot) -> Result<(), Box<dyn Error>> {
    let shares = json!({ "shop_db": { "login": { "password": format!("{MARK}login") } }, "media": { "key": { "id": "trial", "secret": format!("{MARK}bucket") } } });
    let server = json!({ "secrets": { "password": format!("{MARK}administrator") }, "ports": {}, "shares": shares });
    *state = serde_path_to_error::deserialize(json!({ "release_key": format!("{MARK}release-key"), "services": { "instances": { "postgres": server } } }))?;
    let database = state.records.entry("app:shop/database:db".parse()?).or_default();
    database.intend(Action::Create, json!({ "name": "shop_db" }), Value::Null);
    database.complete(Outputs::default().with_secret("password", format!("{MARK}output").into()));
    Ok(())
}

fn declared(peer: SocketAddr) -> Value {
    let image = |name: &str| format!("{peer}/{name}@sha256:{}", "0".repeat(64));
    let container = |place: &str| json!({ "id": "container:cache", "image": image("cache"), "env": { "TOKEN": format!("{MARK}{place}") } });
    let machine = |name: &str, capacity: Value| json!({ "id": format!("machine:{name}"), "capacity": capacity });
    json!({
        "network": { "tailscale.tailnet": { "tailnet": "example.org" } },
        "hosted": [{ "cloudflare.objectStorage": {} }],
        "telemetry": { "endpoint": format!("http://trial:{MARK}collector@{peer}") },
        "apps": [
            { "id": "app:web", "source": { "node": { "path": "./web" } }, "settings": { "stripeKey": { "secret": {} } }, "processes": { "web": { "entry": ["node", "server.ts"] } } },
            {
                "id": "app:shop", "source": { "image": { "reference": image("shop") } }, "processes": { "serve": { "entry": ["serve"] } },
                "resources": { "db": { "postgres": {} }, "media": { "bucket": {} } }
            }
        ],
        "local": { "containers": [container("local-container")] },
        "environments": [{
            "id": "environment:production",
            "zone": { "cloudflare.zone": { "id": "zone:example.com" } },
            "machines": [
                machine("web", json!({ "ssh": { "host": "127.0.0.1", "port": 1 } })),
                machine("aws", json!({ "aws.ec2": { "region": "us-west-2", "instanceType": "c8g.large" } })),
                machine("edge", json!({ "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "nyc3" } })),
                machine("google", json!({ "google.compute": { "project": "trial", "zone": "us-west1-a", "machineType": "e2-small" } })),
                machine("incus", json!({ "incus.machine": { "endpoint": { "https": "https://127.0.0.1:1" }, "project": "trial" } })),
                machine("vps", json!({ "hostinger.vps": { "plan": "KVM 2" } }))
            ],
            "containers": [container("container")],
            "daemons": [{ "id": "daemon:sync", "command": ["/bin/sh", "-c", "exit"], "env": { "TOKEN": format!("{MARK}daemon") } }],
            "backup": { "store": { "s3Compatible": { "bucket": "archives", "endpoint": format!("http://{peer}"), "region": "us-east-1" } } },
            "prometheus": [{ "endpoint": format!("http://trial:{MARK}scrape@{peer}/metrics"), "service": "web" }]
        }]
    })
}

fn supplied(peer: SocketAddr) -> Vec<(&'static str, String)> {
    let address = format!("http://{peer}");
    let addresses = ["AWS_ENDPOINT_URL", "GITHUB_API_URL", "R2_ENDPOINT"].map(|name| (name, address.clone()));
    let names = ["AWS_ACCESS_KEY_ID", "R2_ACCESS_KEY_ID", "S3_ACCESS_KEY_ID"].map(|name| (name, "trial".to_owned()));
    let secrets = [
        ("AWS_SECRET_ACCESS_KEY", "aws"),
        ("AWS_SESSION_TOKEN", "aws-session"),
        ("GITHUB_TOKEN", "github"),
        ("INCUS_CLIENT_IDENTITY", "incus"),
        ("R2_SECRET_ACCESS_KEY", "r-two"),
        ("R2_SESSION_TOKEN", "r-two-session"),
        ("S3_SECRET_ACCESS_KEY", "archives"),
        ("S3_SESSION_TOKEN", "archives-session"),
        ("ZIRBANA_APP_WEB__STRIPE_KEY", "stripe"),
        ("ZIRBANA_MACHINE_WEB_KEY", "machine"),
        ("ZIRBANA_ROOT_KEY", "root-key"),
    ];
    let broken = [("CLOUDFLARE_API_TOKEN", "cloudflare"), ("DIGITALOCEAN_TOKEN", "digitalocean"), ("HOSTINGER_API_TOKEN", "hostinger"), ("TAILSCALE_API_KEY", "tailscale")];
    let documents = [
        ("DOCKER_AUTH_CONFIG", json!({ "auths": { peer.to_string(): { "auth": login() } } })),
        (
            "GOOGLE_SERVICE_ACCOUNT_JSON",
            json!({ "type": "service_account", "project_id": "trial", "client_email": "trial@example.com", "private_key_id": "trial", "private_key": format!("{MARK}google") }),
        ),
        ("ZIRBANA_MAINTENANCE", json!({ "relay": [{ "password": format!("{MARK}maintenance") }] })),
    ];
    let secrets = secrets.map(|(name, place)| (name, format!("{MARK}{place}")));
    let broken = broken.map(|(name, place)| (name, format!("{MARK}{place}\n")));
    let documents = documents.map(|(name, document)| (name, document.to_string()));
    addresses.into_iter().chain(names).chain(secrets).chain(broken).chain(documents).chain([("HTTPS_PROXY", "http://127.0.0.1:1".to_owned())]).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_secret_leaves_only_through_the_state_the_declaration_and_a_requested_connection() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let peer = listener.local_addr()?;
    let _serving = tokio::spawn(axum::serve(listener, Router::new().fallback((StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, "Basic realm=\"trial\"")]))).into_future());
    let (trial, declared) = (Trial::new(supplied(peer))?, declared(peer));
    trial.define(&declared)?;
    trial.record("production", recorded).await?;
    trial.record(LOCAL, recorded).await?;

    let store = json!({ "s3Compatible": { "bucket": "state", "endpoint": format!("http://{peer}"), "region": "us-east-1" } });
    let probe = "telemetry probe --name web --location here --namespace tools --environment production";
    let stated = [format!("state move --to {store}"), format!("{probe} --header authorization:{MARK}header http://trial:{MARK}password@{peer}/?token={MARK}query")];
    let reports = REPORTS.into_iter().flat_map(|report| [report.to_owned(), format!("{report} --json")]);
    let printing = stream::iter(reports.chain(COMMANDS.map(str::to_owned)).chain(stated)).map(async |command| {
        let Output { status, stdout, stderr } = trial.run(&command).await?;
        let printed = [stdout, stderr].concat();
        (ExitCode::try_from(status) != Ok(ExitCode::Usage)).ok_or_else(|| format!("{command}: {}", String::from_utf8_lossy(&printed)))?;
        Ok::<_, Box<dyn Error>>((command, marked(&printed)))
    });
    let printed = printing.buffer_unordered(4).try_collect::<BTreeMap<_, _>>().await?;
    let stated = marked(declared.to_string().as_bytes());
    let legitimate = BTreeMap::from([(CONNECTED.to_owned(), BTreeSet::from(["stripe".to_owned()])), ("config".to_owned(), stated.clone())]);
    assert_eq!(printed.into_iter().filter(|(_, places)| !places.is_empty()).collect::<BTreeMap<_, _>>(), legitimate, "the places whose secret a command printed");

    let states = [trial.state("production")?, trial.state(LOCAL)?].map(|folder| folder.join(BACKEND));
    let files = [&trial.root, &trial.home].into_iter().flat_map(WalkDir::new).filter_ok(|entry| entry.file_type().is_file()).map(|entry| {
        let path = entry?.into_path();
        let is_private = fs_err::metadata(&path)?.permissions().mode() % 0o100 == 0;
        Ok::<_, Box<dyn Error>>((is_private && states.iter().any(|state| path.starts_with(state)), marked(&fs_err::read(&path)?), path))
    });
    let (held, exposed) = files.filter_ok(|(_, places, _)| !places.is_empty()).process_results(|files| files.partition::<Vec<_>, _>(|(is_state, ..)| *is_state))?;
    let exposed = exposed.into_iter().map(|(_, places, path)| (path, places)).collect::<BTreeMap<_, _>>();
    assert_eq!(exposed, BTreeMap::from([(trial.root.path().join("backend.ts"), stated)]), "the files beside the state that hold a secret");
    let held = held.into_iter().flat_map(|(_, places, _)| places).collect::<BTreeSet<_>>();
    assert_eq!(held, BTreeSet::from(["administrator", "bucket", "login", "output", "release-key"].map(str::to_owned)), "the state keeps what it recorded");
    Ok(())
}

#[tokio::test]
async fn a_saved_plan_without_readers_holds_no_recorded_secret() -> Result<(), Box<dyn Error>> {
    let trial = Trial::new(Vec::new())?;
    trial.define(&json!({ "environments": [{ "id": "environment:production" }] }))?;
    trial.record("production", recorded).await?;
    let Output { status, stdout, stderr } = trial.run("plan production --json --out release.json").await?;
    let saved = fs_err::read(trial.root.path().join("release.json"))?;
    assert_eq!((status.success(), marked(&stdout), marked(&saved)), (true, BTreeSet::new(), BTreeSet::new()), "{}", String::from_utf8_lossy(&stderr));
    Ok(())
}

#[rstest]
#[case::password_the_url_grammar_refuses(
    json!({ "state": { "postgresStore": { "url": "postgresql://trial:confidential-word/x@state.invalid/studio" } } }),
    "plan",
    "state.postgresStore.url"
)]
#[case::password_in_a_bucket_address(
    json!({ "state": { "s3Compatible": { "bucket": "journal", "endpoint": "http://trial:confidential-word@state.invalid", "region": "us-east-1" } } }),
    "state inspect production",
    "journal"
)]
#[case::login_in_a_repository(json!({ "registry": "trial:confidential-word@registry.invalid/shop" }), "plan", "registry")]
#[case::secret_in_place_of_its_reference(
    json!({ "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } }, "settings": { "stripeKey": { "secret": "confidential-word" } } }] }),
    "plan",
    "settings.stripeKey"
)]
#[case::variable_no_process_can_hold(
    json!({ "local": { "containers": [{ "id": "container:cache", "image": "busybox", "env": { "TOKEN": "confidential-word\0" } }] } }),
    "plan",
    "env.TOKEN"
)]
#[case::password_in_an_argument(json!({}), r#"state move --to {"postgresStore":{"url":"postgresql://trial:confidential-word@state.invalid/studio"}}"#, "--to")]
#[case::header_without_a_name(
    json!({}),
    "telemetry probe --name web --location here --namespace tools --environment production --header confidential-word http://127.0.0.1:1",
    "--header"
)]
#[tokio::test]
async fn a_refusal_names_the_place_of_a_secret_and_never_its_value(#[case] declared: Value, #[case] command: &str, #[case] place: &str) -> Result<(), Box<dyn Error>> {
    let trial = Trial::new(Vec::new())?;
    trial.define(&declared)?;
    let Output { status, stdout, stderr } = trial.run(command).await?;
    let printed = [stdout, stderr].concat();
    let refusal = String::from_utf8_lossy(&printed);
    assert_eq!((status.success(), refusal.contains(place), marked(&printed)), (false, true, BTreeSet::new()), "{refusal}");
    Ok(())
}

#[tokio::test]
async fn a_rotated_variable_changes_its_container_and_nothing_else() -> Result<(), Box<dyn Error>> {
    let trial = Trial::new(Vec::new())?;
    let planned = async |token: &str| {
        let image = format!("cache.invalid/cache@sha256:{}", "0".repeat(64));
        trial.define(&json!({ "local": { "containers": [{ "id": "container:cache", "image": image, "env": { "TOKEN": token } }] } }))?;
        let mut report = zirbana::decoding::read::<Value>(&trial.run("plan --json").await?.stdout)?;
        let changes = report.get_mut("changes").map(Value::take).unwrap_or_default();
        Ok::<_, Box<dyn Error>>((serde_path_to_error::deserialize::<_, Graph<Address, Value>>(changes)?, report))
    };
    let (missing, _) = planned("first").await?;
    let applying = trial.record(LOCAL, |state| {
        missing.changes().for_each(|change| {
            let record = state.records.entry(change.address.clone()).or_default();
            record.intend(change.action, change.work.clone(), Value::Null);
            record.complete(Outputs::default());
        });
        Ok(())
    });
    applying.await?;
    let ((standing, before), (rotated, after)) = (planned("first").await?, planned("second").await?);
    let [standing, rotated] = [standing, rotated].map(|graph| graph.changes().map(|change| (change.address.to_string(), change.reason.clone())).collect::<Vec<_>>());
    let changed = ("container:cache".to_owned(), Reason::Declared(BTreeSet::from(["environment".to_owned()])));
    assert_eq!((standing, rotated), (Vec::new(), vec![changed]), "the changes before and after the rotation");
    assert_eq!(before, after, "the rest of the report");
    Ok(())
}

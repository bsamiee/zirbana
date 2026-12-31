use core::assert_matches;
use std::env;

use async_trait::async_trait;
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use uuid::Uuid;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, connected, reply};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::servers::{HostedDetails, HostedServer, ReplacementStage};
use zirbana_deployment::state::work::{self, Supplied};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{self, Record};

use super::{CommandOutput, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNER: Uuid = Uuid::from_u128(1);
const SERVER: Uuid = Uuid::max();

#[derive(Debug)]
struct RestrictedCluster(Shelf);

#[async_trait]
impl Cloud for RestrictedCluster {
    async fn reset(&self) -> Outcome { self.0.reset().await }

    async fn answer(&self, request: Request<Bytes>) -> Reply {
        match request.uri().path().rsplit_once('/') {
            Some((_, "ca")) => reply(StatusCode::FORBIDDEN, "{}"),
            _ => self.0.answer(request).await,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
enum Restore {
    HostedBackups { backups: [Backup; 1] },
    Restored(Withdrawn),
}

#[derive(Debug, Deserialize)]
struct Withdrawn {
    server: Uuid,
}

#[derive(Debug, Deserialize)]
struct Backup {
    id: String,
}

fn declared(hosted: &Value) -> Value {
    json!({
        "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } }, "resources": { "db": { "postgres": {} } }, "processes": { "web": { "entry": ["node", "server.ts"] } } }],
        "environments": [{
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } }],
            "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:web"], "hosted": hosted }]
        }]
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS trusts the authorities of its keychain alone")]
fn a_hosted_restore_reuses_its_order_and_is_given_up_with_the_original_in_service() -> Outcome {
    let provider = json!({ "digitalocean.postgres": { "region": "nyc3", "size": "db-s-2vcpu-4gb" } });
    let project = Project::declaring(&declared(&provider))?;
    let instance = "instance:rows".parse::<Address>()?;
    let [runtime, order] = [Segment::Runtime, Segment::Backup].map(|part| instance.child(part));
    let source = ObjectReference { kind: "database server".into(), identity: Identity { id: SERVER.to_string(), immutable: SERVER.to_string() }, owner: Some(OWNER), account: None, scope: None };
    let serving = HostedServer::deserialize(json!({ "instance": "rows", "resource": "db-rows", "provider": provider, "major": 18, "consumers": [], "origin": {} }))?;
    let recording = project.update_state("production", |state| {
        let held = state.records.entry(runtime.clone()).or_default();
        held.intend(&runtime, record::Request::new(Action::Create, serving))?;
        held.complete(Outputs::new(work::Outputs::HostedServer(Supplied {
            object: source.clone(),
            origin: Origin::Create,
            details: HostedDetails { sources: None, machines: [].into(), endpoint: None, pools: None },
        })));
        Ok(())
    });
    let servers = Shelf::digitalocean(|objects| {
        let connection = json!({ "host": "127.0.0.1", "port": 1, "user": "doadmin", "password": "trial", "database": "defaultdb" });
        objects.publish("databases", &json!({ "region": "nyc3", "status": "online", "version": "18", "rules": [], "connection": connection }));
        objects.stock("databases", &format!("databases/{SERVER}"), &json!({ "id": SERVER, "tags": [format!("owning-request:{OWNER}")] }));
        objects.stock("backups", &format!("databases/{SERVER}/backups/1"), &json!({ "created_at": "2026-12-24T03:00:00Z", "size_gigabytes": 1.5 }));
    });
    connected(RestrictedCluster(servers), |internet, serving| {
        serving.block_on(recording)?;
        let trusted = env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?;
        let run = |operation: &[&str], arguments: &[&str]| -> Outcome<_> {
            let mut command = Command::from(project.engine(operation));
            command.args(arguments).arg("--json").env("HTTPS_PROXY", &internet.address).env("SSL_CERT_FILE", &trusted).env("DIGITALOCEAN_TOKEN", "token");
            Ok((CommandOutput::from(serving.block_on(async { command.output().await })?), internet.written()))
        };
        let restore = &["backup", "restore", "production", "rows"];
        let (listed, listing) = run(restore, &[])?;
        let Restore::HostedBackups { backups: [Backup { id }] } = listed.report(ExitCode::Ok)? else { return Err(format!("no backups in {listed:?}").into()) };
        let (planned, sent) = run(restore, &[&id, "--out", "restore.json"])?;
        assert_eq!((&planned.status, listing, sent), (&Ok(ExitCode::Ok), 0, 0), "{planned:?}");
        let (unknown, writes) = run(restore, &["2026-12-23T03:00:00Z", "--apply"])?;
        assert_eq!((&unknown.status, writes), (&Ok(ExitCode::DataErr), 0), "{unknown:?}");

        let store = project.store("production")?;
        let environment = "production".parse()?;
        let state = || serving.block_on(store.read(&environment));
        let preparing = |state: &Snapshot| match state.record(&order).and_then(Record::stage) {
            Some(ReplacementStage::Preparing(replacement)) => Ok(replacement),
            stage => Err(format!("the replacement has no administrator yet: {stage:?}")),
        };
        let (first, ordered) = run(restore, &[&id, "--apply"])?;
        let pending = state()?;
        let replacement = preparing(&pending)?;
        assert_ne!(replacement.identity, source.identity);
        assert_eq!(pending.object(&runtime), Some(&source), "apps stay on the original until somebody can administer the replacement");

        let (again, repeated) = run(&["apply"], &["--plan", "restore.json"])?;
        let retried = state()?;
        let refused = Ok(ExitCode::NoPerm);
        assert_eq!(
            (&first.status, ordered, &again.status, repeated),
            (&refused, 2, &refused, 1),
            "an order and the password of its administrator, then that password alone: {first:?}, then {again:?}"
        );
        assert_eq!((retried.object(&runtime), preparing(&retried)?), (Some(&source), replacement.clone()));

        let (other, kept) = run(restore, &["--at", "2026-12-24T03:00:00Z", "--apply"])?;
        assert_eq!((&other.status, kept), (&Ok(ExitCode::DataErr), 0), "one server returns to one point at a time: {other:?}");
        let (preview, unsent) = run(restore, &["--withdraw"])?;
        assert_eq!((&preview.status, unsent, preparing(&state()?)?), (&Ok(ExitCode::Ok), 0, replacement), "a preview gives nothing up: {preview:?}");
        let (withdrawn, deleted) = run(restore, &["--withdraw", "--apply"])?;
        let ended = state()?;
        let is_open = ended.record(&order).is_some_and(|record| record.open().is_some());
        assert_matches!(withdrawn.report::<Restore>(ExitCode::Ok)?, Restore::Restored(Withdrawn { server: SERVER }), "the server the service stays on: {withdrawn:?}");
        assert_eq!((deleted, is_open, ended.object(&runtime)), (1, false, Some(&source)), "the replacement alone goes: {withdrawn:?}");
        let (absent, untouched) = run(restore, &["--withdraw", "--apply"])?;
        assert_eq!((&absent.status, untouched), (&Ok(ExitCode::DataErr), 0), "{absent:?}");
        Ok(())
    })
}

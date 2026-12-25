use std::env;

use serde_json::{Value, json};
use tokio::process::Command;
use uuid::Uuid;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Outcome, Shelf, connected};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;

use super::{Project, parsed};

// --- [FIXTURES] ------------------------------------------------------------------------

const SERVER: &str = "ffffffff-ffff-ffff-ffff-ffffffffffff";

const OWNER: Uuid = Uuid::from_u128(1);

const TAKEN: &str = "2026-12-24T03:00:00Z";

fn server() -> Shelf {
    Shelf::digitalocean(|objects| {
        objects.publish("databases", &json!({ "region": "nyc3", "status": "online", "rules": [] }));
        objects.stock("databases", &format!("databases/{SERVER}"), &json!({ "id": SERVER, "tags": [format!("owning-request:{OWNER}")] }));
        objects.stock("backups", &format!("databases/{SERVER}/backups/1"), &json!({ "created_at": TAKEN, "size_gigabytes": 1.5 }));
    })
}

fn declared() -> Value {
    let hosted = json!({ "digitalocean.postgres": { "region": "nyc3", "size": "db-s-2vcpu-4gb" } });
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
fn a_hosted_server_is_restored_beside_itself_and_replaced_once() -> Outcome {
    let project = Project::declaring(&format!("...{}", declared()))?;
    let (runtime, order) = ("instance:rows/runtime".parse::<Address>()?, "instance:rows/backup".parse::<Address>()?);
    project.record("production", |state| {
        let held = state.records.entry(runtime.clone()).or_default();
        let provider = declared().pointer("/environments/0/instances/0/hosted").cloned();
        held.intend(Action::Create, json!({ "instance": "rows", "resource": "db-rows", "provider": provider, "major": 18, "machines": [], "origin": {} }), Value::Null, None);
        held.complete(Outputs::default().with("object", &json!({ "identity": { "id": SERVER, "immutable": SERVER }, "owner": OWNER }))?);
        Ok(())
    })?;
    connected(server(), |internet, serving| {
        let trusted = env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?;
        let restoring = |arguments: &[&str]| -> Outcome<_> {
            let mut command = Command::from(project.engine(&["backup", "restore", "production", "rows", "--json"]));
            command.args(arguments).env("HTTPS_PROXY", &internet.address).env("SSL_CERT_FILE", &trusted).env("DIGITALOCEAN_TOKEN", "token");
            Ok((serving.block_on(async { command.output().await })?, internet.written()))
        };
        let (listed, _) = restoring(&[])?;
        let backups = parsed(&String::from_utf8_lossy(&listed.stdout))?.pointer("/backups/0/id").cloned();
        assert_eq!(backups, Some(json!(TAKEN)), "backups DigitalOcean holds: {listed:?}");

        let (planned, sent) = restoring(&[TAKEN])?;
        assert_eq!((planned.status.success(), sent), (true, 0), "a plan orders nothing: {planned:?}");
        let (unknown, refused) = restoring(&["2026-12-23T03:00:00Z", "--apply"])?;
        assert_eq!((unknown.status.success(), refused), (false, 0), "a backup nobody holds: {unknown:?}");

        let (first, ordered) = restoring(&[TAKEN, "--apply"])?;
        let (again, repeated) = restoring(&[TAKEN, "--apply"])?;
        assert_eq!((ordered, repeated), (2, 0), "one order with its standby, though the apps cannot follow to an absent machine: {first:?}, then {again:?}");
        project.record("production", |state| {
            let object = |address: &Address, name: &str| state.record(address)?.outputs()?.values.get(name)?.pointer("/identity/id").cloned();
            let (current, restored, former) = (object(&runtime, "object"), object(&order, "object"), object(&order, "former"));
            assert_eq!((current == restored, former), (true, Some(json!(SERVER))), "the server of the instance, and the one it replaced");
            assert_ne!(current, Some(json!(SERVER)), "the instance is served by the restored server");
            Ok(())
        })
    })
}

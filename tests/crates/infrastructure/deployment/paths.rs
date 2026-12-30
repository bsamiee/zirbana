use std::collections::BTreeSet;

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::project::Version;
use zirbana::reference::Address;
use zirbana::{Project, literal};
use zirbana_accounts_tests::{Answers, Bytes, Outcome, Request, online};
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::inspect;
use zirbana_deployment::plan::notes::{Note, Remedy};
use zirbana_provisioning::graph::Wait;
use zirbana_reachability::paths::Encryption;

use crate::environments::host;

// --- [VALUES] --------------------------------------------------------------------------

const CALL: &str = "app:web/process:call";

const GRIND: &str = "app:mill/process:grind";

const ROWS: &str = "instance:rows";

const SHOP: &str = "route:shop.internal";

// --- [FIXTURES] ------------------------------------------------------------------------

fn sold(request: &Request<Bytes>) -> Option<Value> {
    let price = json!({ "id": "kvm-2-usd-1m", "currency": "USD", "price": 1099, "first_period_price": 1099, "period": 1, "period_unit": "month" });
    match request.uri().path() {
        "/api/billing/v1/catalog" => Some(json!([{ "id": "kvm-2", "name": "KVM 2", "category": "VPS", "prices": [price], "metadata": { "cpus": "2", "memory": "8192", "disk_space": "102400" } }])),
        "/api/vps/v1/data-centers" => Some(json!([{ "id": 9, "name": "phx", "location": "us", "city": "Phoenix", "continent": "North America" }])),
        "/api/vps/v1/virtual-machines" => Some(json!([])),
        _ => None,
    }
}

fn mill(serves: &str, network: &Value) -> Value {
    let source = json!({ "image": { "reference": format!("127.0.0.1:1/mill@sha256:{}", "0".repeat(64)) } });
    let capacity = json!({ "hostinger.vps": { "plan": "kvm-2", "dataCenter": 9, "order": { "price": "kvm-2-usd-1m", "template": 1 } } });
    let machines = ["machine:front", "machine:data"];
    let ordered = machines.map(|machine| json!({ "id": machine, "capacity": capacity, "connection": { "identity": { "sshAgent": {} } } }));
    let mut production = json!({
        "id": "environment:production",
        "machines": ordered,
        "networks": [{ "id": "network:main", "blocks": ["10.20.0.0/16"], "subnets": [{ "cidr": "10.20.1.0/24", "machines": machines }] }],
        "instances": [{ "id": ROWS, "service": "postgres", "serves": ["app:web"] }],
        "place": [{ "workload": CALL, "on": "machine:front" }, { "workload": GRIND, "on": serves }, { "workload": ROWS, "on": serves }]
    });
    production.as_object_mut().into_iter().for_each(|production| production.extend(network.as_object().cloned().unwrap_or_default()));
    json!({
        "schema": Version::VERSION,
        "backend": "studio",
        "apps": [
            { "id": "app:web", "source": source, "resources": { "db": { "postgres": {} }, "mill": { "process": GRIND } }, "processes": { "call": {} } },
            { "id": "app:mill", "source": source, "processes": { "grind": { "port": 8080 } } }
        ],
        "environments": [production]
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::over_an_open_network("machine:data", json!({}), &[(GRIND, Encryption::None), (ROWS, Encryption::Tls)], &[GRIND])]
#[case::over_a_mesh("machine:data", json!({ "mesh": { "wireguard.network": { "range": "10.77.0.0/24" } } }), &[(GRIND, Encryption::Mesh), (ROWS, Encryption::Mesh)], &[])]
#[case::within_one_machine("machine:front", json!({}), &[], &[])]
fn a_plan_says_how_a_program_reaches_each_server_and_what_nothing_encrypts(#[case] serves: &str, #[case] network: Value, #[case] reached: &[(&str, Encryption)], #[case] open: &[&str]) -> Outcome {
    let document = Project::from_json(mill(serves, &network).to_string().as_bytes())?.into_document();
    let home = TempDir::new_in("/tmp")?;
    let host = host(home.path())?;
    let servers = open.iter().map(|server| server.parse()).collect::<Result<BTreeSet<_>, _>>()?;
    let note = Note::UnencryptedPath { from: "machine:front".parse()?, to: "machine:data".parse()?, servers, remedy: Remedy::Declaration };
    temp_env::with_var("HOSTINGER_API_TOKEN", Some("token"), || {
        online(Answers(sold), async |_| {
            let plan = Box::pin(inspect(&Run::new("plan", host.started), &document, &literal!(Name, "production"), &Apps::new(), &host, false)).await?;
            let paths = plan.inventory().ok_or("inventory")?.paths.iter().map(|path| (path.caller.to_string(), path.server.to_string(), path.encryption)).collect::<BTreeSet<_>>();
            let notes = plan.notes().iter().filter(|note| matches!(note, Note::UnencryptedPath { .. })).cloned().collect::<Vec<_>>();
            assert_eq!(paths, reached.iter().map(|&(server, encryption)| (CALL.to_owned(), server.to_owned(), encryption)).collect::<BTreeSet<_>>(), "{plan}");
            assert_eq!(notes, (!open.is_empty()).then_some(note).as_slice(), "{plan}");
            Ok(())
        })
    })
}

#[test]
fn a_program_that_reads_the_url_of_a_private_route_waits_for_its_certificate_and_reaches_the_entrance_over_tls() -> Outcome {
    let routed = json!({
        "zone": { "externalZone": { "id": "zone:shop.internal" } },
        "ingress": { "entrances": "machine:data" },
        "routes": [{ "target": GRIND, "visibility": "private" }]
    });
    let mut definition = mill("machine:data", &routed);
    *definition.pointer_mut("/apps/0/processes/call").ok_or("the caller is declared")? = json!({ "env": { "SHOP": { "output": { "from": SHOP, "field": "url" } } } });
    let document = Project::from_json(definition.to_string().as_bytes())?.into_document();
    let home = TempDir::new_in("/tmp")?;
    let host = host(home.path())?;
    let [caller, certificate] = ["app:web/release", "route:shop.internal/certificate"].map(str::parse::<Address>);
    let (caller, certificate) = (caller?, certificate?);
    temp_env::with_var("HOSTINGER_API_TOKEN", Some("token"), || {
        online(Answers(sold), async |_| {
            let plan = Box::pin(inspect(&Run::new("plan", host.started), &document, &literal!(Name, "production"), &Apps::new(), &host, false)).await?;
            let paths = plan.inventory().ok_or("inventory")?.paths.iter().filter(|path| path.server.to_string() == SHOP).map(|path| (path.caller.to_string(), path.encryption)).collect::<Vec<_>>();
            assert_eq!(paths, [(CALL.to_owned(), Encryption::Tls)], "{plan}");
            let waits = plan.changes.iter().filter_map(|graph| graph.waits().get(&caller)?.get(&certificate).cloned()).collect::<Vec<_>>();
            assert_eq!(waits, [Wait::Success], "{plan}");
            Ok(())
        })
    })
}

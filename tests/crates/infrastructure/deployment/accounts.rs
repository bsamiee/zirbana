use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;

use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::{Uuid, uuid};
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana::project::{Document, Project, Version};
use zirbana::reference::Address;
use zirbana_accounts::digitalocean::{Client, owner_tag};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, connected};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::plan::{Apps, Proposal};
use zirbana_deployment::retirement::report::Settlement;
use zirbana_deployment::retirement::{Selection, plan};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::{Files, Holder, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const ORDER: Uuid = uuid!("0f3c9a52-7d18-4c6e-b2a4-91e85d07f6c3");

const SERVER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";

// --- [FIXTURES] ------------------------------------------------------------------------

struct Trial {
    document: Document,
    environment: Name,
    host: Host,
    store: ClaimStore,
    _home: TempDir,
}

impl Trial {
    async fn of(named: Value, recorded: impl FnOnce(&mut Snapshot, Timestamp) -> Outcome) -> Outcome<Self> {
        let document = json!({ "schema": Version::VERSION, "backend": "tools", "environments": [with_id(named)] });
        let (document, home, started) = (Project::from_json(document.to_string().as_bytes())?.into_document(), TempDir::new()?, Timestamp::now());
        let engine = Engine::read(env::current_exe()?)?;
        let host = Host { root: home.path().to_owned(), home: home.path().to_owned(), path: OsString::new(), engine, auth_config: None, doppler_token: None, started };
        let store = ClaimStore::new(Files::new(EngineHome::User(home.path()).path(Location::Directory(Directory::Store))), &document.backend, None);
        let trial = Self { document, environment: "production".parse()?, host, store, _home: home };
        let holder = Holder { user: "ann".into(), host: "laptop".into(), program: "zirbana 0.1.0".into(), command: "apply production".into(), started };
        let claim = trial.store.open(&trial.environment, Scope::everything(), &holder).await?;
        claim.update(|state| recorded(state, started)).await?;
        claim.release().await?;
        Ok(trial)
    }

    async fn destroy(&self, data: &[&str]) -> Outcome<Vec<Settlement>> {
        let (run, data) = (Run::new("destroy", Timestamp::now()), data.iter().map(|address| (*address).to_owned()).collect::<BTreeSet<_>>());
        let planned = Box::pin(plan(&run, &self.document, &self.environment, &self.host, Selection::Obsolete { data })).await?;
        Ok(Box::pin(planned.apply(&run, &self.document, &self.host)).await?.outcomes.into_iter().map(|outcome| outcome.settlement).collect())
    }

    async fn holds(&self, address: &Address) -> Outcome<bool> { Ok(self.store.read(&self.environment).await?.record(address).is_some_and(|record| record.standing.is_some())) }
}

fn with_id(mut named: Value) -> Value {
    named.as_object_mut().into_iter().for_each(|held| drop(held.insert("id".to_owned(), "environment:production".into())));
    named
}

fn standing(at: Timestamp, work: Value, outputs: &[(&str, Value)]) -> Outcome<Record<Address>> {
    let outputs = outputs.iter().try_fold(Outputs::default(), |outputs, (name, value)| outputs.with(*name, value))?;
    let request = Request {
        id: ORDER,
        at,
        action: Action::Create,
        work,
        inputs: Outputs::default(),
        dependencies: BTreeSet::new(),
        scope: None,
        protected: false,
        basis: None,
        receipt: None,
        outcome: Some(Ok(outputs)),
        ended: None,
    };
    Ok(Record { standing: Some(request), latest: None, .. })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_machine_of_another_account_is_never_taken_for_a_removed_one() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.stock("droplets", "droplets/7", &json!({ "id": 7, "status": "off", "region": { "slug": "fra1" }, "tags": [owner_tag(ORDER)] }));
    });
    connected(shelf, |_, runtime| {
        let droplet = json!({ "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "fra1" } });
        let retired = json!({ "retireMachines": [{ "machine": "machine:web", "capacity": droplet, "providerId": "7", "storage": "delete" }] });
        let machine = "machine:web".parse::<Address>()?;
        let recorded = |state: &mut Snapshot, at| {
            let object = json!({ "identity": { "id": "7", "immutable": "7" }, "owner": ORDER, "account": "token" });
            let scope = json!({ "credential": null, "location": { "digitalocean": { "region": "fra1" } } });
            state.records.insert(machine.clone(), standing(at, Value::Null, &[("object", object), ("scope", scope)])?);
            Ok(())
        };
        let trial = runtime.block_on(Trial::of(retired, recorded))?;
        let left = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("another"), || runtime.block_on(trial.destroy(&[])))?;
        let stands = runtime.block_on(trial.holds(&machine))?;
        assert!(stands && matches!(left.as_slice(), [Settlement::Unavailable(_)]), "the login of another account: {left:?}, recorded {stands}");
        let removed = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(trial.destroy(&[])))?;
        assert_eq!(removed, [Settlement::Removed], "the login of its own account");
        Ok(())
    })
}

#[rstest]
#[case::machine("droplets", "machine:web", &[])]
#[case::database("databases", "instance:main/runtime", &["instance:main/runtime"])]
fn a_removal_deletes_what_a_failed_order_left(#[case] kind: &str, #[case] address: &str, #[case] named: &[&str]) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.stock("droplets", "droplets/7", &json!({ "id": 7, "status": "off", "region": { "slug": "fra1" }, "tags": [owner_tag(ORDER)] }));
        objects.stock("databases", "databases/7", &json!({ "id": "7", "engine": "pg", "version": "18", "status": "online", "region": "fra1", "tags": [owner_tag(ORDER)] }));
    });
    connected(shelf, |_, runtime| {
        let droplet = json!({ "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "fra1" } });
        let (retired, target) = (json!([{ "machine": "machine:web", "capacity": droplet, "providerId": "7", "storage": "delete" }]), address.parse::<Address>()?);
        let work = json!({ "capacity": droplet, "resource": "db-0", "provider": { "size": "db-s-1vcpu-1gb", "region": "fra1" }, "major": 18 });
        let recorded = |state: &mut Snapshot, at| {
            let object = json!({ "identity": { "id": "7", "immutable": "7" }, "owner": ORDER, "account": "token" });
            let receipt = json!({ "call": 1, "sent": at, "account": "token", "submission": null, "object": object });
            let failed = |order| Request { outcome: Some(Err("no capacity".to_owned())), receipt: Some(receipt), ..order };
            state.records.insert(target.clone(), Record { standing: standing(at, work, &[])?.standing.map(failed), latest: None, .. });
            Ok(())
        };
        let trial = runtime.block_on(Trial::of(if named.is_empty() { json!({ "retireMachines": retired }) } else { json!({}) }, recorded))?;
        let removed = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(trial.destroy(named)))?;
        let left = runtime.block_on(Client::connect("token")?.list::<Value>([kind], []))?;
        assert_eq!((removed, left.len(), runtime.block_on(trial.holds(&target))?), (vec![Settlement::Removed], 0, false));
        Ok(())
    })
}

#[test]
fn a_network_of_another_account_is_never_ordered_a_second_time() -> Outcome {
    connected(Shelf::digitalocean(|_| ()), |_, runtime| {
        let network = json!({ "id": "network:main", "blocks": ["10.0.0.0/16"], "provider": { "digitalocean.vpc": { "region": "fra1" } } });
        let recorded = |state: &mut Snapshot, at| {
            let object = json!({ "identity": { "id": "vpc-1", "immutable": "vpc-1" }, "owner": ORDER, "account": "token" });
            state.records.insert("network:main".parse()?, standing(at, Value::Null, &[("object", object)])?);
            Ok(())
        };
        let trial = runtime.block_on(Trial::of(json!({ "networks": [network] }), recorded))?;
        for (login, is_refused) in [("another", true), ("token", false)] {
            let run = Run::new("plan", Timestamp::now());
            let planning = || runtime.block_on(Box::pin(Proposal::prepare(&run, &trial.document, &trial.environment, &Apps::new(), &trial.host)));
            let plan = temp_env::with_var("DIGITALOCEAN_TOKEN", Some(login), planning)?.report().to_string();
            assert_eq!(plan.contains("vpc-1 of account token"), is_refused, "the login of {login}: {plan}");
        }
        Ok(())
    })
}

#[test]
fn a_subnet_stays_with_its_routes_while_somebody_else_has_a_machine_in_it() -> Outcome {
    const OCCUPANT: &str = "vpcs/office/subnets/apps/members/stranger";
    const OWN: &str = "network:office/subnet:10.30.1.0/24";
    fn stocked(objects: &mut Objects) {
        objects.stock("vpcs", "vpcs/office", &json!({ "id": "office", "name": "office", "region": "fra1", "ip_range": "10.30.0.0/16" }));
        objects.stock("subnets", "vpcs/office/subnets/apps", &json!({ "id": "apps", "name": "apps", "region": "fra1", "ip_range": "10.30.1.0/24", "default": false }));
    }

    let occupied = Shelf::digitalocean(|objects| {
        stocked(objects);
        objects.stock("members", OCCUPANT, &json!({ "name": "stranger", "urn": "do:droplet:99" }));
    });
    let office = |subnets: Value| json!({ "networks": [{ "id": "network:office", "blocks": ["10.30.0.0/16"], "provider": { "digitalocean.vpc": { "region": "fra1" } }, "subnets": subnets }] });
    for (is_occupied, shelf) in [(true, occupied), (false, Shelf::digitalocean(stocked))] {
        connected(shelf, |_, runtime| {
            let recorded = |state: &mut Snapshot, at| {
                let earlier = json!({ "schema": Version::VERSION, "backend": "tools", "environments": [with_id(office(json!([{ "cidr": "10.30.1.0/24" }])))] });
                state.declared = Project::from_json(earlier.to_string().as_bytes())?.into_document().environments.into_iter().next().map(Box::new);
                for (address, id) in [("network:office", "office"), (OWN, "apps")] {
                    let object = json!({ "identity": { "id": id, "immutable": id }, "owner": ORDER, "account": "token" });
                    state.records.insert(address.parse()?, standing(at, Value::Null, &[("object", object)])?);
                }
                Ok(())
            };
            let trial = runtime.block_on(Trial::of(office(json!([])), recorded))?;
            let settled = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(trial.destroy(&[])))?;
            let left = runtime.block_on(Client::connect("token")?.list::<Value>(["vpcs", "office", "subnets"], []))?.len();
            let names_it = matches!(settled.as_slice(), [Settlement::Kept(reason)] if reason.to_string().contains("do:droplet:99"));
            assert_eq!((names_it, left), (is_occupied, usize::from(is_occupied)), "a machine of somebody else inside: {settled:?}");
            Ok(())
        })?;
    }
    Ok(())
}

#[rstest]
#[case::made_by_the_engine(Some(ORDER))]
#[case::read_under_any_name(None)]
fn a_deleted_database_takes_its_connection_pool_with_it(#[case] owner: Option<Uuid>) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        let closed = json!({ "host": "127.0.0.1", "port": 1 });
        let server = json!({ "id": SERVER, "engine": "pg", "version": "18", "status": "online", "region": "fra1", "tags": [owner_tag(ORDER)], "connection": closed, "private_connection": closed });
        objects.stock("databases", &format!("databases/{SERVER}"), &server);
        let holders = [ORDER, Uuid::new_v5(&Uuid::NAMESPACE_OID, SERVER.as_bytes())];
        for (database, holder) in ["shop_db", "blog_db"].into_iter().flat_map(|database| holders.map(|holder| (database, holder))) {
            let name = format!("pool-{}", Uuid::new_v5(&holder, database.as_bytes()).simple());
            objects.stock("pools", &format!("databases/{SERVER}/pools/{name}"), &json!({ "name": name, "mode": "transaction", "db": database, "user": database, "size": 5 }));
        }
    });
    connected(shelf, |_, runtime| {
        let recorded = |state: &mut Snapshot, at| {
            let work = json!({ "resource": "db-0", "provider": { "size": "db-s-1vcpu-1gb", "region": "fra1" }, "major": 18 });
            let object = json!({ "identity": { "id": SERVER, "immutable": SERVER }, "owner": owner, "account": "token" });
            let shares = json!({ "shop_db": "app:shop/database:db", "blog_db": "app:blog/database:db" });
            let served = json!({ "ownership": { "category": "postgres", "engine": "postgres", "declared": null, "shares": shares }, "secrets": {}, "ports": {}, "shares": {} });
            state.services = read(json!({ "instances": { "main": served } }).to_string().as_bytes())?;
            let databases = ["app:shop/database:db", "app:blog/database:db"].map(|database| (database, standing(at, Value::Null, &[])));
            for (address, record) in databases.into_iter().chain([("instance:main/runtime", standing(at, work, &[("object", object)]))]) {
                state.records.insert(address.parse()?, record?);
            }
            Ok(())
        };
        let trial = runtime.block_on(Trial::of(json!({}), recorded))?;
        let left = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(trial.destroy(&["app:shop/database:db"])))?;
        let pools = runtime.block_on(Client::connect("token")?.list::<Value>(["databases", SERVER, "pools"], []))?;
        let held = |database: &str| pools.iter().filter(|pool| pool.get("db").and_then(Value::as_str) == Some(database)).count();
        assert_eq!((held("shop_db"), held("blog_db")), (1, 2), "the pool of the deleted database alone goes: {left:?}");
        Ok(())
    })
}

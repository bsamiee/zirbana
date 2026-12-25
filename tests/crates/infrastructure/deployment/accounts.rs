use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;

use http::Method;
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
use zirbana_accounts::{Owner, hostinger};
use zirbana_accounts_tests::{Outcome, Shelf, connected};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::plan::{Apps, Proposal};
use zirbana_deployment::retirement::report::{Reason, Settlement};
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
        let (document, home, started) = (document(named)?, TempDir::new()?, Timestamp::now());
        let engine = Engine::read(env::current_exe()?)?;
        let host = Host { root: home.path().to_owned(), home: home.path().to_owned(), path: OsString::new(), engine, auth_config: None, doppler_token: None, started };
        let store = ClaimStore::new(Files::new(EngineHome::User(home.path()).path(Location::Directory(Directory::Store))), &document.backend, None);
        let trial = Self { document, environment: "production".parse()?, host, store, _home: home };
        trial.record(recorded).await?;
        Ok(trial)
    }

    async fn record(&self, change: impl FnOnce(&mut Snapshot, Timestamp) -> Outcome) -> Outcome {
        let started = self.host.started;
        let holder = Holder { user: "ann".into(), host: "laptop".into(), program: "zirbana 0.1.0".into(), command: "apply production".into(), started };
        let claim = self.store.open(&self.environment, Scope::everything(), &holder).await?;
        claim.update(|state| change(state, started)).await?;
        Ok(claim.release().await?)
    }

    async fn destroy(&self, data: &[&str]) -> Outcome<Vec<Settlement>> { self.reviewed(data).await.map(|(_, settled)| settled) }
    async fn apply(&self) -> Outcome<(String, BTreeSet<Address>, Result<(), DeploymentError>)> {
        let proposal = Box::pin(Proposal::prepare(&Run::new("plan", Timestamp::now()), &self.document, &self.environment, &Apps::new(), &self.host)).await?;
        let (plan, changes) = (proposal.report().to_string(), proposal.report().changes.iter().flat_map(|changes| changes.iter()));
        let leaving = changes.filter(|change| change.action == Action::Remove).map(|change| change.address.clone()).collect();
        let applied = Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()), None)).await;
        Ok((plan, leaving, applied.and_then(|applied| applied.outcome.failures.into_iter().next().map_or(Ok(()), Err))))
    }

    async fn reviewed(&self, data: &[&str]) -> Outcome<(String, Vec<Settlement>)> {
        let (run, data) = (Run::new("destroy", Timestamp::now()), data.iter().map(|address| (*address).to_owned()).collect::<BTreeSet<_>>());
        let planned = Box::pin(plan(&run, &self.document, &self.environment, &self.host, Selection::Obsolete { data })).await?;
        let applied = Box::pin(planned.apply(&run, &self.document, &self.host)).await?;
        Ok((planned.to_string(), applied.outcomes.into_iter().map(|outcome| outcome.settlement).collect()))
    }

    async fn holds(&self, address: &Address) -> Outcome<bool> { Ok(self.store.read(&self.environment).await?.record(address).is_some_and(|record| record.standing.is_some())) }
}

fn document(mut named: Value) -> Outcome<Document> {
    named.as_object_mut().into_iter().for_each(|fields| drop(fields.insert("id".to_owned(), "environment:production".into())));
    let document = json!({ "schema": Version::VERSION, "backend": "tools", "environments": [named] });
    Ok(Project::from_json(document.to_string().as_bytes())?.into_document())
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

fn ordered() -> Value {
    json!({ "instance": "main", "resource": "db-0", "provider": { "digitalocean.postgres": { "size": "db-s-1vcpu-1gb", "region": "fra1" } }, "major": 18, "machines": [], "origin": {} })
}

fn office(ranges: &[&str]) -> Value {
    let subnets = ranges.iter().map(|range| json!({ "cidr": range })).collect::<Vec<_>>();
    json!({ "id": "network:office", "blocks": ["10.30.0.0/16"], "provider": { "digitalocean.vpc": { "region": "fra1" } }, "subnets": subnets })
}

async fn subnets(supplier: &Client) -> Outcome<BTreeMap<String, [String; 2]>> {
    let text = |found: &Value, field: &str| found.get(field).and_then(Value::as_str).map(str::to_owned).ok_or("an object without an ID or a range");
    let Some(network) = supplier.list::<Value>(["vpcs"], []).await?.first().map(|found| text(found, "id")).transpose()? else { return Ok(BTreeMap::new()) };
    let held = supplier.list::<Value>(["vpcs", &network, "subnets"], []).await?;
    held.iter().map(|found| Ok((text(found, "ip_range")?, [network.clone(), text(found, "id")?]))).collect()
}

async fn join(supplier: &Client, range: &str, members: &[&str]) -> Outcome {
    let held = subnets(supplier).await?;
    let [network, subnet] = held.get(range).ok_or("no subnet")?;
    for member in members {
        supplier.submit(Method::POST, ["vpcs", network, "subnets", subnet, "members"], Some(&json!({ "urn": format!("do:{member}") }))).await?;
    }
    Ok(())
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
#[case::machine("droplets", "machine:web", json!({ "capacity": { "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "fra1" } } }), &[])]
#[case::database("databases", "instance:main/runtime", ordered(), &["instance:main/runtime"])]
fn a_removal_deletes_what_a_failed_order_left(#[case] kind: &str, #[case] address: &str, #[case] work: Value, #[case] named: &[&str]) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.stock("droplets", "droplets/7", &json!({ "id": 7, "status": "off", "region": { "slug": "fra1" }, "tags": [owner_tag(ORDER)] }));
        objects.stock("databases", "databases/7", &json!({ "id": "7", "engine": "pg", "version": "18", "status": "online", "region": "fra1", "tags": [owner_tag(ORDER)] }));
    });
    connected(shelf, |_, runtime| {
        let droplet = json!({ "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "fra1" } });
        let (retired, target) = (json!([{ "machine": "machine:web", "capacity": droplet, "providerId": "7", "storage": "delete" }]), address.parse::<Address>()?);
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
fn a_retired_prepaid_server_loses_its_renewal_and_runs_on() -> Outcome {
    let shelf = Shelf::hostinger(|objects| {
        objects.publish("subscriptions", &json!({ "expires_at": "2126-03-27T11:54:22Z" }));
        objects.stock("virtual-machines", "api/vps/v1/virtual-machines/7", &json!({ "id": 7, "hostname": format!("{}.internal", Owner::name("vm", ORDER)) }));
    });
    connected(shelf, |_, runtime| {
        let vps = json!({ "hostinger.vps": { "plan": "KVM 2", "dataCenter": 521 } });
        let machine = "machine:web".parse::<Address>()?;
        let recorded = |state: &mut Snapshot, at| {
            let object = json!({ "identity": { "id": "7", "immutable": "7" }, "owner": ORDER, "account": null });
            let scope = json!({ "credential": null, "location": { "hostinger": { "dataCenter": 521 } } });
            state.records.insert(machine.clone(), standing(at, Value::Null, &[("object", object), ("scope", scope)])?);
            Ok(())
        };
        let retired = json!({ "retireMachines": [{ "machine": "machine:web", "capacity": vps, "providerId": "7", "storage": "delete" }] });
        let trial = runtime.block_on(Trial::of(retired, recorded))?;
        let (plan, settled) = temp_env::with_var("HOSTINGER_API_TOKEN", Some("token"), || runtime.block_on(trial.reviewed(&[])))?;
        assert!(plan.contains("machine:web: turn off the renewal of Hostinger server 7."), "{plan}");
        assert!(matches!(settled.as_slice(), [Settlement::Kept(Reason::Stated(_))]), "{settled:?}");
        let account = hostinger::Client::connect("token")?;
        let renewals = runtime.block_on(account.subscriptions())?.into_iter().map(|subscription| subscription.is_auto_renewed).collect::<Vec<_>>();
        let servers = runtime.block_on(account.get::<Vec<Value>>(["vps", "v1", "virtual-machines"], &[]))?;
        assert_eq!((renewals, servers.len(), runtime.block_on(trial.holds(&machine))?), (vec![Some(false)], 1, false));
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

#[rstest]
#[case::with_a_machine_that_leaves_too(&["droplet:7"], None)]
#[case::with_a_machine_of_somebody_else(&["droplet:7", "droplet:99"], Some("99"))]
#[case::with_another_object_under_the_number_of_that_machine(&["droplet:7", "loadbalancer:7"], Some("loadbalancer:7"))]
fn a_subnet_outlasts_a_removal_while_somebody_else_is_in_it(
    #[case] members: &[&str],
    #[case] stranger: Option<&str>,
    #[values(&["10.30.1.0/24", "10.30.2.0/24"], &["10.30.2.0/24"], &[])] ranges: &[&str],
) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.publish("subnets", &json!({ "region": "fra1" }));
        objects.stock("droplets", "droplets/7", &json!({ "id": 7, "status": "off", "region": { "slug": "fra1" }, "tags": [owner_tag(ORDER)] }));
    });
    connected(shelf, |_, runtime| {
        let (leaving, beside) = ranges.split_last().map_or(("10.30.0.0/16", ranges), |(leaving, beside)| (*leaving, beside));
        let work = async {
            let mut trial = Trial::of(json!({ "networks": [office(ranges)] }), |_, _| Ok(())).await?;
            trial.apply().await?.2?;
            let supplier = Client::connect("token")?;
            join(&supplier, leaving, members).await?;

            let droplet = json!({ "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "fra1" } });
            let networks = (!beside.is_empty()).then(|| office(beside)).into_iter().collect::<Vec<_>>();
            trial.document = document(json!({ "networks": networks, "retireMachines": [{ "machine": "machine:web", "capacity": droplet, "providerId": "7", "storage": "delete" }] }))?;
            let recorded = |state: &mut Snapshot, at| {
                let object = json!({ "identity": { "id": "7", "immutable": "7" }, "owner": ORDER, "account": "token" });
                let scope = json!({ "credential": null, "location": { "digitalocean": { "region": "fra1" } } });
                state.records.insert("machine:web".parse()?, standing(at, Value::Null, &[("object", object), ("scope", scope)])?);
                Ok(())
            };
            trial.record(recorded).await?;
            let settled = trial.destroy(&[]).await?;
            let kept = settled.iter().filter_map(|settlement| if let Settlement::Kept(reason) = settlement { Some(reason.to_string()) } else { None }).collect::<Vec<_>>();
            assert_eq!(subnets(&supplier).await?.contains_key(leaving), stranger.is_some(), "subnets left at the provider: {settled:?}");
            assert!(kept.is_empty() == stranger.is_none() && stranger.is_none_or(|stranger| kept.iter().any(|reason| reason.contains(stranger))), "{settled:?}");
            Ok::<_, Box<dyn Error>>(())
        };
        temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(Box::pin(work)))
    })
}

#[rstest]
#[case::with_nobody_in_it(&[], None)]
#[case::with_a_machine_of_somebody_else(&["droplet:99"], Some("machine 99"))]
fn a_new_subnet_takes_the_range_of_a_former_one_and_no_other_former_one_leaves(#[case] members: &[&str], #[case] stranger: Option<&str>) -> Outcome {
    connected(Shelf::digitalocean(|objects| objects.publish("subnets", &json!({ "region": "fra1" }))), |_, runtime| {
        let work = async {
            let mut trial = Trial::of(json!({ "networks": [office(&["10.30.1.0/24", "10.30.2.0/24", "10.30.3.0/24"])] }), |_, _| Ok(())).await?;
            trial.apply().await?.2?;
            let supplier = Client::connect("token")?;
            join(&supplier, "10.30.2.0/24", members).await?;

            trial.document = document(json!({ "networks": [office(&["10.30.1.0/24", "10.30.2.0/25"])] }))?;
            let (plan, leaving, applied) = trial.apply().await?;
            let former = stranger.is_none().then(|| "network:office/subnet:10.30.2.0/24".parse::<Address>()).transpose()?;
            assert_eq!((leaving, stranger.is_none_or(|stranger| plan.contains(stranger))), (former.into_iter().collect(), true), "the plan removes the former subnet, or names {stranger:?}: {plan}");
            let moved = if stranger.is_some() { "10.30.2.0/24" } else { "10.30.2.0/25" };
            let want = ["10.30.1.0/24", moved, "10.30.3.0/24"].map(str::to_owned).to_vec();
            assert_eq!((subnets(&supplier).await?.into_keys().collect::<Vec<_>>(), applied.is_ok()), (want, stranger.is_none()), "{applied:?} after {plan}");
            Ok::<_, Box<dyn Error>>(())
        };
        temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(Box::pin(work)))
    })
}

#[rstest]
#[case::to_a_subnet_that_left("10.30.2.0/24", true)]
#[case::to_a_subnet_that_routes_otherwise_now("10.30.1.0/24", false)]
fn a_machine_forwards_while_a_recorded_route_table_outside_the_definition_leads_there(#[case] routed: &str, #[case] stays: bool) -> Outcome {
    connected(Shelf::digitalocean(|objects| objects.stock("droplets", "droplets/7", &json!({ "id": 7 }))), |_, runtime| {
        let hub =
            json!({ "id": "machine:hub", "existing": "7", "capacity": { "digitalocean.droplet": { "region": "nyc3", "size": "s-1vcpu-1gb" } }, "connection": { "identity": { "sshAgent": {} } } });
        let subnet = json!({ "cidr": "10.30.1.0/24", "machines": ["machine:hub"] });
        let office = json!({ "id": "network:office", "blocks": ["10.30.0.0/16"], "provider": { "digitalocean.vpc": { "region": "nyc3" } }, "operators": ["198.51.100.0/24"], "subnets": [subnet] });
        let (forwarding, table) = ("machine:hub/forwarding".parse::<Address>()?, format!("network:office/subnet:{routed}/route-table").parse::<Address>()?);
        let recorded = |state: &mut Snapshot, at| {
            let leading = |request| Request { dependencies: BTreeSet::from([forwarding.clone()]), ..request };
            state.records.insert(table, Record { standing: standing(at, json!(["0.0.0.0/0"]), &[])?.standing.map(leading), latest: None, .. });
            state.records.insert(forwarding.clone(), standing(at, Value::Null, &[])?);
            Ok(())
        };
        let trial = runtime.block_on(Trial::of(json!({ "machines": [hub], "networks": [office] }), recorded))?;
        let run = Run::new("plan", Timestamp::now());
        let planning = || runtime.block_on(Box::pin(Proposal::prepare(&run, &trial.document, &trial.environment, &Apps::new(), &trial.host)));
        let proposal = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), planning)?;
        let changes = proposal.report().changes.as_ref().ok_or("the plan holds no changes")?;
        assert_eq!(changes.iter().all(|change| change.address != forwarding), stays, "the route table of {routed} leads to the machine: {changes}");
        Ok(())
    })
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
            let work = ordered();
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

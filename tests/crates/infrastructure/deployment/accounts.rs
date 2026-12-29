use core::{assert_matches, error::Error};
use std::collections::{BTreeMap, BTreeSet};

use http::Method;
use ipnet::IpNet;
use itertools::{Itertools, process_results};
use jiff::Timestamp;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::{Uuid, uuid};
use zirbana::decoding::read;
use zirbana::errors::{Site, Subject};
use zirbana::names::Name;
use zirbana::project::{Document, Project, Version};
use zirbana::reference::{Address, Segment};
use zirbana_accounts::digitalocean::{Client, owner_tag};
use zirbana_accounts::{Owner, Provider, ProviderError, hostinger};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, connected};
use zirbana_compute::machines::Removal;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::accounts::credentials::{ROOT_KEY, Secret};
use zirbana_deployment::accounts::{AccountError, requirements};
use zirbana_deployment::drift::inventory;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::{Apps, Proposal};
use zirbana_deployment::retirement::report::{Allocation, Effect, ProviderImpact, Reason, Settlement, Target};
use zirbana_deployment::retirement::{Retirement, Selection, plan};
use zirbana_deployment::rotation::{Phase, rotate};
use zirbana_deployment::state::Snapshot;
use zirbana_placement::services::ServicePlacement;
use zirbana_placement_tests::{observed, solved};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};

use crate::environments::Checkout;

// --- [VALUES] --------------------------------------------------------------------------

const ORDER: Uuid = uuid!("0f3c9a52-7d18-4c6e-b2a4-91e85d07f6c3");

const SERVER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";

// --- [FIXTURES] ------------------------------------------------------------------------

fn project(declared: &Value) -> Outcome<Document> { Ok(Project::from_json(&serde_json::to_vec(declared)?)?.into_document()) }

// --- [CREDENTIALS]

fn portfolio() -> Value {
    json!({
        "id": "app:portfolio", "source": { "node": { "path": "./portfolio", "secrets": ["NPM_TOKEN"] } },
        "settings": { "stripeKey": { "secret": {} } }, "processes": { "web": {} }
    })
}

fn shared_access() -> Value {
    json!({
        "schema": Version::VERSION, "backend": "tools", "apps": [portfolio()],
        "network": { "tailscale.tailnet": { "tailnet": "example.org" } },
        "state": { "cloudflare.r2": { "bucket": "company-state" } },
        "hosted": [{ "digitalocean.spaces": { "region": "sfo3" } }],
        "environments": [{ "id": "environment:production", "machines": [
            { "id": "machine:web-1", "capacity": { "ssh": { "host": "203.0.113.7" } } },
            { "id": "machine:web-2", "capacity": { "ssh": { "host": "203.0.113.8" } }, "connection": { "identity": { "sshAgent": {} } } }
        ] }, { "id": "environment:staging", "apps": [] }]
    })
}

fn hosted_storage() -> Value {
    json!({
        "schema": Version::VERSION, "backend": "tools",
        "hosted": [{ "digitalocean.spaces": { "region": "sfo3", "credential": "MEDIA" } }],
        "apps": [portfolio(), { "id": "app:worker", "source": { "node": { "path": "./worker" } }, "processes": { "work": {} }, "resources": { "assets": { "bucket": {} } } }],
        "environments": [{
            "id": "environment:production", "apps": ["app:worker"],
            "zone": { "cloudflare.zone": { "id": "zone:example.com" } },
            "machines": [{ "id": "machine:web", "capacity": droplet() }],
            "backup": { "store": { "backblaze.b2": { "bucket": "tools-backup" } }, "schedule": { "every": "1d", "keep": "7d" } }
        }]
    })
}

// --- [DEPLOYMENT]

impl Checkout {
    async fn recorded(named: Value, recorded: impl FnOnce(&mut Snapshot, Timestamp) -> Outcome) -> Outcome<Self> {
        let trial = Self::of(document(named)?)?;
        trial.update(|state| recorded(state, trial.host.started)).await??;
        Ok(trial)
    }

    async fn destroy(&self, data: &[&str]) -> Outcome<Vec<Settlement>> { self.reviewed(data).await.map(|(_, settled)| settled) }

    async fn plan(&self) -> Result<Proposal<'_>, DeploymentError> {
        Box::pin(Proposal::prepare(&Run::new("plan", Timestamp::now()), &self.document, &self.environment, &Apps::new(), &self.host)).await
    }

    async fn reviewed(&self, data: &[&str]) -> Outcome<(Retirement, Vec<Settlement>)> {
        let (run, data) = (Run::new("destroy", Timestamp::now()), data.iter().map(|address| (*address).to_owned()).collect::<BTreeSet<_>>());
        let planned = Box::pin(plan(&run, &self.document, &self.environment, &self.host, Selection::Obsolete { data })).await?;
        let applied = Box::pin(planned.apply(&run, &self.document, &self.host)).await?;
        Ok((planned, applied.outcomes.into_iter().map(|outcome| outcome.settlement).collect()))
    }

    async fn holds(&self, address: &Address) -> Outcome<bool> { Ok(self.state().await?.record(address).is_some_and(|record| record.standing.is_some())) }
}

async fn apply(proposal: Proposal<'_>) -> Result<(), DeploymentError> {
    let applied = Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()))).await?;
    DeploymentError::all(applied.outcome.failures)
}

fn document(mut named: Value) -> Outcome<Document> {
    named.as_object_mut().ok_or("expected an environment")?.insert("id".to_owned(), "environment:production".into());
    project(&json!({ "schema": Version::VERSION, "backend": "tools", "environments": [named] }))
}

fn standing(at: Timestamp, work: Value, outputs: &[(&str, Value)]) -> Outcome<Record<Address>> {
    let outputs = outputs.iter().try_fold(Outputs::default(), |outputs, (name, value)| outputs.with(*name, value))?;
    let request = Request { id: ORDER, at, action: Action::Create, work, inputs: Outputs::default(), basis: None, outcome: Some(Ok(outputs)), .. };
    Ok(Record { standing: Some(request), latest: None, .. })
}

fn object(id: &str, owner: Option<Uuid>) -> Value { json!({ "identity": { "id": id, "immutable": id }, "owner": owner, "account": "token" }) }

fn droplet() -> Value { json!({ "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "fra1" } }) }

fn stock_droplet(objects: &mut Objects) { objects.stock("droplets", "droplets/7", &json!({ "id": 7, "status": "off", "region": { "slug": "fra1" }, "tags": [owner_tag(ORDER)] })); }

fn retired(capacity: &Value) -> Value { json!([{ "machine": "machine:web", "capacity": capacity, "providerId": "7", "storage": "delete" }]) }

fn record_machine(state: &mut Snapshot, at: Timestamp, object: Value, location: &Value) -> Outcome {
    let scope = json!({ "credential": null, "location": location });
    state.records.insert("machine:web".parse()?, standing(at, Value::Null, &[("object", object), ("scope", scope)])?);
    Ok(())
}

fn ordered() -> Value {
    json!({ "instance": "main", "resource": "db-0", "provider": { "digitalocean.postgres": { "size": "db-s-1vcpu-1gb", "region": "fra1" } }, "major": 18, "machines": [], "origin": {} })
}

// --- [NETWORKS]

fn office(ranges: &[&str]) -> Value {
    let subnets = ranges.iter().map(|range| json!({ "cidr": range })).collect::<Vec<_>>();
    json!({ "id": "network:office", "blocks": ["10.30.0.0/16"], "provider": { "digitalocean.vpc": { "region": "fra1" } }, "subnets": subnets })
}

#[derive(Deserialize)]
struct NetworkRange {
    id: String,
    ip_range: IpNet,
}

async fn subnets(supplier: &Client) -> Outcome<BTreeMap<IpNet, [String; 2]>> {
    let Some(network) = supplier.list::<NetworkRange>(["vpcs"], []).await?.into_iter().next() else { return Ok(BTreeMap::new()) };
    let held = supplier.list::<NetworkRange>(["vpcs", &network.id, "subnets"], []).await?;
    Ok(held.into_iter().map(|found| (found.ip_range, [network.id.clone(), found.id])).collect())
}

async fn join(supplier: &Client, held: &BTreeMap<IpNet, [String; 2]>, range: IpNet, members: &[&str]) -> Outcome {
    let [network, subnet] = held.get(&range).ok_or("no subnet")?;
    for member in members {
        supplier.submit(Method::POST, ["vpcs", network, "subnets", subnet, "members"], Some(&json!({ "urn": format!("do:{member}") }))).await?;
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CREDENTIALS]

#[rstest]
#[case::ssh_key_without_agent(shared_access(), requirements::Scope::Access, &["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT", ROOT_KEY], &["machine:web-1"])]
#[case::application_and_build(shared_access(), requirements::Scope::Deploy(Vec::new()), &[
    "R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT", ROOT_KEY,
    "TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET", "ZIRBANA_MACHINE_WEB_1_KEY",
], &["app:portfolio", "app:portfolio/setting:stripeKey"])]
#[case::access_before_backup(hosted_storage(), requirements::Scope::Access, &[], &["machine:web", "zone:example.com"])]
#[case::archive_writer(hosted_storage(), requirements::Scope::Backup, &["CLOUDFLARE_API_TOKEN", "DIGITALOCEAN_ACCESS_TOKEN"], &["environment:production"])]
fn only_missing_credentials_of_the_operation_block_their_consumers(#[case] declared: Value, #[case] scope: requirements::Scope<'_>, #[case] held: &[&str], #[case] owners: &[&str]) -> Outcome {
    let document = project(&declared)?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let wanted = requirements::required(&document, environment, scope);
    let missing = requirements::unheld(wanted, |name| held.contains(&name), false).err().into_iter().flatten();
    let expected = owners.iter().map(|owner| owner.parse().map(Subject::Declared));
    assert_eq!(missing.map(|refusal| refusal.at.subject).counts(), process_results(expected, |subjects| subjects.counts())?);
    Ok(())
}

#[test]
fn an_empty_environment_needs_only_shared_state_and_the_mesh_on_deploy() -> Outcome {
    let document = project(&shared_access())?;
    let staging = document.environment(&"staging".parse()?).ok_or("no staging environment")?;
    let state = Secret::from(document.state.as_ref().ok_or("no state store")?);
    let mesh = Secret::from(document.network.as_ref().ok_or("no mesh")?);
    let root = Secret::Named(ROOT_KEY.parse()?);
    let required = |scope| requirements::required(&document, staging, scope);
    let access = BTreeSet::from([(state, Subject::Backend), (root, Subject::Backend)]);
    assert_eq!(required(requirements::Scope::Access), access);
    assert_eq!(required(requirements::Scope::Deploy(Vec::new())), access.into_iter().chain([(mesh, Subject::Backend)]).collect::<BTreeSet<_>>());
    Ok(())
}

#[test]
fn only_the_selected_apps_hosted_instance_needs_its_own_credential() -> Outcome {
    let document = project(&hosted_storage())?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let placement = solved(&document, environment, observed(environment))?;
    let instances = &placement.resources.instances;
    let hosted = instances.iter().filter(|instance| instance.placed.provider().is_some()).exactly_one().map_err(|_| "expected a single hosted instance")?;
    let wanted = requirements::required(&document, environment, requirements::Scope::deploy(instances));
    let held = ["CLOUDFLARE_API_TOKEN", "DIGITALOCEAN_TOKEN", "B2_APPLICATION_KEY_ID", "B2_APPLICATION_KEY", "SPACES_KEY", "SPACES_SECRET"];
    let missing = requirements::unheld(wanted.iter().cloned(), |name| held.contains(&name), false).err().into_iter().flatten();
    assert_eq!(missing.map(|refusal| refusal.at.subject).collect::<Vec<_>>(), [Subject::Declared(hosted.address())]);
    let scoped = ["MEDIA_SPACES_KEY", "MEDIA_SPACES_SECRET"];
    assert_eq!(requirements::unheld(wanted, |name| scoped.contains(&name) || held.contains(&name), false), Ok(()));
    Ok(())
}

#[rstest]
#[case::direct(json!({}), true)]
#[case::through_the_store(json!({ "store": { "on": "machine:guest", "listen": "127.0.0.1:4318", "endpoint": "https://receiver.example.org" } }), false)]
fn only_direct_exporters_need_the_collectors_header(#[case] collection: Value, #[case] direct: bool) -> Outcome {
    let token = "OTLP_TOKEN".parse()?;
    let document = project(&json!({
        "schema": Version::VERSION, "backend": "tools", "apps": [portfolio()],
        "telemetry": { "endpoint": "https://collector.example.org", "headers": { "authorization": token } },
        "environments": [{
            "id": "environment:production", "collection": collection,
            "machines": [{ "id": "machine:guest", "capacity": { "ssh": { "host": "203.0.113.7" } } }]
        }]
    }))?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let wanted = requirements::required(&document, environment, requirements::Scope::Deploy(Vec::new()));
    let header = Secret::Named(token);
    let readers = wanted.into_iter().filter_map(|(secret, reader)| (secret == header).then_some(reader));
    let exporters = document.apps.iter().filter(|_| direct).map(|app| Subject::from(&app.id));
    assert_eq!(readers.collect::<BTreeSet<_>>(), exporters.chain([Subject::Backend]).collect::<BTreeSet<_>>());
    Ok(())
}

// --- [CONNECTIONS]

#[test]
fn planning_a_worker_leaves_another_apps_adopted_zone_unread() -> Outcome {
    let worker = "app:worker".parse()?;
    let trial = Checkout::of(project(&json!({
        "schema": Version::VERSION, "backend": "tools",
        "apps": [
            { "id": "app:web", "source": { "node": { "path": "web" } }, "processes": { "web": { "port": 8080 } } },
            { "id": worker, "source": { "node": { "path": "worker" } }, "processes": { "work": {} } }
        ],
        "environments": [{
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } }],
            "zone": { "cloudflare.zone": { "id": "zone:example.com", "adopt": "shop" } },
            "ingress": { "machine": "machine:web" }
        }]
    }))?)?;
    let shelf = Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": "example.com" })));
    connected(shelf, |internet, runtime| {
        let run = Run::new("plan", trial.host.started);
        let plan =
            |apps: &Apps| temp_env::with_var("CLOUDFLARE_API_TOKEN", Some("token"), || runtime.block_on(Box::pin(Proposal::prepare(&run, &trial.document, &trial.environment, apps, &trial.host))));
        let before = internet.connections();
        let selected = plan(&Apps::from([worker]))?;
        assert_eq!(internet.connections(), before, "{:?}", selected.report().inventory());
        let whole = plan(&Apps::new())?;
        let inventory = whole.report().inventory().ok_or("no inventory for production")?;
        assert!(inventory.zones.iter().any(|zone| zone.observed.serves("example.com")), "{inventory}");
        Ok(())
    })
}

#[tokio::test]
async fn a_daemon_cannot_use_the_fixed_port_of_an_implicitly_routed_process() -> Outcome {
    let daemon = "daemon:sync".parse::<Address>()?;
    let url = json!({ "connectionField": { "app": "app:client", "key": "api", "field": "url" } });
    let document = json!({
        "schema": Version::VERSION, "backend": "tools",
        "apps": [
            { "id": "app:web", "source": { "node": { "path": "web" } }, "processes": { "web": { "port": 8080 } } },
            { "id": "app:client", "source": { "node": { "path": "client" } }, "resources": { "api": { "process": "app:web/process:web" } } }
        ],
        "environments": [{
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } }],
            "zone": { "externalZone": { "id": "zone:example.com" } },
            "ingress": { "machine": "machine:web" },
            "daemons": [{ "id": daemon, "command": ["/bin/sync"], "env": { "URL": { "join": { "parts": [url, "/sync"] } } } }]
        }]
    });
    let trial = Checkout::of(project(&document)?)?;
    let proposal = trial.plan().await?;
    let failures = &proposal.report().inventory().ok_or("no inventory for production")?.failures;
    let site = Site::from(daemon.clone()).keys(&["env", "URL"]);
    let refusal = failures.iter().find_map(|failure| {
        let DeploymentError::Refused { refusals, .. } = failure else { return None };
        refusals.iter().find(|refusal| refusal.at == site)
    });
    let refusal = refusal.ok_or_else(|| format!("missing refusal at {site} in {failures:?}"))?;
    let drift = proposal.report().drift.as_ref().ok_or("no drift report for production")?;
    let addresses = drift.unread.iter().filter(|entry| entry.reason == refusal.reason.as_ref()).map(|entry| entry.address.as_ref());
    assert_eq!(addresses.collect::<Vec<_>>(), [Some(&daemon)], "{site}");
    Ok(())
}

// --- [MACHINES]

#[test]
fn inventory_follows_a_changed_reference_to_a_borrowed_machine() -> Outcome {
    const DROPLETS: [u64; 2] = [7, 8];

    let shelf = Shelf::digitalocean(|objects| {
        DROPLETS.into_iter().for_each(|id| objects.stock("droplets", &format!("droplets/{id}"), &json!({ "id": id, "region": { "slug": "fra1" } })));
    });
    connected(shelf, |_, runtime| {
        let [former, current] = DROPLETS.map(|id| id.to_string());
        let machine = "machine:web".parse::<Address>()?;
        let web = json!({ "id": machine, "existing": current, "capacity": droplet(), "connection": { "identity": { "sshAgent": {} } } });
        let recorded = |state: &mut Snapshot, at| {
            let prior = standing(at, Value::Null, &[("object", object(&former, None)), ("origin", json!({ "existing": former }))])?;
            state.records.insert(machine.clone(), prior);
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(json!({ "machines": [web] }), recorded))?;
        let run = Run::new("inventory", trial.host.started);
        let observed = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(inventory(&run, &trial.document, &trial.environment, &trial.host)))?;
        let claims = observed.objects.into_iter().map(|object| (object.identity.id, object.address)).counts();
        assert_eq!(claims, [(former, None), (current, Some(machine))].into_iter().counts(), "{:?}", observed.unread);
        Ok(())
    })
}

#[test]
fn a_machine_of_another_account_is_never_taken_for_a_removed_one() -> Outcome {
    connected(Shelf::digitalocean(stock_droplet), |_, runtime| {
        let machine = "machine:web".parse::<Address>()?;
        let recorded = |state: &mut Snapshot, at| record_machine(state, at, object("7", Some(ORDER)), &json!({ "digitalocean": { "region": "fra1" } }));
        let trial = runtime.block_on(Checkout::recorded(json!({ "retireMachines": retired(&droplet()) }), recorded))?;
        let left = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("another"), || runtime.block_on(trial.destroy(&[])))?;
        let stands = runtime.block_on(trial.holds(&machine))?;
        assert_matches!((stands, left.as_slice()), (true, [Settlement::Unavailable(_)]));
        let removed = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(trial.destroy(&[])))?;
        assert_eq!(removed, [Settlement::Removed], "the login of its own account");
        Ok(())
    })
}

#[rstest]
#[case::machine("droplets", "machine:web", json!({ "capacity": droplet() }), json!({ "retireMachines": retired(&droplet()) }), &[])]
#[case::database("databases", "instance:main/runtime", ordered(), json!({}), &["instance:main/runtime"])]
fn a_removal_deletes_what_a_failed_order_left(#[case] kind: &str, #[case] address: &str, #[case] work: Value, #[case] environment: Value, #[case] named: &[&str]) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        stock_droplet(objects);
        objects.stock("databases", "databases/7", &json!({ "id": "7", "engine": "pg", "version": "18", "status": "online", "region": "fra1", "tags": [owner_tag(ORDER)] }));
    });
    connected(shelf, |_, runtime| {
        let target = address.parse::<Address>()?;
        let recorded = |state: &mut Snapshot, at| {
            let receipt = json!({ "call": 1, "sent": at, "account": "token", "submission": null, "object": object("7", Some(ORDER)) });
            let failed = |order| Request { outcome: Some(Err("no capacity".to_owned())), receipt: Some(receipt), ..order };
            state.records.insert(target.clone(), Record { standing: standing(at, work, &[])?.standing.map(failed), latest: None, .. });
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(environment, recorded))?;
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
        let unnamed = json!({ "identity": { "id": "7", "immutable": "7" }, "owner": ORDER, "account": null });
        let recorded = |state: &mut Snapshot, at| record_machine(state, at, unnamed, &json!({ "hostinger": { "dataCenter": 521 } }));
        let trial = runtime.block_on(Checkout::recorded(json!({ "retireMachines": retired(&vps) }), recorded))?;
        let (plan, settled) = temp_env::with_var("HOSTINGER_API_TOKEN", Some("token"), || runtime.block_on(trial.reviewed(&[])))?;
        assert_matches!(
            plan.actions.as_slice(),
            [(Target::Resource(target), Effect::Machine(ProviderImpact { provider: Provider::Hostinger, allocation: Some(Allocation { removal: Removal::TermEnd, .. }), .. }))] if target == &machine
        );
        assert_matches!(settled.as_slice(), [Settlement::Kept(Reason::Stated(_))]);
        let account = hostinger::Client::connect("token")?;
        let renewals = runtime.block_on(account.subscriptions())?.into_iter().map(|subscription| subscription.is_auto_renewed).collect::<Vec<_>>();
        let servers = runtime.block_on(account.get::<Vec<Value>>(["vps", "v1", "virtual-machines"], &[]))?;
        assert_eq!((renewals, servers.len(), runtime.block_on(trial.holds(&machine))?), (vec![Some(false)], 1, false));
        Ok(())
    })
}

// --- [NETWORKS]

#[rstest]
#[case::another_account("another", true)]
#[case::recorded_account("token", false)]
fn a_network_of_another_account_is_never_ordered_a_second_time(#[case] login: &str, #[case] refused: bool) -> Outcome {
    connected(Shelf::digitalocean(|_| ()), |_, runtime| {
        let name = "main".parse::<Name>()?;
        let address = Address::from(Segment::Network(name.clone()));
        let network = json!({ "id": address, "blocks": ["10.0.0.0/16"], "provider": { "digitalocean.vpc": { "region": "fra1" } } });
        let recorded = |state: &mut Snapshot, at| {
            state.records.insert(address.clone(), standing(at, Value::Null, &[("object", object("vpc-1", Some(ORDER)))])?);
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(json!({ "networks": [network] }), recorded))?;
        let proposal = temp_env::with_var("DIGITALOCEAN_TOKEN", Some(login), || runtime.block_on(trial.plan()))?;
        let inventory = proposal.report().inventory().ok_or("no network inventory")?;
        let rejected = inventory.failures.iter().any(|failure| {
            let DeploymentError::At { subject: Subject::Declared(target), source } = failure else { return false };
            target == &address && matches!(source.as_ref(), DeploymentError::Account(AccountError::Provider(ProviderError::Refused { provider: Provider::Digitalocean, .. })))
        });
        assert_eq!((rejected, inventory.connectivity.contains_key(&name)), (refused, !refused), "{:?}", inventory.failures);
        Ok(())
    })
}

#[rstest]
#[case::with_a_machine_that_leaves_too(&["droplet:7"], false)]
#[case::with_a_machine_of_somebody_else(&["droplet:7", "droplet:99"], true)]
#[case::with_another_object_under_the_number_of_that_machine(&["droplet:7", "loadbalancer:7"], true)]
fn a_subnet_outlasts_a_removal_while_somebody_else_is_in_it(
    #[case] members: &[&str],
    #[case] occupied: bool,
    #[values(&["10.30.1.0/24", "10.30.2.0/24"], &["10.30.2.0/24"], &[])] ranges: &[&str],
) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.publish("subnets", &json!({ "region": "fra1" }));
        stock_droplet(objects);
    });
    connected(shelf, |_, runtime| {
        let (leaving, beside) = ranges.split_last().map_or(("10.30.0.0/16", ranges), |(leaving, beside)| (*leaving, beside));
        let work = async {
            let mut trial = Checkout::of(document(json!({ "networks": [office(ranges)] }))?)?;
            apply(trial.plan().await?).await?;
            let supplier = Client::connect("token")?;
            let leaving = leaving.parse()?;
            join(&supplier, &subnets(&supplier).await?, leaving, members).await?;

            let networks = (!beside.is_empty()).then(|| office(beside)).into_iter().collect::<Vec<_>>();
            trial.document = document(json!({ "networks": networks, "retireMachines": retired(&droplet()) }))?;
            trial.update(|state| record_machine(state, trial.host.started, object("7", Some(ORDER)), &json!({ "digitalocean": { "region": "fra1" } }))).await??;
            let settled = trial.destroy(&[]).await?;
            let unnamed = settled.iter().any(|settlement| matches!(settlement, Settlement::Kept(Reason::Unnamed(_))));
            assert_eq!((subnets(&supplier).await?.contains_key(&leaving), unnamed), (occupied, occupied), "{settled:?}");
            Ok::<_, Box<dyn Error>>(())
        };
        temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(Box::pin(work)))
    })
}

#[rstest]
#[case::with_nobody_in_it(&[])]
#[case::with_a_machine_of_somebody_else(&["droplet:99"])]
fn a_new_subnet_takes_the_range_of_a_former_one_and_no_other_former_one_leaves(#[case] members: &[&str]) -> Outcome {
    connected(Shelf::digitalocean(|objects| objects.publish("subnets", &json!({ "region": "fra1" }))), |_, runtime| {
        let work = async {
            let (original, replacement) = ("10.30.2.0/24", "10.30.2.0/25");
            let mut trial = Checkout::of(document(json!({ "networks": [office(&["10.30.1.0/24", original, "10.30.3.0/24"])] }))?)?;
            apply(trial.plan().await?).await?;
            let supplier = Client::connect("token")?;
            let original = original.parse()?;
            let mut before = subnets(&supplier).await?;
            join(&supplier, &before, original, members).await?;

            trial.document = document(json!({ "networks": [office(&["10.30.1.0/24", replacement])] }))?;
            let proposal = trial.plan().await?;
            let changes = proposal.report().changes.iter().flat_map(|changes| changes.iter());
            let leaving = changes.filter(|change| change.action == Action::Remove).map(|change| &change.address).collect::<BTreeSet<_>>();
            let subnet = "network:office".parse::<Address>()?.child(Segment::Subnet(original));
            let table = subnet.child(Segment::RouteTable);
            let expected = members.is_empty().then_some([&table, &subnet]).into_iter().flatten().collect::<BTreeSet<_>>();
            let failures = &proposal.report().inventory().ok_or("no network inventory")?.failures;
            let blocked = failures.iter().any(|failure| {
                let DeploymentError::At { source, .. } = failure else { return false };
                matches!(source.as_ref(), DeploymentError::Resource { address, .. } if **address == subnet)
            });
            assert_eq!((leaving, blocked), (expected, !members.is_empty()), "{failures:?}");
            let applied = apply(proposal).await;
            let mut held = subnets(&supplier).await?;
            match members {
                [] => {
                    applied?;
                    let former = before.remove(&original).ok_or("missing original subnet")?;
                    let successor = held.remove(&replacement.parse::<IpNet>()?).ok_or("missing replacement subnet")?;
                    assert_ne!(former, successor);
                }
                [_, ..] => assert_matches!(applied, Err(_)),
            }
            assert_eq!(held, before);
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
        let forwarding = "machine:hub/forwarding".parse::<Address>()?;
        let table = "network:office".parse::<Address>()?.child(Segment::Subnet(routed.parse()?)).child(Segment::RouteTable);
        let recorded = |state: &mut Snapshot, at| {
            let leading = |request| Request { dependencies: BTreeSet::from([forwarding.clone()]), ..request };
            state.records.insert(table, Record { standing: standing(at, json!(["0.0.0.0/0"]), &[])?.standing.map(leading), latest: None, .. });
            state.records.insert(forwarding.clone(), standing(at, Value::Null, &[])?);
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(json!({ "machines": [hub], "networks": [office] }), recorded))?;
        let proposal = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(trial.plan()))?;
        let changes = proposal.report().changes.as_ref().ok_or("the plan holds no changes")?;
        assert_eq!(changes.iter().all(|change| change.address != forwarding), stays, "the route table of {routed} leads to the machine: {changes}");
        Ok(())
    })
}

// --- [DATABASES]

#[tokio::test]
async fn provider_administrator_requires_issuer_rotation() -> Outcome {
    let administrator = "instance:main/runtime".parse::<Address>()?;
    let trial = Checkout::recorded(json!({}), |state, at| {
        let ownership = json!({ "category": "postgres", "engine": "postgres", "shares": {} });
        let server = json!({ "ownership": ownership, "secrets": {}, "ports": {}, "shares": {} });
        state.services = read(json!({ "instances": { "main": server } }).to_string().as_bytes())?;
        state.records.insert(administrator.clone(), standing(at, ordered(), &[("object", object(SERVER, Some(ORDER)))])?);
        Ok(())
    })
    .await?;
    let run = Run::new("rotate", trial.host.started);
    let (receipt, failure) = Box::pin(rotate(&run, &trial.document, &trial.host, &trial.environment, BTreeSet::from([administrator.clone()]), None)).await?;
    failure.map_or(Ok(()), Err)?;
    let unsupported = receipt.unsupported.into_keys().collect::<BTreeSet<_>>();
    assert_eq!((receipt.phase, receipt.addresses, unsupported), (Phase::Complete, BTreeSet::new(), BTreeSet::from([administrator])));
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
            let shares = json!({ "shop_db": "app:shop/database:db", "blog_db": "app:blog/database:db" });
            let served = json!({ "ownership": { "category": "postgres", "engine": "postgres", "declared": null, "shares": shares }, "secrets": {}, "ports": {}, "shares": {} });
            state.services = read(json!({ "instances": { "main": served } }).to_string().as_bytes())?;
            let databases = ["app:shop/database:db", "app:blog/database:db"].map(|database| (database, standing(at, Value::Null, &[])));
            for (address, record) in databases.into_iter().chain([("instance:main/runtime", standing(at, ordered(), &[("object", object(SERVER, owner))]))]) {
                state.records.insert(address.parse()?, record?);
            }
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(json!({}), recorded))?;
        let left = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(trial.destroy(&["app:shop/database:db"])))?;
        let pools = runtime.block_on(Client::connect("token")?.list::<Value>(["databases", SERVER, "pools"], []))?;
        let held = |database: &str| pools.iter().filter(|pool| pool.get("db").and_then(Value::as_str) == Some(database)).count();
        assert_eq!((held("shop_db"), held("blog_db")), (1, 2), "the pool of the deleted database alone goes: {left:?}");
        Ok(())
    })
}

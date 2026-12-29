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
use zirbana::provider::Store;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::digitalocean::{Client, owner_tag};
use zirbana_accounts::{Location, Lookup, Owner, Provider, ProviderError, Supplier, azure, hostinger};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, connected};
use zirbana_compute::addresses;
use zirbana_compute::machines::Removal;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::accounts::credentials::{ROOT_KEY, Secret};
use zirbana_deployment::accounts::{AccountError, requirements};
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::Proposal;
use zirbana_deployment::plan::drift::inventory;
use zirbana_deployment::retirement::report::{Allocation, Effect, ProviderImpact, Reason, Settlement, Target};
use zirbana_deployment::retirement::{Retirement, Selection, plan};
use zirbana_deployment::rotation::{Phase, Requested, rotate};
use zirbana_deployment::state::Snapshot;
use zirbana_placement::services::ServicePlacement;
use zirbana_placement_tests::{observed, solved};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{self, Record, Request};

use crate::environments::Checkout;

// --- [MODULES] -------------------------------------------------------------------------

mod costs;

// --- [VALUES] --------------------------------------------------------------------------

const ORDER: Uuid = uuid!("0f3c9a52-7d18-4c6e-b2a4-91e85d07f6c3");

const HOST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEFrGTZGIBXlo14kHzAQ8/8DxTdT92uxYu+4pHZ7LpVu";

const SERVER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";

// --- [FIXTURES] ------------------------------------------------------------------------

fn project(declared: &Value) -> Outcome<Document> { Ok(Project::from_json(&serde_json::to_vec(declared)?)?.into_document()) }

// --- [CREDENTIALS]

fn portfolio() -> Value {
    json!({
        "id": "app:portfolio", "source": { "node": { "path": "./portfolio", "secrets": { "NPM_TOKEN": { "secret": {} }, "DATABASE_URL": { "secret": { "name": "STAGING_DB" } } } } },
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

    async fn holds(&self, address: &Address) -> Outcome<bool> { Ok(self.state().await?.record(address).is_some_and(|record| record.current.is_some())) }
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
    let request = Request { id: ORDER, at, action: Action::Create, work, inputs: Outputs::default(), basis: None, outcome: Some(record::Outcome { at, result: Ok(outputs) }), .. };
    Ok(Record { current: Some(request), .. })
}

fn object(id: &str, owner: Option<Uuid>) -> Value { json!({ "identity": { "id": id, "immutable": id }, "owner": owner, "account": "token" }) }

fn droplet() -> Value { json!({ "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "fra1" } }) }

fn stock_droplet(objects: &mut Objects) { objects.stock("droplets", "droplets/7", &json!({ "id": 7, "status": "off", "region": { "slug": "fra1" }, "tags": [owner_tag(ORDER)] })); }

fn retired(capacity: &Value) -> Value { json!([{ "machine": "machine:web", "capacity": capacity, "providerId": "7", "storage": "delete" }]) }

fn record_machine(state: &mut Snapshot, at: Timestamp, object: Value, capacity: &Value) -> Outcome {
    state.records.insert("machine:web".parse()?, standing(at, json!({ "capacity": capacity }), &[("object", object)])?);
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
    "TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET", "ZIRBANA_MACHINE_WEB_1_KEY", "NPM_TOKEN", "DATABASE_URL",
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
    let root = Secret::Named(ROOT_KEY.parse()?);
    let required = |scope| requirements::required(&document, staging, scope);
    let access = BTreeSet::from([(state, Subject::Backend), (root, Subject::Backend)]);
    assert_eq!(required(requirements::Scope::Access), access);
    let deployed = required(requirements::Scope::Deploy(Vec::new()));
    let added = deployed.difference(&access).flat_map(|(secret, _)| secret.variables()).collect::<BTreeSet<_>>();
    assert_eq!(added, BTreeSet::from(["TAILSCALE_API_KEY", "TAILSCALE_OAUTH_CLIENT_ID", "TAILSCALE_OAUTH_CLIENT_SECRET"].map(Into::into)));
    assert!(deployed.is_superset(&access), "{deployed:?}");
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

#[rstest]
#[case::nothing_set(json!({ "aws.s3": { "bucket": "state" } }), &[], true)]
#[case::nothing_set_under_a_prefix(json!({ "aws.s3": { "bucket": "state", "credential": "TEAM" } }), &[], false)]
#[case::half_a_key(json!({ "aws.s3": { "bucket": "state" } }), &["AWS_ACCESS_KEY_ID"], false)]
#[case::client_id_alone(json!({ "azure.blob": { "account": "shop", "container": "state" } }), &["AZURE_CLIENT_ID"], true)]
#[case::client_id_beside_half_a_github_login(json!({ "azure.blob": { "account": "shop", "container": "state" } }), &["AZURE_CLIENT_ID", "AZURE_GITHUB_TENANT_ID"], false)]
#[case::workload_identity_with_a_tenant_of_no_prefix(
    json!({ "azure.blob": { "account": "shop", "container": "state", "credential": "TEAM" } }),
    &["TEAM_AZURE_CLIENT_ID", "TEAM_AZURE_FEDERATED_TOKEN_FILE", "AZURE_TENANT_ID"],
    false
)]
fn an_incomplete_login_never_falls_back_to_that_of_the_computer(#[case] store: Value, #[case] supplied: &[&str], #[case] signs_in: bool) -> Outcome {
    let store: Store = serde_path_to_error::deserialize(store)?;
    let opened = requirements::unheld([(Secret::from(&store), Subject::Backend)], |name| supplied.contains(&name), true);
    assert_eq!(opened.is_ok(), signs_in, "{opened:?}");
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
    let url = json!({ "output": { "from": "app:web/process:web", "field": "url" } });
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
    let site = Site::from(daemon.clone()).keys(&["env", "URL", "join", "parts"]).index(0);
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

#[tokio::test]
async fn a_plan_refuses_the_public_url_of_a_program_without_a_public_route_in_a_build() -> Outcome {
    let url = |process: &str| json!({ "output": { "from": format!("app:api/process:{process}"), "field": "publicUrl" } });
    let document = json!({
        "schema": Version::VERSION, "backend": "tools",
        "apps": [
            { "id": "app:api", "source": { "node": { "path": "api" } }, "processes": { "web": { "port": 8080 }, "admin": { "port": 8081 } } },
            { "id": "app:site", "source": { "node": { "path": "site", "env": { "PUBLIC_API": url("web"), "ADMIN": url("admin") }, "secrets": { "NPM_TOKEN": { "secret": {} } } } } }
        ],
        "environments": [{
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } }],
            "zone": { "externalZone": { "id": "zone:example.com" } },
            "ingress": { "machine": "machine:web" },
            "routes": [{ "target": "app:api/process:web" }, { "target": "app:api/process:admin", "subdomain": "admin", "visibility": "private" }]
        }]
    });
    let trial = Checkout::of(project(&document)?)?;
    let proposal = trial.plan().await?;
    let failures = &proposal.report().inventory().ok_or("no inventory for production")?.failures;
    let refusals = failures.iter().filter_map(|failure| if let DeploymentError::Refused { refusals, .. } = failure { Some(refusals.iter()) } else { None }).flatten();
    let site = "app:site".parse::<Address>()?;
    let sites = refusals.map(|refusal| &refusal.at).filter(|at| at.subject == Subject::Declared(site.clone()) && !at.field.0.is_empty()).unique().collect::<Vec<_>>();
    assert_eq!(sites, [&Site::from(site.clone()).keys(&["source", "node", "env", "ADMIN"])], "{failures:?}");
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
        let recorded = |state: &mut Snapshot, at| record_machine(state, at, object("7", Some(ORDER)), &droplet());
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
#[case::machine(("droplets", "7"), "machine:web", json!({ "capacity": droplet() }), json!({ "retireMachines": retired(&droplet()) }), &[])]
#[case::database(("databases", "7"), "instance:main/runtime", ordered(), json!({}), &["instance:main/runtime"])]
#[case::zone(("domains", "example.com"), "zone:example.com", json!({ "digitalocean.zone": { "id": "zone:example.com" } }), json!({}), &[])]
fn a_removal_deletes_what_a_failed_order_left(#[case] (kind, id): (&str, &str), #[case] address: &str, #[case] work: Value, #[case] environment: Value, #[case] named: &[&str]) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        stock_droplet(objects);
        objects.stock("databases", "databases/7", &json!({ "id": "7", "engine": "pg", "version": "18", "status": "online", "region": "fra1", "tags": [owner_tag(ORDER)] }));
        objects.stock("domains", "domains/example.com", &json!({ "name": "example.com" }));
    });
    connected(shelf, |_, runtime| {
        let target = address.parse::<Address>()?;
        let recorded = |state: &mut Snapshot, at| {
            let receipt = json!({ "call": 1, "sent": at, "account": "token", "submission": null, "object": object(id, Some(ORDER)) });
            let failed = |order| Request { outcome: Some(record::Outcome { at, result: Err("no capacity".to_owned()) }), receipt: Some(receipt.clone()), ..order };
            state.records.insert(target.clone(), standing(at, work, &[])?.map(failed));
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
        let recorded = |state: &mut Snapshot, at| record_machine(state, at, unnamed, &vps);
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

#[test]
fn an_address_moves_to_another_interface_of_a_server_before_its_first_login() -> Outcome {
    const GROUP: &str = "/subscriptions/prod/resourceGroups/shop/providers";
    const MACHINE: &str = "Microsoft.Compute/virtualMachines/web";
    const CARD: &str = "Microsoft.Network/networkInterfaces/web";
    const FRONT: &str = "Microsoft.Network/publicIPAddresses/front";
    let shelf = Shelf::azure(|objects| {
        let configuration = |name: &str, held: Value| {
            let properties = json!({ "primary": name == "main", "privateIPAddressVersion": "IPv4", "publicIPAddress": held });
            json!({ "id": format!("{GROUP}/{CARD}/ipConfigurations/{name}"), "properties": properties })
        };
        let configurations = [configuration("main", json!({ "id": format!("{GROUP}/{FRONT}") })), configuration("second", Value::Null)];
        for (kind, part, properties) in [
            ("virtualMachines", MACHINE, json!({ "vmId": "web", "networkProfile": { "networkInterfaces": [{ "id": format!("{GROUP}/{CARD}") }] } })),
            ("networkInterfaces", CARD, json!({ "virtualMachine": { "id": format!("{GROUP}/{MACHINE}") }, "ipConfigurations": configurations })),
            ("publicIPAddresses", FRONT, json!({ "resourceGuid": "front", "ipAddress": "203.0.113.7" })),
        ] {
            let id = format!("{GROUP}/{part}");
            let resource = json!({ "id": id, "name": part, "location": "westus", "etag": "1", "tags": { "owning-request": ORDER }, "properties": properties });
            objects.stock(kind, &id.trim_start_matches('/').to_ascii_lowercase(), &resource);
        }
    });
    connected(shelf, |_, runtime| {
        let object = |part: &str, immutable: &str| json!({ "identity": { "id": format!("{GROUP}/{part}"), "immutable": immutable }, "owner": ORDER });
        let [main, second] = ["main", "second"].map(|name| format!("{GROUP}/{CARD}/ipConfigurations/{name}"));
        let server = object(MACHINE, "web");
        let launch = json!({ "image": { "id": "debian-13" }, "networkInterface": format!("{GROUP}/{CARD}") });
        let size = json!({ "azure.virtualMachine": { "subscription": "prod", "region": "westus", "size": "Standard_DS3_v2", "resourceGroup": "shop", "launch": launch } });
        let web = json!({ "id": "machine:web", "capacity": size, "connection": { "user": "deploy", "identity": { "sshAgent": {} } } });
        let declared = json!({ "machines": [web], "addresses": [{ "id": "address:front", "on": "machine:web", "interface": second }] });
        let recorded = |state: &mut Snapshot, at| {
            let attachment = json!({ "machine": "machine:web", "object": server, "interface": main });
            state.records.insert("machine:web".parse()?, standing(at, Value::Null, &[("object", server.clone())])?);
            state.records.insert("address:front".parse()?, standing(at, Value::Null, &[("object", object(FRONT, "front"))])?);
            state.records.insert("address:front/attachment".parse()?, standing(at, json!("machine:web"), &[("attachment", attachment)])?);
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(declared, recorded))?;
        let applying = async { apply(trial.plan().await?).await };
        let login = [("AZURE_ACCESS_TOKEN", Some("token")), ("AZURE_AUTHORITY_HOST", Some("login.microsoftonline.com")), ("SSH_AUTH_SOCK", None)];
        let applied = temp_env::with_vars(login, || runtime.block_on(applying));
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        let supplier: &dyn Supplier<addresses::Address> = &subscription;
        let front = runtime.block_on(supplier.read(Lookup::Id("front")))?.ok_or("the address is gone")?;
        let interfaces = front.observed.assigned.into_iter().filter_map(|held| held.interface).collect::<Vec<_>>();
        assert_eq!(interfaces, [second], "no login has reached the server yet, and its address waits for none: {applied:?}");
        Ok(())
    })
}

#[rstest]
#[case::at_the_same_address(json!({ "ssh": { "host": "::ffff:203.0.113.7" } }), json!({}), true)]
#[case::with_the_same_host_key(json!({ "ssh": { "host": "web.example.com" } }), json!({ "host": { "hostKey": HOST_KEY } }), true)]
#[case::under_another_user(json!({ "ssh": { "host": "203.0.113.7", "user": "deploy" } }), json!({}), false)]
#[case::behind_another_port(json!({ "ssh": { "host": "203.0.113.7", "port": 2222 } }), json!({}), false)]
#[tokio::test]
async fn a_login_that_another_environment_uses_is_never_rotated(#[case] capacity: Value, #[case] connection: Value, #[case] is_shared: bool) -> Outcome {
    let (web, name) = ("machine:web".parse::<Address>()?, "web".parse()?);
    let trial = Checkout::of(project(&json!({
        "schema": Version::VERSION, "backend": "tools",
        "environments": [
            { "id": "environment:production", "machines": [{ "id": web, "capacity": { "ssh": { "host": "203.0.113.7" } } }] },
            { "id": "environment:staging", "machines": [{ "id": "machine:api", "capacity": capacity, "connection": connection }] }
        ]
    }))?)?;
    trial.update(|state| state.hosts.insert(name, HOST_KEY.to_owned())).await?;
    let rotated =
        Box::pin(rotate(&Run::new("rotate", trial.host.started), &trial.document, &trial.host, &trial.environment, Requested { addresses: BTreeSet::from([web.clone()]), ..Requested::default() }))
            .await;
    let unsupported = rotated.map(|(receipt, _)| receipt.unsupported.into_keys().collect::<BTreeSet<_>>());
    assert_eq!(unsupported.ok(), is_shared.then(|| BTreeSet::from([web])), "without a key, a login of its own fails at the first connection");
    Ok(())
}

#[rstest]
#[case::selected_by_its_address("app:web/database:db")]
#[case::selected_by_its_app("app:web")]
#[tokio::test]
async fn a_login_of_a_server_that_another_team_runs_is_left_to_that_team(#[case] selected: Address) -> Outcome {
    let endpoint = json!({ "fields": { "url": "postgresql://web:indigo@billing.invalid:5432/web" }, "owner": "billing" });
    let trial = Checkout::of(project(&json!({
        "schema": Version::VERSION, "backend": "tools",
        "apps": [{ "id": "app:web", "source": { "node": { "path": "web" } }, "processes": { "web": {} }, "resources": { "db": { "postgres": {} } } }],
        "environments": [{
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } }],
            "overrides": [{ "app": "app:web", "resources": { "db": { "endpoint": endpoint } } }]
        }]
    }))?)?;
    let run = Run::new("rotate", trial.host.started);
    let (receipt, failure) = Box::pin(rotate(&run, &trial.document, &trial.host, &trial.environment, Requested { addresses: BTreeSet::from([selected]), ..Requested::default() })).await?;
    failure.map_or(Ok(()), Err)?;
    let unsupported = receipt.unsupported.into_keys().collect::<BTreeSet<_>>();
    assert_eq!((receipt.phase, receipt.addresses, unsupported), (Phase::Complete, BTreeSet::new(), BTreeSet::from(["app:web/database:db".parse()?])));
    Ok(())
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
            trial.update(|state| record_machine(state, trial.host.started, object("7", Some(ORDER)), &droplet())).await??;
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

#[tokio::test]
async fn the_plan_names_the_public_subnet_before_an_aws_login() -> Outcome {
    let network = json!({
        "id": "network:office", "blocks": ["10.30.0.0/16"], "provider": { "aws.vpc": { "region": "eu-west-1", "credential": "UNSET" } },
        "subnets": [
            { "cidr": "10.30.1.0/24", "location": "eu-west-1a" },
            { "cidr": "10.30.2.0/24", "location": "eu-west-1a", "nat": { "uplink": "10.30.1.0/24" } }
        ]
    });
    let trial = Checkout::of(document(json!({ "networks": [network] }))?)?;
    let proposal = trial.plan().await?;
    let printed = proposal.report().to_string();
    assert!(printed.contains("internet gateway") && printed.contains("10.30.1.0/24 routes 0.0.0.0/0 through"), "{printed}");
    assert!(printed.contains("new machines in 10.30.1.0/24 get public IPv4 addresses"), "{printed}");
    assert!(!printed.contains("new machines in 10.30.2.0/24 get public IPv4 addresses"), "{printed}");
    Ok(())
}

#[test]
fn digitalocean_peering_does_not_order_routes_between_populated_subnets() -> Outcome {
    connected(
        Shelf::digitalocean(|objects| {
            for id in [7, 8] {
                objects.stock("droplets", &format!("droplets/{id}"), &json!({ "id": id, "region": { "slug": "fra1" } }));
            }
        }),
        |_, runtime| {
            let machine = |name, id| json!({ "id": name, "existing": id, "capacity": droplet(), "connection": { "identity": { "sshAgent": {} } } });
            let network = |id: &str, block: &str, subnet: &str, host: &str, peers: &[&str]| {
                json!({
                    "id": id, "blocks": [block], "provider": { "digitalocean.vpc": { "region": "fra1" } },
                    "operators": ["198.51.100.0/24"], "subnets": [{ "cidr": subnet, "machines": [host] }], "peers": peers
                })
            };
            let local = network("network:office", "10.30.0.0/16", "10.30.1.0/24", "machine:web", &["network:depot"]);
            let remote = network("network:depot", "10.40.0.0/16", "10.40.1.0/24", "machine:data", &[]);
            let trial = Checkout::of(document(json!({ "networks": [local, remote], "machines": [machine("machine:web","7"), machine("machine:data","8")] }))?)?;
            let proposal = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(trial.plan()))?;
            let changes = proposal.report().changes.as_ref().ok_or("the plan holds no changes")?;
            let table = "network:office".parse::<Address>()?.child(Segment::Subnet("10.30.1.0/24".parse()?)).child(Segment::RouteTable);
            let destinations = changes.iter().find(|change| change.address == table).map(|change| &change.work);
            assert_eq!(destinations, Some(&json!([])), "DigitalOcean supplies the routes to the peer");
            Ok(())
        },
    )
}

fn warns_about_connections(proposal: &Proposal<'_>, address: &Address) -> Outcome {
    let plan = proposal.report();
    let changes = plan.changes.as_ref().ok_or_else(|| format!("the plan holds no changes: {plan}"))?;
    let change = changes.iter().find(|change| change.address == *address).ok_or_else(|| format!("the plan omitted {address}: {plan}"))?;
    assert_eq!(change.interruption, zirbana_provisioning::graph::Interruption::Connections, "{plan}");
    let printed = change.to_string();
    assert!(printed.contains("interruption: connections") && plan.to_string().contains(&printed), "{plan}");
    Ok(())
}

#[test]
fn a_gateway_resize_warns_that_connections_can_break() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        ["vpcs", "subnets", "vpc_nat_gateways"].into_iter().for_each(|kind| objects.publish(kind, &json!({ "region": "fra1" })));
    });
    connected(shelf, |_, runtime| {
        let work = async {
            let sized = |size: u64| {
                let network = json!({
                    "id": "network:office", "blocks": ["10.30.0.0/16"], "provider": { "digitalocean.vpc": { "region": "fra1" } },
                    "subnets": [{ "cidr": "10.30.1.0/24", "nat": { "size": size } }]
                });
                document(json!({ "networks": [network] }))
            };
            let mut trial = Checkout::of(sized(1)?)?;
            apply(trial.plan().await?).await?;
            trial.document = sized(2)?;
            let proposal = trial.plan().await?;
            let gateway = "network:office".parse::<Address>()?.child(Segment::Subnet("10.30.1.0/24".parse()?)).child(Segment::Gateway);
            warns_about_connections(&proposal, &gateway)
        };
        temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(Box::pin(work)))
    })
}

#[test]
fn changing_the_firewall_of_an_occupied_subnet_warns_that_connections_can_break() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.publish("subnets", &json!({ "region": "fra1" }));
        objects.stock("droplets", "droplets/7", &json!({ "id": 7, "status": "active", "region": { "slug": "fra1" } }));
    });
    connected(shelf, |_, runtime| {
        let work = async {
            let cidr = "10.30.1.0/24";
            let mut trial = Checkout::of(document(json!({ "networks": [office(&[cidr])] }))?)?;
            apply(trial.plan().await?).await?;
            let supplier = Client::connect("token")?;
            join(&supplier, &subnets(&supplier).await?, cidr.parse()?, &["droplet:7"]).await?;
            let machine = json!({
                "id": "machine:web", "connection": { "user": "deploy", "identity": { "sshAgent": {} } },
                "capacity": { "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "fra1", "launch": { "image": "ubuntu-24-04-x64" } } }
            });
            let network = json!({
                "id": "network:office", "blocks": ["10.30.0.0/16"], "provider": { "digitalocean.vpc": { "region": "fra1" } },
                "operators": ["198.51.100.0/24"], "subnets": [{ "cidr": cidr, "machines": ["machine:web"] }]
            });
            trial.document = document(json!({ "networks": [network], "machines": [machine] }))?;
            let firewall = "network:office".parse::<Address>()?.child(Segment::Ingress);
            warns_about_connections(&trial.plan().await?, &firewall)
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
            state.records.insert(table, standing(at, json!(["0.0.0.0/0"]), &[])?.map(leading));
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
    let (receipt, failure) = Box::pin(rotate(&run, &trial.document, &trial.host, &trial.environment, Requested { addresses: BTreeSet::from([administrator.clone()]), ..Requested::default() })).await?;
    failure.map_or(Ok(()), Err)?;
    let unsupported = receipt.unsupported.into_keys().collect::<BTreeSet<_>>();
    assert_eq!((receipt.phase, receipt.addresses, unsupported), (Phase::Complete, BTreeSet::new(), BTreeSet::from([administrator])));
    Ok(())
}

#[test]
fn a_server_stays_while_a_restore_from_it_is_unfinished() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        let server = json!({ "id": SERVER, "engine": "pg", "version": "18", "status": "online", "region": "fra1", "tags": [owner_tag(ORDER)] });
        objects.stock("databases", &format!("databases/{SERVER}"), &server);
    });
    connected(shelf, |_, runtime| {
        let (server, restore) = ("instance:main/runtime".parse::<Address>()?, "instance:main/backup".parse::<Address>()?);
        let recorded = |state: &mut Snapshot, at| {
            let source = object(SERVER, Some(ORDER));
            let capacity = json!({ "size": "db-s-1vcpu-1gb", "nodes": 1, "storageBytes": null });
            let order = json!({
                "offering": ordered().get("provider"), "source": source, "point": { "time": "2026-12-24T14:05:00Z" }, "region": "fra1",
                "capacity": capacity, "network": null, "sources": null
            });
            state.records.insert(server.clone(), standing(at, ordered(), &[("object", source)])?);
            state.records.entry(restore.clone()).or_default().intend(&restore, Action::Create, order, Value::Null, None)?;
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(json!({}), recorded))?;
        let refused = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(trial.destroy(&["instance:main/runtime"])));
        let left = runtime.block_on(Client::connect("token")?.list::<Value>(["databases"], []))?;
        assert_eq!((left.len(), runtime.block_on(trial.holds(&server))?), (1, true));
        let refusal = refused.err().and_then(|error| error.downcast::<DeploymentError>().ok());
        assert_matches!(refusal.as_deref(), Some(DeploymentError::Destination { name, .. }) if name == "instance:main/runtime");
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

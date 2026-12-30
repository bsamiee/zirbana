use core::{assert_matches, error::Error, iter, net::Ipv4Addr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use http::Method;
use ipnet::IpNet;
use itertools::{Itertools, process_results};
use jiff::Timestamp;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use url::Host;
use uuid::{Uuid, uuid};
use zirbana::decoding::read;
use zirbana::errors::{Site, Subject};
use zirbana::hosting::HostedService;
use zirbana::machine::Capacity;
use zirbana::names::Name;
use zirbana::network::Mesh;
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::{Document, Project, project::Version};
use zirbana_accounts::digitalocean::{Client, owner_tag};
use zirbana_accounts::{Identity, Location, Lookup, ObjectReference, Owner, Provider, ProviderError, Resource, Supplier, azure, cloudflare, hostinger};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, connected};
use zirbana_compute::addresses;
use zirbana_compute::machines::{Lifecycle, Machine};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::accounts::credentials::{ROOT_KEY, Secret};
use zirbana_deployment::accounts::{AccountError, Secrets, requirements};
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::drift::{self, inventory};
use zirbana_deployment::plan::{Intended, Proposal};
use zirbana_deployment::retirement::report::{Effect, Reason, Settlement, Target};
use zirbana_deployment::retirement::{Retirement, Selection, plan};
use zirbana_deployment::rotation::{Requested, rotate};
use zirbana_deployment::state::Snapshot;
use zirbana_deployment::state::work::machines::MachineOrder;
use zirbana_deployment::state::work::meshes::{ConnectedMesh, JoinedMesh, MembershipRequest, MeshConfiguration, WireguardNetwork};
use zirbana_deployment::state::work::networks::{NetworkDetails, NetworkPart};
use zirbana_deployment::state::work::rotation::Phase;
use zirbana_deployment::state::work::servers::{AdmittedMachine, HostedDetails, HostedServer, PoolAccess, PublicEndpoint, RestoredServer};
use zirbana_deployment::state::work::storage::{AddressDetails, AttachedServer, Attachment};
use zirbana_deployment::state::work::{self, Infrastructure, Supplied, Work};
use zirbana_dns::zones::Zone;
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::{self, Billing, CopyMethod, Copying, Point, Server};
use zirbana_placement::connection::DatabaseEndpoint;
use zirbana_placement::services::ServicePlacement;
use zirbana_placement_tests::{observed, solved};
use zirbana_postgres::connection::{NamedPool, Pool, Tls};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{self, Orders, Record, Request};
use zirbana_virtual_networks::resources::Network;
use zirbana_virtual_networks::topology::{PartSpec, RouteTarget};

use crate::environments::{Checkout, runtime};

// --- [MODULES] -------------------------------------------------------------------------

mod branches;
mod costs;

// --- [VALUES] --------------------------------------------------------------------------

const ORDER: Uuid = uuid!("0f3c9a52-7d18-4c6e-b2a4-91e85d07f6c3");

const HOST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEFrGTZGIBXlo14kHzAQ8/8DxTdT92uxYu+4pHZ7LpVu";

const SERVER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";

const PORT: NonZero<u16> = NonZero::new(25_061).unwrap();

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
        "mesh": { "tailscale.tailnet": { "tailnet": "example.org" } },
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

fn archiving(backup: &Value) -> Value {
    json!({
        "schema": Version::VERSION, "backend": "tools",
        "apps": [{ "id": "app:shop", "source": { "node": { "path": "shop" } }, "processes": { "web": {} }, "resources": { "db": { "postgres": {} } } }],
        "environments": [{
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } }],
            "backup": backup
        }]
    })
}

impl Checkout {
    async fn recorded(named: Value, recorded: impl FnOnce(&mut Snapshot, Timestamp) -> Outcome) -> Outcome<Self> {
        let trial = Self::of(document(named)?)?;
        trial.update(|state| recorded(state, trial.host.started)).await??;
        Ok(trial)
    }

    async fn destroy(&self, data: &[&str]) -> Outcome<Vec<Settlement>> { self.reviewed(data).await.map(|(_, settled)| settled) }

    async fn intended(&self) -> Result<Intended<'_>, DeploymentError> { Box::pin(Intended::read(&Run::new("plan", Timestamp::now()), &self.document, &self.environment, &self.host)).await }

    async fn plan<'held>(&'held self, intended: &'held Intended<'_>) -> Result<Proposal<'held>, DeploymentError> {
        Box::pin(Proposal::prepare(&Run::new("plan", Timestamp::now()), intended, &Apps::new(), &self.host)).await
    }

    async fn reviewed(&self, data: &[&str]) -> Outcome<(Retirement, Vec<Settlement>)> {
        let (run, data) = (Run::new("destroy", Timestamp::now()), data.iter().map(|address| address.parse()).collect::<Result<BTreeSet<Address>, _>>()?);
        let planned = Box::pin(plan(&run, &self.document, &self.environment, &self.host, Selection::Obsolete { data })).await?;
        let applied = Box::pin(planned.apply(&run, &self.document, &self.host)).await?;
        Ok((planned, applied.outcomes.into_iter().map(|outcome| outcome.settlement).collect()))
    }

    async fn holds(&self, address: &Address) -> Outcome<bool> { Ok(self.state().await?.record(address).is_some_and(|record| !record.is_vacant())) }
}

async fn apply(proposal: Proposal<'_>) -> Result<(), DeploymentError> {
    let applied = Box::pin(proposal.apply(&Run::new("apply", Timestamp::now()))).await?;
    DeploymentError::all(applied.outcome.into_errors())
}

fn document(mut named: Value) -> Outcome<Document> {
    named.as_object_mut().ok_or("expected an environment")?.insert("id".to_owned(), "environment:production".into());
    project(&json!({ "schema": Version::VERSION, "backend": "tools", "environments": [named] }))
}

pub(crate) fn standing(at: Timestamp, work: Work, outputs: work::Outputs) -> Record<Infrastructure> {
    let request = Request { id: ORDER, at, action: Action::Create, work, basis: None, outcome: Some(record::Outcome { at, result: Ok(Outputs::new(outputs)) }), .. };
    Record { current: Some(request), .. }
}

fn left_order(at: Timestamp, object: &ObjectReference, work: Value) -> Outcome<Record<Infrastructure>> {
    let answer = json!({ "failed": { "object": object, "reason": "no capacity" } });
    let order = json!({ "ask": { "kind": object.kind, "effect": "create" }, "order": { "owner": ORDER, "dispatch": { "at": at, "account": object.account } }, "answer": answer });
    let orders = Orders::deserialize(json!([order]))?;
    let failed = |request| Request { outcome: Some(record::Outcome { at, result: Err("no capacity".to_owned()) }), orders, ..request };
    let left = standing(at, Work::deserialize(work)?, work::Outputs::None).current.map(failed);
    Ok(Record { abandoned: left.into_iter().collect(), .. })
}

fn object<T: Resource>(id: &str, owner: Option<Uuid>) -> ObjectReference {
    ObjectReference { account: Some("token".to_owned()), ..ObjectReference::new::<T>(Identity { id: id.to_owned(), immutable: id.to_owned() }, owner) }
}

fn droplet() -> Value { json!({ "digitalocean.droplet": { "size": "s-1vcpu-1gb", "region": "fra1" } }) }

fn stock_droplet(objects: &mut Objects) { objects.stock("droplets", "droplets/7", &json!({ "id": 7, "status": "off", "region": { "slug": "fra1" }, "tags": [owner_tag(ORDER)] })); }

fn retired(capacity: &Value) -> Value { json!([{ "machine": "machine:web", "capacity": capacity, "providerId": "7", "storage": "delete" }]) }

fn record_machine(state: &mut Snapshot, at: Timestamp, object: ObjectReference, capacity: &Value) -> Outcome {
    let order = MachineOrder { capacity: Capacity::deserialize(capacity)?, origin: Origin::Create, login: None, boot: None };
    state.records.insert("machine:web".parse()?, standing(at, order.into(), work::Outputs::Machine(Supplied { object, origin: Origin::Create, details: () })));
    Ok(())
}

fn ordered() -> Value {
    json!({ "instance": "main", "resource": "db-0", "provider": { "digitalocean.postgres": { "size": "db-s-1vcpu-1gb", "region": "fra1" } }, "major": 18, "consumers": [], "origin": {} })
}

fn hosted(at: Timestamp, owner: Option<Uuid>, endpoint: Option<PublicEndpoint>, pools: Option<PoolAccess>) -> Outcome<Record<Infrastructure>> {
    let supplied = Supplied { object: object::<Server>(SERVER, owner), origin: Origin::Create, details: HostedDetails { sources: None, machines: BTreeMap::new(), endpoint, pools } };
    Ok(standing(at, HostedServer::deserialize(ordered())?.into(), work::Outputs::HostedServer(supplied)))
}

fn at(host: &str) -> Host<String> { Host::Domain(host.to_owned()) }

fn public_endpoint() -> PublicEndpoint { PublicEndpoint { host: at("db.example"), port: PORT, tls: Tls::Authority("its certificate".to_owned()) } }

fn named(pools: impl IntoIterator<Item = (String, NamedPool)>) -> Pool {
    let pools = pools.into_iter().collect::<BTreeMap<_, _>>();
    Pool::Named(Some(("shop_db".to_owned(), pools)).filter(|(_, pools)| !pools.is_empty()).into_iter().collect())
}

fn pool() -> NamedPool { NamedPool { host: at("db.example"), port: PORT, database: "pool-1".to_owned() } }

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

#[rstest]
#[case::by_nobody(&[], &[""])]
#[case::by_a_controller_with_a_file_of_its_own(&[("machine:web", None)], &[])]
#[case::by_two_of_which_one_gets_no_login(
    &[("machine:ops", Some("")), ("machine:web", None)],
    &["machine:ops environment:production", "machine:ops environment:production", "machine:ops instance:main"]
)]
#[case::from_a_source_without_the_login_of_the_branches(
    &[("machine:web", Some("NEON_API_KEY B2_APPLICATION_KEY_ID B2_APPLICATION_KEY"))],
    &["machine:web environment:production"]
)]
#[case::from_a_source_with_every_login(&[("machine:web", Some("NEON_API_KEY B2_APPLICATION_KEY_ID B2_APPLICATION_KEY COPIES_NEON_API_KEY"))], &[])]
fn scheduled_archives_of_a_server_at_a_supplier_need_controllers_with_every_login(#[case] controllers: &[(&str, Option<&str>)], #[case] refused: &[&str]) -> Outcome {
    let size = json!({ "min": 0.25, "max": 2 });
    let branches = json!({ "neon.postgres": { "region": "aws-eu-central-1", "size": size, "credential": "COPIES" } });
    let mut declared = archiving(&json!({ "store": { "backblaze.b2": { "bucket": "tools-backup" } }, "sanitized": { "every": "1d", "keep": "7d" }, "branches": branches }));
    declared["apps"][0]["resources"]["db"]["postgres"] = json!({ "copies": {} });
    let (document, server) = (project(&declared)?, HostedService::deserialize(json!({ "neon.postgres": { "region": "aws-eu-central-1", "size": size } }))?);
    let environment = document.environments.first().ok_or("no declared environment")?;
    let controllers = controllers.iter().map(|(machine, held)| {
        let held = held.map(|names| Secrets::new(names.split_whitespace().map(|name| (name.to_owned(), "token".into())).collect(), false));
        Ok::<_, Box<dyn Error>>((machine.parse::<Id<{ Kind::Machine }>>()?, held))
    });
    let controllers = controllers.collect::<Result<BTreeMap<_, _>, _>>()?;
    let refusals = requirements::sanitizing(environment, [(&"main".parse::<Name>()?, Some(&server))], &controllers).err();
    let related = refusals.into_iter().flatten().map(|refusal| refusal.related.into_vec()).sorted().collect::<Vec<_>>();
    let expected = refused.iter().map(|sites| sites.split_whitespace().map(|site| Ok::<_, Box<dyn Error>>(Site::from(site.parse::<Address>()?))).collect::<Outcome<Vec<_>>>());
    assert_eq!(related, expected.collect::<Outcome<Vec<_>>>()?.into_iter().sorted().collect::<Vec<_>>());
    Ok(())
}

#[rstest]
#[case::by_nobody(&[], &[""])]
#[case::from_a_source_without_the_login_of_the_branches(&[("machine:web", "B2_APPLICATION_KEY_ID B2_APPLICATION_KEY")], &["`machine:web` `environment:production`"])]
#[case::from_a_source_with_every_login(&[("machine:web", "B2_APPLICATION_KEY_ID B2_APPLICATION_KEY COPIES_NEON_API_KEY")], &[])]
fn scheduled_branches_of_archives_from_machines_need_controllers_with_the_login_of_the_branches(#[case] controllers: &[(&str, &str)], #[case] refused: &[&str]) -> Outcome {
    let branches = json!({ "neon.postgres": { "region": "aws-eu-central-1", "size": { "min": 0.25, "max": 2 }, "credential": "COPIES" } });
    let mut declared = archiving(&json!({ "store": { "backblaze.b2": { "bucket": "tools-backup" } }, "sanitized": { "every": "1d", "keep": "7d" }, "branches": branches }));
    declared["apps"][0]["resources"]["db"]["postgres"] = json!({ "copies": {} });
    let document = project(&declared)?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let controllers = controllers.iter().map(|(machine, names)| {
        let held = Secrets::new(names.split_whitespace().map(|name| (name.to_owned(), "token".into())).collect(), false);
        Ok::<_, Box<dyn Error>>((machine.parse::<Id<{ Kind::Machine }>>()?, Some(held)))
    });
    let controllers = controllers.collect::<Result<BTreeMap<_, _>, _>>()?;
    let refusals = requirements::sanitizing(environment, [(&"main".parse::<Name>()?, None)], &controllers).err();
    let related = refusals.into_iter().flatten().map(|refusal| refusal.related.iter().map(ToString::to_string).join(" ")).collect::<Vec<_>>();
    assert_eq!(related, refused);
    Ok(())
}

#[test]
fn a_build_needs_the_secrets_of_an_app_it_reads_as_a_context_and_the_identity_for_its_buildkit_server() -> Outcome {
    let web = json!({ "id": "app:web", "source": { "node": { "path": "./web", "secrets": { "NPM_TOKEN": { "secret": { "name": "WEB_TOKEN" } } } } }, "processes": { "serve": {} } });
    let api = json!({ "id": "app:api", "source": { "dockerfile": { "path": "api/Dockerfile", "contexts": { "ui": { "app": "app:web" } } } }, "processes": { "serve": {} } });
    let server = json!({ "buildkit": { "endpoint": "tcp://builder.internal:1234", "tls": { "credential": "BUILDER" } } });
    let production =
        json!({ "id": "environment:production", "apps": ["app:api"], "builds": { "builders": [server] }, "machines": [{ "id": "machine:one", "capacity": { "ssh": { "host": "203.0.113.7" } } }] });
    let document = project(&json!({ "schema": Version::VERSION, "backend": "tools", "apps": [web, api], "environments": [production] }))?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let wanted = requirements::required(&document, environment, requirements::Scope::Deploy(Vec::new()));
    let needed = wanted.iter().flat_map(|(secret, reader)| secret.variables().map(move |name| (name.into_owned(), reader.clone())));
    let needed = needed.filter(|(name, _)| !name.starts_with("ZIRBANA_MACHINE")).collect::<BTreeSet<_>>();
    let reader = |app: &str, name: &str| Ok::<_, Box<dyn Error>>((name.to_owned(), Subject::Declared(app.parse()?)));
    let expected = [reader("app:api", "BUILDER_CERTIFICATE")?, reader("app:api", "BUILDER_KEY")?, reader("app:web", "WEB_TOKEN")?];
    assert_eq!(needed, BTreeSet::from(expected));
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

#[rstest]
#[case::nothing_in_its_place(json!({}))]
#[case::a_mesh_without_an_account(json!({ "mesh": { "wireguard.network": { "range": "10.77.0.0/24" } } }))]
fn a_mesh_that_the_state_still_holds_needs_its_login(#[case] named: Value) -> Outcome {
    let (runtime, mesh) = (runtime()?, Address::from(Segment::Mesh(ORDER)));
    let former = serde_path_to_error::deserialize::<_, Mesh>(json!({ "tailscale.tailnet": { "tailnet": "example.org", "credential": "OFFICE" } }))?;
    let recorded = |state: &mut Snapshot, at| {
        let connected = standing(at, Work::Mesh(MeshConfiguration::Account(former)), work::Outputs::Mesh(ConnectedMesh::Rules(BTreeMap::new())));
        state.records.insert(mesh.clone(), connected);
        Ok(())
    };
    let trial = runtime.block_on(Checkout::recorded(named, recorded))?;
    let intended = runtime.block_on(trial.intended())?;
    let proposal = runtime.block_on(trial.plan(&intended))?;
    let inventory = proposal.report().inventory().ok_or("the plan holds no inventory")?;
    assert_eq!(inventory.missing.iter().map(|missing| &missing.refusal.at.subject).collect::<Vec<_>>(), [&Subject::Declared(mesh)]);
    Ok(())
}

#[test]
fn only_the_selected_apps_hosted_instance_needs_its_own_credential() -> Outcome {
    let document = project(&hosted_storage())?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let placement = solved(&document, environment, observed(environment))?;
    let instances = &placement.resources.instances;
    let hosted = instances.iter().filter(|instance| instance.hosting.provider().is_some()).exactly_one().map_err(|_| "expected a single hosted instance")?;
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
#[case::through_the_store(json!({ "stores": [{ "on": "machine:guest", "listen": "127.0.0.1:4318", "endpoint": "https://receiver.example.org" }] }), false)]
fn only_direct_exporters_need_the_collectors_header(#[case] collection: Value, #[case] direct: bool) -> Outcome {
    let token = "OTLP_TOKEN".parse()?;
    let site = json!({ "id": "app:site", "source": { "files": { "folder": "./site" } } });
    let document = project(&json!({
        "schema": Version::VERSION, "backend": "tools", "apps": [portfolio(), site],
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
    let exporter = Subject::Declared("app:portfolio".parse()?);
    assert_eq!(readers.collect::<BTreeSet<_>>(), direct.then_some(exporter).into_iter().chain([Subject::Backend]).collect::<BTreeSet<_>>());
    Ok(())
}

#[tokio::test]
async fn a_source_of_secrets_that_failed_is_read_again_within_the_run() -> Outcome {
    let source = json!({ "sealedFile": { "file": "suppliers.age", "identity": { "file": "suppliers.identity" } } });
    let checkout = Checkout::of(project(&json!({ "schema": Version::VERSION, "backend": "tools", "secrets": { "suppliers": source } }))?)?;
    let identity = age::pq::Identity::generate();
    fs_err::write(checkout.host.home.join("suppliers.identity"), identity.to_string().expose_secret())?;
    let sealed = age::encrypt(&identity.to_public(), &serde_json::to_vec(&json!({ "DIGITALOCEAN_TOKEN": "token" }))?)?;
    let read = async || Secrets::suppliers(&checkout.document, None, &checkout.host).await;
    let run = Run::new("plan", Timestamp::now());
    let reads = run.connected(async |_| {
        let before = tokio::join!(read(), read());
        fs_err::write(checkout.host.root.join("suppliers.age"), sealed)?;
        let after = read().await;
        fs_err::remove_file(checkout.host.root.join("suppliers.age"))?;
        Outcome::Ok((before, after, read().await))
    });
    let ((one, other), after, later) = reads.await?;
    assert_matches!((one, other), (Err(AccountError::Source(one)), Err(AccountError::Source(other))) if Arc::ptr_eq(&one, &other), "both waited for one read");
    let names = [after?, later?].map(|secrets| secrets.names.keys().cloned().collect::<Vec<_>>());
    assert_eq!(names, [["DIGITALOCEAN_TOKEN"], ["DIGITALOCEAN_TOKEN"]], "read once the file is there, and kept from then on");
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

#[rstest]
#[case::key_at_amazon(json!({ "aws.s3": { "bucket": "archives", "region": "eu-central-1" } }), &["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"], true)]
#[case::session_at_amazon(json!({ "aws.s3": { "bucket": "archives", "region": "eu-central-1" } }), &["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN"], false)]
#[case::key_at_another_server(json!({ "s3Compatible": { "bucket": "archives", "endpoint": "https://s3.example.org", "region": "local" } }), &["S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY"], true)]
#[case::session_at_another_server(
    json!({ "s3Compatible": { "bucket": "archives", "endpoint": "https://s3.example.org", "region": "local" } }),
    &["S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY", "S3_SESSION_TOKEN"],
    false
)]
fn a_plan_refuses_continuous_archives_with_a_login_that_ends(#[case] store: Value, #[case] supplied: &[&str], #[case] is_accepted: bool) -> Outcome {
    const VARIABLES: [&str; 6] = ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN", "S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY", "S3_SESSION_TOKEN"];
    let destination = Store::deserialize(&store)?.to_string();
    let trial = Checkout::of(project(&archiving(&json!({ "store": store, "continuous": { "keep": "14d" } })))?)?;
    let runtime = runtime()?;
    let judging = async {
        let intended = trial.intended().await?;
        let proposal = trial.plan(&intended).await?;
        let failures = &proposal.report().inventory().ok_or("no inventory for production")?.failures;
        let is_refused = failures.iter().any(|failure| {
            let DeploymentError::At { source, .. } = failure else { return false };
            matches!(&**source, DeploymentError::Destination { name, .. } if *name == destination)
        });
        assert_eq!(!is_refused, is_accepted, "{failures:?}");
        Ok(())
    };
    temp_env::with_vars(VARIABLES.map(|name| (name, supplied.contains(&name).then_some("trial"))), || runtime.block_on(judging))
}

#[rstest]
#[case::key(false)]
#[case::session(true)]
fn a_plan_refuses_to_expire_continuous_archives_with_a_login_that_ends(#[case] is_session: bool) -> Outcome {
    const KEYS: [&str; 4] = ["S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY", "ARCHIVE_DELETE_S3_ACCESS_KEY_ID", "ARCHIVE_DELETE_S3_SECRET_ACCESS_KEY"];
    const TOKEN: &str = "ARCHIVE_DELETE_S3_SESSION_TOKEN";
    let store = json!({ "s3Compatible": { "bucket": "archives", "endpoint": "https://s3.example.org", "region": "local" } });
    let trial = Checkout::of(project(&archiving(&json!({ "store": store, "continuous": { "keep": "14d" }, "deletion": { "credential": "ARCHIVE_DELETE" } })))?)?;
    let (runtime, supplied) = (runtime()?, KEYS.map(|name| (name, Some(name))).into_iter().chain([(TOKEN, is_session.then_some(TOKEN))]).collect::<Vec<_>>());
    let judging = async {
        let intended = trial.intended().await?;
        let proposal = trial.plan(&intended).await?;
        let failures = &proposal.report().inventory().ok_or("no inventory for production")?.failures;
        let is_refused = failures.iter().any(|failure| Report::new(failure).to_string().contains("read the login that expires continuous archives"));
        assert_eq!(is_refused, is_session, "{failures:?}");
        Ok(())
    };
    temp_env::with_vars(supplied, || runtime.block_on(judging))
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
            "ingress": { "entrances": "machine:web" }
        }]
    }))?)?;
    let shelf = Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": "example.com" })));
    connected(shelf, |internet, runtime| {
        let run = Run::new("plan", trial.host.started);
        let intended = runtime.block_on(trial.intended())?;
        let plan = |apps: &Apps| temp_env::with_var("CLOUDFLARE_API_TOKEN", Some("token"), || runtime.block_on(Box::pin(Proposal::prepare(&run, &intended, apps, &trial.host))));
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
            "ingress": { "entrances": "machine:web" },
            "daemons": [{ "id": daemon, "command": ["/bin/sync"], "env": { "URL": { "join": { "parts": [url, "/sync"] } } } }]
        }]
    });
    let trial = Checkout::of(project(&document)?)?;
    let intended = trial.intended().await?;
    let proposal = trial.plan(&intended).await?;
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
            "ingress": { "entrances": "machine:web" },
            "routes": [{ "target": "app:api/process:web" }, { "target": "app:api/process:admin", "subdomain": "admin", "visibility": "private" }]
        }]
    });
    let trial = Checkout::of(project(&document)?)?;
    let intended = trial.intended().await?;
    let proposal = trial.plan(&intended).await?;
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
            let supplied = Supplied { object: object::<Machine>(&former, None), origin: Origin::Existing(former.clone()), details: () };
            state.records.insert(machine.clone(), standing(at, Work::None, work::Outputs::Machine(supplied)));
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

#[rstest]
#[case::of_a_settled_address(false)]
#[case::of_an_address_under_an_open_change(true)]
fn a_review_beside_a_change_reports_a_lost_object_as_unread_and_not_as_drift(#[case] is_open: bool) -> Outcome {
    connected(Shelf::digitalocean(|_| ()), |_, runtime| {
        let front = "address:front".parse::<Address>()?;
        let declared = json!({ "machines": [{ "id": "machine:web", "capacity": droplet() }], "addresses": [{ "id": front, "on": "machine:web" }] });
        let recorded = |state: &mut Snapshot, at| {
            let details = AddressDetails { ip: Some("203.0.113.7".parse()?) };
            let supplied = Supplied { object: object::<addresses::Address>("203.0.113.7", Some(ORDER)), origin: Origin::Create, details };
            let settled = standing(at, Work::None, work::Outputs::Address(supplied));
            let open = settled.current.clone().filter(|_| is_open).map(|request| Request { id: Uuid::from_u128(2), outcome: None, ..request });
            state.records.insert(front.clone(), Record { latest: open, ..settled });
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(declared, recorded))?;
        let run = Run::new("drift", trial.host.started);
        let reviewing = || runtime.block_on(Box::pin(drift::observe(&run, &trial.document, &trial.environment, &trial.host)));
        let report = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), reviewing)?;
        let is_drifted = report.differences.iter().any(|difference| difference.address == front);
        let is_unread = report.unread.iter().any(|entry| entry.address.as_ref() == Some(&front));
        assert_eq!((is_drifted, is_unread), (!is_open, true), "{report}");
        Ok(())
    })
}

#[test]
fn a_machine_of_another_account_is_never_taken_for_a_removed_one() -> Outcome {
    connected(Shelf::digitalocean(stock_droplet), |_, runtime| {
        let machine = "machine:web".parse::<Address>()?;
        let recorded = |state: &mut Snapshot, at| record_machine(state, at, object::<Machine>("7", Some(ORDER)), &droplet());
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
#[case::machine(
    "droplets",
    object::<Machine>("7", Some(ORDER)),
    "machine:web",
    json!({ "machine": { "capacity": droplet(), "origin": {}, "login": null, "boot": null } }),
    json!({ "retireMachines": retired(&droplet()) }),
    &[]
)]
#[case::database("databases", object::<Server>("7", Some(ORDER)), "instance:main/runtime", json!({ "hostedServer": ordered() }), json!({}), &["instance:main/runtime"])]
fn a_removal_deletes_what_a_failed_order_left(
    #[case] kind: &str,
    #[case] object: ObjectReference,
    #[case] address: &str,
    #[case] work: Value,
    #[case] environment: Value,
    #[case] named: &[&str],
) -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        stock_droplet(objects);
        objects.stock("databases", "databases/7", &json!({ "id": "7", "engine": "pg", "version": "18", "status": "online", "region": "fra1", "tags": [owner_tag(ORDER)] }));
    });
    connected(shelf, |_, runtime| {
        let target = address.parse::<Address>()?;
        let recorded = |state: &mut Snapshot, at| {
            state.records.insert(target.clone(), left_order(at, &object, work)?);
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
fn a_removal_deletes_the_zone_that_a_failed_order_left() -> Outcome {
    const ZONE: &str = "zone:example.com";
    let shelf = Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": "example.com", "type": "internal" })));
    connected(shelf, |_, runtime| {
        let object = ObjectReference { account: Some("023e105f4ecef8ad9ca31a8372d0c353".to_owned()), ..object::<Zone>("shop", Some(ORDER)) };
        let recorded = |state: &mut Snapshot, at| {
            state.records.insert(ZONE.parse()?, left_order(at, &object, json!({ "zone": { "cloudflare.zone": { "id": ZONE } } }))?);
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(json!({}), recorded))?;
        let removed = temp_env::with_var("CLOUDFLARE_API_TOKEN", Some("token"), || runtime.block_on(trial.destroy(&[ZONE])))?;
        let left = runtime.block_on(cloudflare::Client::connect("token")?.find::<Value>(["zones", "shop"]))?;
        assert_eq!((removed, left, runtime.block_on(trial.holds(&ZONE.parse()?))?), (vec![Settlement::Removed], None, false));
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
        let unnamed = ObjectReference { account: None, ..object::<Machine>("7", Some(ORDER)) };
        let recorded = |state: &mut Snapshot, at| record_machine(state, at, unnamed, &vps);
        let trial = runtime.block_on(Checkout::recorded(json!({ "retireMachines": retired(&vps) }), recorded))?;
        let (plan, settled) = temp_env::with_var("HOSTINGER_API_TOKEN", Some("token"), || runtime.block_on(trial.reviewed(&[])))?;
        let [(Target::Resource(target), Effect::Machine(impact))] = plan.actions.as_slice() else { return Err(format!("{:?}", plan.actions).into()) };
        let lifecycle = impact.allocation.as_ref().map(|allocation| allocation.lifecycle);
        assert_eq!((target, impact.provider, lifecycle), (&machine, Provider::Hostinger, Some(Lifecycle::Prepaid)));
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
        let identity = |part: &str, immutable: &str| Identity { id: format!("{GROUP}/{part}"), immutable: immutable.to_owned() };
        let [main, second] = ["main", "second"].map(|name| format!("{GROUP}/{CARD}/ipConfigurations/{name}"));
        let server = ObjectReference::new::<Machine>(identity(MACHINE, "web"), Some(ORDER));
        let launch = json!({ "image": { "id": "debian-13" }, "networkInterface": format!("{GROUP}/{CARD}") });
        let size = json!({ "azure.virtualMachine": { "subscription": "prod", "region": "westus", "size": "Standard_DS3_v2", "resourceGroup": "shop", "launch": launch } });
        let web = json!({ "id": "machine:web", "capacity": size, "connection": { "user": "deploy", "identity": { "sshAgent": {} } } });
        let declared = json!({ "machines": [web], "addresses": [{ "id": "address:front", "on": "machine:web", "interface": second }] });
        let recorded = |state: &mut Snapshot, at| {
            let machine = "machine:web".parse::<Id<{ Kind::Machine }>>()?;
            let (origin, front) = (Origin::Create, ObjectReference::new::<addresses::Address>(identity(FRONT, "front"), Some(ORDER)));
            let details = AddressDetails { ip: Some("203.0.113.7".parse()?) };
            let attachment = Attachment { machine: machine.clone(), interface: Some(main.clone()) };
            let attached = AttachedServer { machine: machine.clone(), object: server.clone(), interface: Some(main) };
            state.records.insert((&machine).into(), standing(at, Work::None, work::Outputs::Machine(Supplied { object: server, origin: origin.clone(), details: () })));
            state.records.insert("address:front".parse()?, standing(at, Work::None, work::Outputs::Address(Supplied { object: front, origin, details })));
            state.records.insert("address:front/attachment".parse()?, standing(at, attachment.into(), work::Outputs::Attachment(attached)));
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(declared, recorded))?;
        let applying = async { apply(trial.plan(&trial.intended().await?).await?).await };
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
    let (web, machine) = ("machine:web".parse::<Address>()?, "machine:web".parse()?);
    let trial = Checkout::of(project(&json!({
        "schema": Version::VERSION, "backend": "tools",
        "environments": [
            { "id": "environment:production", "machines": [{ "id": web, "capacity": { "ssh": { "host": "203.0.113.7" } } }] },
            { "id": "environment:staging", "machines": [{ "id": "machine:api", "capacity": capacity, "connection": connection }] }
        ]
    }))?)?;
    trial.update(|state| state.hosts.insert(machine, HOST_KEY.to_owned())).await?;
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
            let supplied = Supplied { object: object::<Network>("vpc-1", Some(ORDER)), origin: Origin::Create, details: NetworkDetails { default: false } };
            state.records.insert(address.clone(), standing(at, Work::None, work::Outputs::Network(supplied)));
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(json!({ "networks": [network] }), recorded))?;
        let intended = runtime.block_on(trial.intended())?;
        let proposal = temp_env::with_var("DIGITALOCEAN_TOKEN", Some(login), || runtime.block_on(trial.plan(&intended)))?;
        let inventory = proposal.report().inventory().ok_or("no network inventory")?;
        let rejected = inventory.failures.iter().any(|failure| {
            let DeploymentError::At { subject: Subject::Declared(target), source } = failure else { return false };
            target == &address && matches!(source.as_ref(), DeploymentError::Provider(ProviderError::Refused { provider: Provider::Digitalocean, .. }))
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
            apply(trial.plan(&trial.intended().await?).await?).await?;
            let supplier = Client::connect("token")?;
            let leaving = leaving.parse()?;
            join(&supplier, &subnets(&supplier).await?, leaving, members).await?;

            let networks = (!beside.is_empty()).then(|| office(beside)).into_iter().collect::<Vec<_>>();
            trial.document = document(json!({ "networks": networks, "retireMachines": retired(&droplet()) }))?;
            trial.update(|state| record_machine(state, trial.host.started, object::<Machine>("7", Some(ORDER)), &droplet())).await??;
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
            apply(trial.plan(&trial.intended().await?).await?).await?;
            let supplier = Client::connect("token")?;
            let original = original.parse()?;
            let mut before = subnets(&supplier).await?;
            join(&supplier, &before, original, members).await?;

            trial.document = document(json!({ "networks": [office(&["10.30.1.0/24", replacement])] }))?;
            let intended = trial.intended().await?;
            let proposal = trial.plan(&intended).await?;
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
            apply(trial.plan(&trial.intended().await?).await?).await?;
            trial.document = sized(2)?;
            let intended = trial.intended().await?;
            let proposal = trial.plan(&intended).await?;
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
            apply(trial.plan(&trial.intended().await?).await?).await?;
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
            warns_about_connections(&trial.plan(&trial.intended().await?).await?, &firewall)
        };
        temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(Box::pin(work)))
    })
}

#[rstest]
#[case::beside_a_member_elsewhere(true)]
#[case::around_all_members(false)]
fn a_supplier_network_opens_the_port_of_a_mesh_once_a_member_stands_outside_of_it(#[case] is_outside: bool) -> Outcome {
    connected(Shelf::digitalocean(|objects| objects.stock("droplets", "droplets/7", &json!({ "id": 7 }))), |_, runtime| {
        let work = async {
            let agent = json!({ "identity": { "sshAgent": {} } });
            let web = json!({ "id": "machine:web", "existing": "7", "capacity": { "digitalocean.droplet": { "region": "nyc3", "size": "s-1vcpu-1gb" } }, "connection": agent });
            let desk = json!({ "id": "machine:desk", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } }, "connection": agent });
            let network = json!({
                "id": "network:office", "blocks": ["10.30.0.0/16"], "provider": { "digitalocean.vpc": { "region": "nyc3" } },
                "operators": ["198.51.100.0/24"], "subnets": [{ "cidr": "10.30.1.0/24", "machines": ["machine:web"] }]
            });
            let machines = iter::once(web).chain(is_outside.then_some(desk)).collect::<Vec<_>>();
            let trial = Checkout::of(document(json!({ "machines": machines, "networks": [network], "mesh": { "wireguard.network": { "port": 51_999 } } }))?)?;
            let applied = apply(trial.plan(&trial.intended().await?).await?).await;
            let firewalls = Client::connect("token")?.list::<Value>(["firewalls"], []).await?;
            let rules = firewalls.iter().filter_map(|firewall| firewall.get("inbound_rules")?.as_array()).flatten().collect::<Vec<_>>();
            let opened = rules.iter().filter(|rule| rule.get("protocol") == Some(&json!("udp"))).flat_map(|rule| {
                let sources = rule.pointer("/sources/addresses").and_then(Value::as_array).into_iter().flatten();
                sources.filter_map(|source| Some((rule.get("ports")?.as_str()?, source.as_str()?)))
            });
            let outside = is_outside.then_some(["0.0.0.0/0", "::/0"]).into_iter().flatten().map(|source| ("51999", source));
            let want = outside.chain([("0", "10.30.0.0/16")]).collect::<BTreeSet<_>>();
            assert_eq!((rules.is_empty(), opened.collect::<BTreeSet<_>>()), (false, want), "{applied:?}");
            Ok(())
        };
        temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(Box::pin(work)))
    })
}

#[rstest]
#[case::beside_one_that_stays(&["machine:data"], &["machine:web"], &["machine:data", "machine:web"])]
#[case::with_the_other_one(&[], &["machine:data", "machine:web"], &[])]
fn a_silent_machine_leaves_its_mesh_once_every_silent_member_knows_or_goes_too(#[case] declared: &[&str], #[case] forgotten: &[&str], #[case] want: &[&str]) -> Outcome {
    const KEYS: [&str; 2] = ["AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=", "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI="];
    let machine = |id: &str| json!({ "id": id, "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 + u16::from(id.ends_with("web")) } }, "connection": { "identity": { "sshAgent": {} } } });
    let environment = |machines: &[&str]| json!({ "machines": machines.iter().map(|id| machine(id)).collect::<Vec<_>>(), "mesh": { "wireguard.network": { "range": "10.77.0.0/24" } } });
    let (runtime, mesh) = (runtime()?, Segment::Mesh(ORDER));
    let recorded = |state: &mut Snapshot, at| {
        state.declared = document(environment(&["machine:data", "machine:web"]))?.environments.pop().map(Box::new);
        let mut members = BTreeMap::<Id<{ Kind::Machine }>, Ipv4Addr>::new();
        for ((id, address), key) in [("machine:data", "10.77.0.1"), ("machine:web", "10.77.0.2")].into_iter().zip(KEYS) {
            let member = json!({ "kind": "mesh peer", "identity": { "id": key, "immutable": key }, "owner": ORDER });
            let membership = json!({ "member": member, "name": id, "interface": "wg0", "addresses": [address], "ranges": ["10.77.0.0/24"] });
            let joined = JoinedMesh::deserialize(json!({ "request": ORDER, "membership": membership }))?;
            let request = MembershipRequest::Wireguard { range: "10.77.0.0/24".parse()?, address: address.parse()? };
            state.records.insert(id.parse::<Address>()?.child(mesh.clone()), standing(at, Work::Membership(request), work::Outputs::Membership(joined)));
            state.hosts.insert(id.parse()?, HOST_KEY.to_owned());
            members.insert(id.parse()?, address.parse()?);
        }
        let network = WireguardNetwork { range: "10.77.0.0/24".parse()?, port: NonZero::new(51_820).ok_or("no port")?, mtu: NonZero::new(1_280).ok_or("no size")?, relay: None, members };
        state.records.insert(mesh.clone().into(), standing(at, Work::Mesh(MeshConfiguration::Wireguard(network)), work::Outputs::Mesh(ConnectedMesh::Peers(BTreeMap::new()))));
        Ok(())
    };
    let trial = runtime.block_on(Checkout::recorded(environment(declared), recorded))?;
    let settled = runtime.block_on(trial.destroy(forgotten))?;
    let state = runtime.block_on(trial.state())?;
    let enrolled = state.hosts.keys().map(ToString::to_string).collect::<Vec<_>>();
    let joined = state.records.iter().filter(|(address, record)| address.kind() == Kind::Mesh && matches!(address.segments(), [Segment::Machine(_), _]) && record.current.is_some());
    let joined = joined.map(|(address, _)| Address::from(address.root().clone()).to_string()).collect::<Vec<_>>();
    assert_eq!((enrolled, joined), (want.iter().map(ToString::to_string).collect(), want.iter().map(ToString::to_string).collect()), "{settled:?}");
    Ok(())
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
            let part = |spec| Work::from(NetworkPart { spec, provider: None, origin: None });
            let routes = BTreeMap::from([("0.0.0.0/0".parse()?, RouteTarget::Machine("hub".to_owned()))]);
            state.records.insert(table, standing(at, part(PartSpec::RouteTable { routes }), work::Outputs::None).map(leading));
            state.records.insert(forwarding.clone(), standing(at, part(PartSpec::IpForwarding), work::Outputs::None));
            Ok(())
        };
        let trial = runtime.block_on(Checkout::recorded(json!({ "machines": [hub], "networks": [office] }), recorded))?;
        let intended = runtime.block_on(trial.intended())?;
        let proposal = temp_env::with_var("DIGITALOCEAN_TOKEN", Some("token"), || runtime.block_on(trial.plan(&intended)))?;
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
        let ownership = json!({ "category": "postgres", "engine": { "postgres": null }, "shares": {} });
        let server = json!({ "ownership": ownership, "secrets": {}, "members": {}, "shares": {} });
        state.services = read(json!({ "instances": { "main": server } }).to_string().as_bytes())?;
        state.records.insert(administrator.clone(), hosted(at, Some(ORDER), None, None)?);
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
            let since = "2026-12-24T14:05:00Z".parse()?;
            let copy = CopyOrder {
                source: object::<Server>(SERVER, Some(ORDER)),
                point: Point::Time(since),
                since,
                copying: Copying { method: CopyMethod::Restore, billing: Billing { .. }, .. },
                capacity: servers::Capacity { size: "db-s-1vcpu-1gb".to_owned(), nodes: NonZero::new(1), storage_bytes: None, .. },
                network: None,
                sources: None,
                parameters: BTreeMap::new(),
                expires_at: None,
            };
            let order = RestoredServer { offering: HostedServer::deserialize(ordered())?.provider, region: Some("fra1".to_owned()), copy, unsent: BTreeSet::new() };
            state.records.insert(server.clone(), hosted(at, Some(ORDER), None, None)?);
            state.records.entry(restore.clone()).or_default().intend(&restore, Action::Create, order.into(), None, None)?;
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
#[case::before_its_databases_are_made(None, None)]
#[case::without_a_pooler(Some(PoolAccess::Direct), Some((public_endpoint(), None)))]
#[case::with_a_pooler_of_its_own(Some(PoolAccess::Pooler { host: at("pool.example"), port: PORT }), Some((public_endpoint(), Some(Pool::PgBouncer { host: at("pool.example"), port: PORT }))))]
#[case::with_the_pool_of_its_login(Some(PoolAccess::Logins([("shop_next".to_owned(), pool())].into())), Some((public_endpoint(), Some(named([("shop_db".to_owned(), pool())])))))]
#[case::with_the_pool_of_a_former_login(Some(PoolAccess::Logins([("shop_db".to_owned(), pool())].into())), Some((public_endpoint(), Some(named([])))))]
fn the_state_alone_says_how_a_hosted_database_is_reached(#[case] pools: Option<PoolAccess>, #[case] want: Option<(PublicEndpoint, Option<Pool>)>) -> Outcome {
    let document = project(&json!({
        "schema": Version::VERSION, "backend": "tools",
        "apps": [{ "id": "app:shop", "source": { "node": { "path": "./shop" } }, "processes": { "web": {} }, "resources": { "db": { "postgres": {} } } }],
        "environments": [{
            "id": "environment:production", "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } }],
            "instances": [{ "id": "instance:main", "service": "postgres", "major": 18, "hosted": { "digitalocean.postgres": { "size": "db-s-1vcpu-1gb", "region": "fra1" } } }]
        }]
    }))?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let placement = solved(&document, environment, observed(environment))?;
    let instance = placement.resources.instances.iter().exactly_one().map_err(|_| "expected a single instance")?;
    let login = json!({ "user": "shop_next", "object": "shop_db", "password": "hush" });
    let served = json!({ "ownership": null, "secrets": {}, "shares": { "shop_db": { "login": { "password": "former" } } }, "credentials": { "logins": { "shop_db": login } } });
    let mut state = Snapshot::default();
    assert!(state.database_endpoint(instance).is_none(), "a server nobody recorded");
    state.services = read(json!({ "instances": { "main": served } }).to_string().as_bytes())?;
    state.records.insert("instance:main/runtime".parse()?, hosted(Timestamp::now(), Some(ORDER), Some(public_endpoint()), pools)?);
    let got = state.database_endpoint(instance).map(|DatabaseEndpoint { host, port, tls, pool }| (PublicEndpoint { host, port, tls }, pool));
    assert_eq!(got, want);
    Ok(())
}

#[rstest]
#[case::the_server_it_has(&["203.0.113.0/24"], Some("7"), true)]
#[case::the_server_before_it(&["203.0.113.0/24"], Some("6"), false)]
#[case::no_server_yet(&["203.0.113.0/24"], None, false)]
#[case::everyone(&["0.0.0.0/0"], None, true)]
fn a_program_waits_until_its_hosted_server_admits_the_machine_it_runs_on(#[case] ranges: &[&str], #[case] admitted: Option<&str>, #[case] want: bool) -> Outcome {
    let (at, capacity) = (Timestamp::now(), droplet());
    let document = document(json!({ "machines": [{ "id": "machine:web", "capacity": capacity }, { "id": "machine:desk", "capacity": capacity }] }))?;
    let environment = document.environments.first().ok_or("no declared environment")?;
    let provider = json!({ "digitalocean.postgres": { "size": "db-s-1vcpu-1gb", "region": "fra1", "admits": ranges } });
    let order = HostedServer::deserialize(json!({ "instance": "main", "resource": "db-0", "provider": provider, "major": 18, "consumers": ["machine:web"], "origin": {} }))?;
    let entry = |id: &str| AdmittedMachine::deserialize(json!({ "server": { "id": id, "immutable": id }, "sources": [{ "machine": id }] }));
    let machines = admitted.map(|id| Ok::<_, Box<dyn Error>>(("machine:web".parse()?, entry(id)?))).transpose()?.into_iter().collect();
    let supplied = Supplied { object: object::<Server>(SERVER, Some(ORDER)), origin: Origin::Create, details: HostedDetails { sources: None, machines, endpoint: None, pools: None } };
    let mut state = Snapshot::default();
    record_machine(&mut state, at, object::<Machine>("7", Some(ORDER)), &capacity)?;
    let [server, web, desk] = ["instance:main/runtime", "machine:web", "machine:desk"].try_map(str::parse::<Address>)?;
    state.records.insert(server.clone(), standing(at, order.into(), work::Outputs::HostedServer(supplied)));
    let admits = [web, desk].map(|host| state.admits(environment, &server, &host));
    assert_eq!(admits, [want, true], "the machine of the app, and one no app of the server runs on");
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
            let served = json!({ "ownership": { "category": "postgres", "engine": { "postgres": null }, "declared": null, "shares": shares }, "secrets": {}, "members": {}, "shares": {} });
            state.services = read(json!({ "instances": { "main": served } }).to_string().as_bytes())?;
            let databases = ["app:shop/database:db", "app:blog/database:db"].map(|database| (database, standing(at, Work::None, work::Outputs::None)));
            for (address, record) in databases.into_iter().chain([("instance:main/runtime", hosted(at, owner, None, None)?)]) {
                state.records.insert(address.parse()?, record);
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

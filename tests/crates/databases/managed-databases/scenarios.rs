use core::{num::NonZero, time::Duration};
use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Location, ObjectReference, Observation, Provider, ProviderError, Supplier};
use zirbana_accounts_tests::{Internet, Objects, Outcome, Shelf, Suppliers, accounts, bought, census, converges, online};
use zirbana_managed_databases::servers::{Capacity, Change, Engine, Origin, Point, Request, Server, Source, SourceChange};
use zirbana_managed_databases::{DatabaseService, ServerClient};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const OWNER: Uuid = Uuid::from_u128(1);
pub(crate) const REMOVAL: Uuid = Uuid::from_u128(7);
pub(crate) const LIMIT: Duration = Duration::from_hours(1);

pub(crate) const CLUSTER: &str = "ffffffff-ffff-ffff-ffff-ffffffffffff";
pub(crate) const TAKEN: &str = "2026-12-28T03:00:00Z";
pub(crate) const BACKUP: &str = "projects/shop/backups/1";

pub(crate) const EMPTY: Origin<'static> = Origin::Empty { engine: Engine::Postgres, version: Some("18"), administrator: None };

pub(crate) static EVERYONE: LazyLock<BTreeSet<Source>> = LazyLock::new(|| [Source::EVERYONE].into());
pub(crate) static NOBODY: BTreeSet<Source> = BTreeSet::new();

pub(crate) fn capacity(size: &str, nodes: Option<u32>, gibibytes: Option<u64>) -> Capacity {
    Capacity { size: size.to_owned(), nodes: nodes.and_then(NonZero::new), storage_bytes: gibibytes.and_then(|count| NonZero::new(count << 30)), .. }
}

pub(crate) const fn order<'input>(name: &'input str, origin: Origin<'input>, capacity: &'input Capacity) -> Request<'input> { Request { name, origin, capacity, network: None, sources: None, .. } }

pub(crate) fn range(addresses: &str) -> Source { Source::from(addresses.to_owned()) }

// --- [SUPPLIERS]

pub(crate) fn supplied(provider: Provider, run: impl AsyncFnOnce(&Internet, Arc<dyn DatabaseService>) -> Outcome) -> Outcome {
    let suppliers = Suppliers([
        ("azure.com", Box::new(Shelf::azure(flexible_servers))),
        ("digitalocean.com", Box::new(Shelf::digitalocean(clusters))),
        ("googleapis.com", Box::new(Shelf::google(instances))),
        ("neon.tech", Box::new(Shelf::neon(projects))),
        ("", Box::new(Shelf::aws(|_| ()))),
    ]);
    online(suppliers, async |internet| run(internet, service(provider, internet).await?).await)
}

pub(crate) async fn service(provider: Provider, internet: &Internet) -> Outcome<Arc<dyn DatabaseService>> {
    let service: Arc<dyn DatabaseService> = match provider {
        Provider::Aws => Arc::new(accounts::aws(internet, "us-east-1").await),
        Provider::Azure => Arc::new(accounts::azure(Some("shop"), Some("westus"))?),
        Provider::Digitalocean => Arc::new(accounts::digitalocean(Some("fra1"))?),
        Provider::Google => Arc::new(accounts::google("shop", Location { region: Some("europe-west1".to_owned()), zone: Some("europe-west1-b".to_owned()) })?),
        Provider::Neon => Arc::new(accounts::neon(Some("aws-eu-central-1"))?),
        provider => return Err(format!("{provider} sells no database servers").into()),
    };
    Ok(service)
}

pub(crate) async fn opened(service: &Arc<dyn DatabaseService>, server: &Observation<Server>, owner: Option<Uuid>) -> Outcome<ServerClient> {
    let servers: &dyn Supplier<Server> = &**service;
    let reference = servers.record(server, owner).await?;
    ServerClient::open(Arc::clone(service), &reference).await?.ok_or_else(|| "the server is missing".into())
}

// --- [SERVERS]

pub(crate) fn clusters(objects: &mut Objects) {
    objects.publish("pooledConnections", &json!(20));
    objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": [], "connection": { "database": "defaultdb" } }));
    let rules = json!([{ "type": "ip_addr", "value": "203.0.113.0/24" }, { "type": "ip_addr", "value": "10.0.0.0/16" }]);
    let other = json!({ "id": CLUSTER, "name": "other", "size": "db-s-1vcpu-1gb", "num_nodes": 2, "storage_size_mib": 102_400, "created_at": "2026-01-01T00:00:00Z", "rules": rules });
    objects.stock("databases", &format!("databases/{CLUSTER}"), &other);
    objects.stock("backups", &format!("databases/{CLUSTER}/backups/1"), &json!({ "created_at": TAKEN, "size_gigabytes": 0.5 }));
}

pub(crate) fn instances(objects: &mut Objects) {
    objects.publish("instances", &json!({ "state": "RUNNABLE", "instanceType": "CLOUD_SQL_INSTANCE", "databaseVersion": "POSTGRES_18", "region": "europe-west1", "gceZone": "europe-west1-c" }));
    let access = json!({ "authorizedNetworks": [{ "name": "office", "value": "203.0.113.0/24" }, { "value": "192.0.2.0/24" }] });
    let settings = json!({ "tier": "db-custom-2-7680", "availabilityType": "REGIONAL", "dataDiskSizeGb": "100", "ipConfiguration": access });
    objects.stock("instances", "v1/projects/shop/instances/other", &json!({ "name": "other", "settings": settings }));
    objects.stock("backups", &format!("v1/{BACKUP}"), &json!({ "name": BACKUP, "instance": "legacy", "databaseVersion": "POSTGRES_18" }));
}

pub(crate) fn flexible_servers(objects: &mut Objects) {
    const OTHER: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.dbforpostgresql/flexibleservers/other";
    objects.publish("backups", &json!({}));
    objects.publish("flexibleServers", &json!({ "location": "westus", "properties": { "administratorLogin": "deploy" } }));
    let properties = json!({ "highAvailability": { "mode": "ZoneRedundant" }, "storage": { "storageSizeGB": 100 } });
    objects.stock("flexibleServers", OTHER, &json!({ "id": format!("/{OTHER}"), "name": "other", "sku": { "name": "Standard_D2s_v3" }, "properties": properties }));
    for (name, first, last) in [("office", "1.2.3.0", "1.2.3.2"), ("runners", "198.51.100.0", "198.51.100.255")] {
        objects.stock("firewallRules", &format!("{OTHER}/firewallrules/{name}"), &json!({ "name": name, "properties": { "startIpAddress": first, "endIpAddress": last } }));
    }
}

pub(crate) fn projects(objects: &mut Objects) {
    let allowed = json!({ "ips": ["203.0.113.0/24", "198.51.100.7", "192.0.2.1-192.0.2.9"], "protected_branches_only": false });
    let protected = json!({ "ips": ["203.0.113.0/24"], "protected_branches_only": true });
    for (project, region, allowed) in [("old-sea-7", "aws-eu-central-1", allowed), ("far-hill-8", "aws-us-east-2", protected)] {
        let (place, branch, settings) = (format!("projects/{project}"), format!("br-{project}"), json!({ "allowed_ips": allowed }));
        objects.stock("projects", &place, &json!({ "id": project, "name": "reports", "region_id": region, "settings": settings, "store_passwords": false }));
        objects.stock("branches", &format!("{place}/branches/{branch}"), &json!({ "id": branch, "project_id": project, "default": true, "protected": true }));
        objects.stock("databases", &format!("{place}/branches/{branch}/databases/neondb"), &json!({ "branch_id": branch }));
        objects.stock("endpoints", &format!("{place}/endpoints/ep-{project}"), &json!({ "id": format!("ep-{project}"), "project_id": project, "branch_id": branch }));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn resizes_and_replaces_firewall_rules(
    internet: &Internet,
    servers: &dyn Supplier<Server>,
    order: &Request<'_>,
    larger: &str,
    stage: impl AsyncFn() -> Outcome,
    [admitted, refused]: [Vec<BTreeSet<Source>>; 2],
) -> Outcome {
    let adopted = async || {
        stage().await?;
        let found = census(servers).await?.into_iter().next().ok_or("the account holds no server")?;
        let held = ObjectReference::new::<Server>(found.identity, Some(Uuid::new_v4()));
        servers.adopt(&held, None).await?;
        Ok(held)
    };
    for (asked, want) in [(capacity(larger, None, Some(50)), capacity(larger, Some(2), Some(100))), (capacity(larger, Some(1), Some(200)), capacity(larger, Some(1), Some(200)))] {
        let resize = async |held: &ObjectReference| Ok(servers.settle(held, &Change { capacity: Some(&asked), .. }, Uuid::new_v4(), servers.limits().step).await.map(drop)?);
        let reached = async |held: &ObjectReference| {
            let left = servers.require(held).await?.observed.capacity;
            assert_eq!(left.as_ref(), Some(&want), "a server on 2 nodes with 100 GiB, asked for {asked}");
            Ok(left)
        };
        converges(internet, adopted, resize, reached).await?;
    }
    let sources = async |held: &ObjectReference| Ok::<_, ProviderError>(servers.require(held).await?.observed.sources.unwrap_or_default());
    for wanted in admitted {
        let admit = async |held: &ObjectReference| {
            let former = sources(held).await?;
            let answer = servers.settle(held, &Change { sources: Some(SourceChange::Replace(&wanted)), .. }, Uuid::new_v4(), servers.limits().step).await;
            let left = sources(held).await?;
            assert!(former.intersection(&wanted).all(|source| left.contains(source)), "{former:?} became {left:?} on the way to {wanted:?}");
            Ok(answer.map(drop)?)
        };
        let reached = async |held: &ObjectReference| {
            let left = sources(held).await?;
            assert_eq!(left, wanted, "sources a change left");
            Ok(left)
        };
        converges(internet, adopted, admit, reached).await?;
    }
    internet.reset().await?;
    let held = adopted().await?;
    for stated in refused {
        internet.written();
        let changed = servers.change(&held, &Change { sources: Some(SourceChange::Replace(&stated)), .. }, Uuid::new_v4()).await;
        let ordered = servers.check(&Request { sources: Some(&stated), ..order.clone() });
        let refusals = [changed.err(), ordered.err()].map(|error| error.and_then(|error| error.refusal()).is_some());
        assert_eq!((refusals, internet.written()), ([true; 2], 0), "a change and an order that state {stated:?}, and what was sent");
    }
    Ok(())
}

pub(crate) async fn retains_a_restorable_backup(internet: &Internet, service: &dyn DatabaseService, request: &Request<'_>, backup: &str) -> Outcome {
    let servers: &dyn Supplier<Server> = service;
    let held = async || {
        let owner = Uuid::new_v4();
        Ok(ObjectReference::new::<Server>(bought(servers, request.clone(), owner).await?.identity, Some(owner)))
    };
    let left = async |_: &ObjectReference| {
        let copies = service.backups("orders").await?.into_iter().map(|held| held.id).collect::<Vec<_>>();
        assert_eq!(copies, [backup], "backups of a server that was removed");
        let (size, point) = (capacity(&request.capacity.size, None, None), Point::Backup(backup.to_owned()));
        Ok(bought(servers, order("copy", Origin::Restored { server: "orders", point: &point }, &size), Uuid::new_v4()).await?.name)
    };
    converges(internet, held, async |held| Ok(servers.remove(held, REMOVAL).await.map(drop)?), left).await
}

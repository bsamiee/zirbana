use core::{num::NonZero, time::Duration};
use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Location, ObjectReference, Observation, Owner, Provider, ProviderError, Supplier};
use zirbana_accounts_tests::{Cloud, Internet, Objects, Outcome, Shelf, Suppliers, accounts, bought, census, converges, keeps_the_contract, online};
use zirbana_managed_databases::copies::{Copied, CopyOrder};
use zirbana_managed_databases::servers::{Capacity, Change, Engine, Login, Origin, Point, Request, Route, Server, Source, SourceChange, SuspendTimeout};
use zirbana_managed_databases::{DatabaseService, ServerClient};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OWNER: Uuid = Uuid::from_u128(1);
pub(crate) const REMOVAL: Uuid = Uuid::from_u128(7);
pub(crate) const LIMIT: Duration = Duration::from_hours(1);

pub(crate) const CLUSTER: &str = "ffffffff-ffff-ffff-ffff-ffffffffffff";
pub(crate) const BACKUP: &str = "projects/shop/backups/1";
pub(crate) const TAKEN: &str = "2026-12-28T03:00:00Z";

pub(crate) const EMPTY: Origin<'static> = Origin::Empty { engine: Engine::Postgres, version: Some("18"), administrator: None };

pub(crate) static LOGIN: LazyLock<Login> = LazyLock::new(|| Login { user: "deploy".to_owned(), password: SecretString::from("secret") });

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn capacity(size: &str, nodes: Option<u32>, gibibytes: Option<u64>) -> Capacity {
    Capacity { size: size.to_owned(), nodes: nodes.and_then(NonZero::new), storage_bytes: gibibytes.and_then(|count| NonZero::new(count << 30)), .. }
}

pub(crate) const fn order<'input>(name: &'input str, origin: Origin<'input>, capacity: &'input Capacity) -> Request<'input> { Request { name, origin, capacity, network: None, sources: None, .. } }
pub(crate) fn range(addresses: &str) -> Source { Source::from(addresses.to_owned()) }
fn group(id: &str) -> Source { Source::SecurityGroup(id.to_owned()) }

pub(crate) async fn opened(service: &Arc<dyn DatabaseService>, server: &Observation<Server>, owner: Option<Uuid>) -> Outcome<ServerClient> {
    let reference = service.record(server, owner).await?;
    let client = ServerClient::open(Arc::clone(service), &reference).await?.ok_or("the server is missing")?;
    Ok(ServerClient { password: Some(LOGIN.password.clone()), ..client })
}

pub(crate) async fn stocked(service: &Arc<dyn DatabaseService>) -> Outcome<ServerClient> {
    let server = census::<Server>(&**service).await?.into_iter().next().ok_or("the account holds no server")?;
    opened(service, &server, None).await
}

pub(crate) async fn adopted(service: &Arc<dyn DatabaseService>) -> Outcome<ObjectReference> {
    let (held, _) = service.adopt(&stocked(service).await?.server, Uuid::new_v4(), None, LIMIT).await?;
    Ok(held)
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [ACCOUNTS]

pub(crate) fn served(provider: Provider, cloud: impl Cloud + 'static, run: impl AsyncFnOnce(&Internet, &Arc<dyn DatabaseService>, &dyn Supplier<Server>) -> Outcome) -> Outcome {
    online(cloud, async |internet| {
        let service: Arc<dyn DatabaseService> = match provider {
            Provider::Aws => Arc::new(accounts::aws(internet, "us-east-1").await),
            Provider::Azure => Arc::new(accounts::azure(Some("shop"), Some("westus"))?),
            Provider::Digitalocean => Arc::new(accounts::digitalocean(Some("fra1"))?),
            Provider::Google => Arc::new(accounts::google("shop", Location { region: Some("europe-west1".to_owned()), zone: Some("europe-west1-b".to_owned()) })?),
            Provider::Neon => Arc::new(accounts::neon(Some("aws-eu-central-1"))?),
            provider => return Err(format!("{provider} sells no database servers").into()),
        };
        run(internet, &service, &*service).await
    })
}

pub(crate) fn supplied(provider: Provider, run: impl AsyncFnOnce(&Internet, &Arc<dyn DatabaseService>, &dyn Supplier<Server>) -> Outcome) -> Outcome {
    let suppliers = Suppliers([
        ("azure.com", Box::new(Shelf::azure(flexible_servers))),
        ("digitalocean.com", Box::new(Shelf::digitalocean(clusters))),
        ("googleapis.com", Box::new(Shelf::google(cloud_sql))),
        ("neon.tech", Box::new(Shelf::neon(projects))),
        ("", Box::new(Shelf::aws(rds))),
    ]);
    served(provider, suppliers, run)
}

// --- [SERVERS]

pub(crate) fn rds(objects: &mut Objects) {
    objects.publish("DBInstances", &json!({ "MasterUsername": "postgres", "Endpoint": { "Address": "db.c9akciq32.us-east-1.rds.amazonaws.com", "Port": "5432" } }));
    let admitting = ["sg-1", "sg-2"].map(|id| json!({ "VpcSecurityGroupId": id, "Status": "active" }));
    let groups = json!({ "VpcSecurityGroupMembership": admitting });
    let preloading = json!({ "DBParameterGroup": [{ "DBParameterGroupName": "preloading" }] });
    let other = json!({
        "DBInstanceIdentifier": "other", "DbiResourceId": "db-other", "DBInstanceArn": "arn:aws:rds:us-east-1:123456789012:db:other", "DBInstanceClass": "db.m7g.large", "MultiAZ": "true",
        "AllocatedStorage": "100", "StorageType": "io2", "Iops": "1000", "IAMDatabaseAuthenticationEnabled": "true", "DBParameterGroups": preloading, "VpcSecurityGroups": groups,
        "LatestRestorableTime": "2026-12-24T12:00:00Z"
    });
    objects.stock("DBInstances/other", &other);
    objects.stock("DBSnapshots/daily", &json!({ "DBInstanceIdentifier": "other" }));
}

pub(crate) fn clusters(objects: &mut Objects) {
    objects.publish("pooledConnections", &json!(20));
    objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": [], "connection": { "database": "defaultdb" } }));
    let rules = json!([{ "type": "ip_addr", "value": "203.0.113.0/24" }, { "type": "ip_addr", "value": "10.0.0.0/16" }]);
    let other = json!({ "id": CLUSTER, "name": "other", "size": "db-s-1vcpu-1gb", "num_nodes": 2, "storage_size_mib": 102_400, "created_at": "2026-01-01T00:00:00Z", "rules": rules });
    objects.stock(&format!("databases/{CLUSTER}"), &other);
    objects.stock(&format!("databases/{CLUSTER}/backups/1"), &json!({ "created_at": TAKEN, "size_gigabytes": 0.5 }));
}

pub(crate) fn cloud_sql(objects: &mut Objects) {
    const INSTANCES: &str = "v1/projects/shop/instances";
    objects.publish("instances", &json!({ "state": "RUNNABLE", "instanceType": "CLOUD_SQL_INSTANCE", "databaseVersion": "POSTGRES_18", "region": "europe-west1", "gceZone": "europe-west1-c" }));
    let access = json!({ "authorizedNetworks": [{ "name": "office", "value": "203.0.113.0/24" }, { "value": "192.0.2.0/24" }] });
    let settings = json!({ "tier": "db-custom-2-7680", "availabilityType": "REGIONAL", "dataDiskSizeGb": "100", "ipConfiguration": access });
    let addresses = json!([{ "type": "PRIMARY", "ipAddress": "203.0.113.5" }]);
    objects.stock(&format!("{INSTANCES}/other"), &json!({ "name": "other", "createTime": "2026-12-20T00:00:00Z", "ipAddresses": addresses, "settings": settings }));
    objects.stock(&format!("{INSTANCES}/{}/connectSettings", Owner::name("copy", REMOVAL)), &json!({}));
    objects.stock(&format!("v1/{BACKUP}"), &json!({ "name": BACKUP, "instance": "legacy", "databaseVersion": "POSTGRES_18" }));
}

pub(crate) fn flexible_servers(objects: &mut Objects) {
    const OTHER: &str = "subscriptions/prod/resourcegroups/shop/providers/microsoft.dbforpostgresql/flexibleservers/other";
    objects.publish("backups", &json!({}));
    objects.publish("flexibleServers", &json!({ "location": "westus", "properties": { "administratorLogin": "deploy" } }));
    let properties = json!({ "highAvailability": { "mode": "ZoneRedundant" }, "storage": { "storageSizeGB": 100 } });
    objects.stock(OTHER, &json!({ "id": format!("/{OTHER}"), "name": "other", "sku": { "name": "Standard_D2s_v3" }, "properties": properties }));
    for (name, first, last) in [("office", "1.2.3.0", "1.2.3.2"), ("runners", "198.51.100.0", "198.51.100.255")] {
        objects.stock(&format!("{OTHER}/firewallrules/{name}"), &json!({ "name": name, "properties": { "startIpAddress": first, "endIpAddress": last } }));
    }
    for (name, value) in [("azure.extensions", "VECTOR"), ("shared_preload_libraries", "pg_cron")] {
        objects.stock(&format!("{OTHER}/configurations/{name}"), &json!({ "name": name, "properties": { "value": value, "source": "user-override" } }));
    }
}

pub(crate) fn projects(objects: &mut Objects) {
    let allowed = json!({ "ips": ["203.0.113.0/24", "198.51.100.7", "192.0.2.1-192.0.2.9"], "protected_branches_only": false });
    let protected = json!({ "ips": ["203.0.113.0/24"], "protected_branches_only": true });
    for (project, region, allowed) in [("old-sea-7", "aws-eu-central-1", allowed), ("far-hill-8", "aws-us-east-2", protected)] {
        let (place, branch, settings) = (format!("projects/{project}"), format!("br-{project}"), json!({ "allowed_ips": allowed }));
        objects.stock(&place, &json!({ "id": project, "name": "reports", "region_id": region, "settings": settings, "store_passwords": false }));
        objects.stock(&format!("{place}/branches/{branch}"), &json!({ "id": branch, "project_id": project, "default": true, "protected": true }));
        objects.stock(&format!("{place}/branches/{branch}/databases/neondb"), &json!({ "branch_id": branch }));
        for kind in ["read_write", "read_only"] {
            let compute = format!("ep-{kind}-{project}");
            objects.stock(&format!("{place}/endpoints/{compute}"), &json!({ "id": compute, "project_id": project, "branch_id": branch, "type": kind }));
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::rds(
    Provider::Aws,
    "db.m7g.large",
    capacity("db.m7g.xlarge", None, None),
    EMPTY,
    vec![("other", Point::Backup("daily".to_owned())), ("other", Point::Time("2026-12-24T00:00:00Z".parse()?))],
    [vec![[group("sg-2"), group("sg-3")].into()], vec![BTreeSet::new(), [range("10.0.0.0/16")].into()]],
    &["final-00000000000000000000000000000007"]
)]
#[case::azure(
    Provider::Azure,
    "Standard_D2s_v3",
    capacity("Standard_D4s_v3", None, None),
    Origin::Empty { engine: Engine::Postgres, version: Some("18"), administrator: Some(&LOGIN) },
    vec![("other", Point::Backup(TAKEN.to_owned()))],
    [
        vec![[range("1.2.3.0/31"), range("203.0.113.0/24")].into(), [range("198.51.100.0/24"), range("203.0.113.0/24")].into(), BTreeSet::new()],
        vec![[range("10.0.0.7/16")].into(), [range("2001:db8::/32")].into(), [Source::Tag("AzureCloud".to_owned())].into()],
    ]
)]
#[case::digitalocean(
    Provider::Digitalocean,
    "db-s-1vcpu-1gb",
    capacity("db-s-2vcpu-4gb", None, None),
    EMPTY,
    vec![(CLUSTER, Point::Backup(TAKEN.to_owned()))],
    [
        vec![[range("10.0.0.0/16"), range("203.0.113.7"), Source::Machine("163973392".to_owned()), Source::Tag("web".to_owned())].into(), [Source::EVERYONE].into()],
        vec![BTreeSet::new(), [group("sg-1")].into(), [range("2001:db8::/32")].into(), [Source::EVERYONE, Source::Tag("web".to_owned())].into()],
    ]
)]
#[case::cloud_sql(
    Provider::Google,
    "db-custom-2-7680",
    capacity("db-custom-4-15360", None, None),
    EMPTY,
    vec![("legacy", Point::Backup(BACKUP.to_owned())), ("other", Point::Time("2026-12-24T00:00:00Z".parse()?))],
    [vec![[range("192.0.2.0/24"), range("198.51.100.0/24")].into(), BTreeSet::new()], vec![[range("10.0.0.0/16")].into(), [range("2001:db8::/32")].into()]],
    &["projects/shop/backups/2"]
)]
#[case::neon(
    Provider::Neon,
    "0.25-2",
    Capacity { suspend_timeout: Some(SuspendTimeout::After(SignedDuration::from_mins(10))), ..capacity("1-4", None, None) },
    EMPTY,
    vec![("old-sea-7/br-old-sea-7", Point::Time("2026-12-29T00:00:00Z".parse()?))],
    [vec![[range("203.0.113.9"), range("198.51.100.0/24"), range("192.0.2.1-192.0.2.9")].into(), BTreeSet::new(), [Source::EVERYONE].into()], vec![[group("sg-1")].into()]]
)]
fn a_supplier_orders_restores_changes_removes_and_copies_a_server_whatever_is_lost(
    #[case] provider: Provider,
    #[case] size: &'static str,
    #[case] larger: Capacity,
    #[case] origin: Origin<'static>,
    #[case] copies: Vec<(&'static str, Point)>,
    #[case] sources: [Vec<BTreeSet<Source>>; 2],
    #[case(default(&[]))] retained: &[&str],
) -> Outcome {
    let [admitted, refused] = &sources;
    supplied(provider, async |internet, service, servers| {
        let sized = |size: &str, nodes, gibibytes: Option<u64>| capacity(size, nodes, gibibytes.filter(|_| servers.capabilities().sizes_storage));
        let (whole, first) = (sized(size, Some(2), Some(100)), admitted.first().ok_or("the row admits nobody")?);
        let request = Request { sources: Some(first), ..order("orders", origin, &whole) };
        Box::pin(keeps_the_contract::<Server, _>(internet, servers, async || Ok((&whole, first)), |(capacity, sources)| Request { sources: Some(sources), ..order("orders", origin, capacity) }))
            .await?;
        for (server, point) in copies {
            let stage = async || Ok((capacity(size, None, None), point.clone()));
            Box::pin(keeps_the_contract::<Server, _>(internet, servers, stage, |(capacity, point)| order("copy", Origin::Restored { server, point }, capacity))).await?;
        }

        let adopted = async || adopted(service).await;
        for sizes in [[(None, Some(50)), (Some(2), Some(100))], [(Some(1), Some(200)), (Some(1), Some(200))]] {
            let [asked, want] = sizes.map(|(nodes, gibibytes)| Capacity { suspend_timeout: larger.suspend_timeout, ..sized(&larger.size, nodes, gibibytes) });
            let resize =
                async |held: &ObjectReference| Ok(servers.change(held, &Change { capacity: Some(asked.clone()), ..Change::default() }, Uuid::new_v4(), servers.limits().step).await.map(drop)?);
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
                let answer = servers.change(held, &Change { sources: Some(SourceChange::Replace(wanted)), ..Change::default() }, Uuid::new_v4(), servers.limits().step).await;
                let left = sources(held).await?;
                assert!(former.intersection(wanted).all(|source| left.contains(source)), "{former:?} became {left:?} on the way to {wanted:?}");
                Ok(answer.map(drop)?)
            };
            let reached = async |held: &ObjectReference| {
                let left = servers.require(held).await?.observed;
                assert_eq!(left.sources.as_ref(), Some(wanted), "sources a change left");
                assert!(left.endpoint(Route::Public).is_some(), "a server that admits {wanted:?} can admit this computer again");
                Ok(left.sources)
            };
            converges(internet, adopted, admit, reached).await?;
        }
        internet.reset().await?;
        let held = adopted().await?;
        for stated in refused {
            internet.written();
            let changed = servers.change(&held, &Change { sources: Some(SourceChange::Replace(stated)), ..Change::default() }, Uuid::new_v4(), servers.limits().step).await;
            let ordered = servers.review(&Request { sources: Some(stated), ..request.clone() });
            let refusals = [changed.err(), ordered.err()].map(|error| error.and_then(|error| error.refusal()).is_some());
            assert_eq!((refusals, internet.written()), ([true; 2], 0), "a change and an order that state {stated:?}, and what was sent");
        }

        let ordered = async || {
            let owner = Uuid::new_v4();
            Ok(ObjectReference::new::<Server>(bought(servers, request.clone(), owner).await?.identity, Some(owner)))
        };
        let restorable = async |held: &ObjectReference| {
            let (server, size) = (&*held.identity.id, capacity(size, None, None));
            let backups = service.backups(server).await?.into_iter().map(|backup| backup.id).collect::<Vec<_>>();
            assert_eq!(backups, retained, "backups of a server that was removed");
            for point in backups.iter().cloned().map(Point::Backup) {
                bought(servers, order("copy", Origin::Restored { server, point: &point }, &size), Uuid::new_v4()).await?;
            }
            Ok(backups)
        };
        converges(internet, ordered, async |held| Ok(servers.remove(held, REMOVAL, LIMIT).await.map(drop)?), restorable).await?;

        internet.reset().await?;
        let (before, source) = (census(servers).await?, stocked(service).await?);
        let expires_at = Timestamp::from_second(Timestamp::now().as_second() + 3_600)?;
        let copying = CopyOrder::prepare(&source, Point::Latest, Some(expires_at)).await?;
        let copy = opened(service, &bought(servers, copying.request("copy"), REMOVAL).await?, Some(REMOVAL)).await?;
        let Copied { client, administrator, .. } = copying.complete(copy, REMOVAL, LIMIT).await?;
        let copied = &client.server.observed;
        assert_eq!((copied.expires_at, &copied.sources), (Some(expires_at), &source.server.observed.sources), "the end of a copy, and who reaches it");
        assert!(!administrator.endpoint.pooled, "an administrator signs in at the server itself: {administrator:?}");
        internet.written();
        copying.complete(client.clone(), REMOVAL, LIMIT).await?;
        let again = internet.written();
        client.issue_administrator(Route::Public, REMOVAL, LIMIT).await?;
        assert_eq!(again, internet.written(), "writes of a copy that is completed again, which only renews its administrator");
        for _ in 0..2 {
            copying.discard(servers, &client.reference, OWNER, LIMIT).await?;
        }
        assert_eq!((census(servers).await?, service.backups(&client.reference.identity.id).await?), (before, Vec::new()), "servers once a copy was discarded, and its backups");
        Ok(())
    })
}

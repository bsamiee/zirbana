use core::{assert_matches, convert::identity, time::Duration};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::sync::{Arc, LazyLock};

use jiff::Timestamp;
use reqwest::{Method, StatusCode};
use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use zirbana_accounts::{Condition, Identity, Lookup, ObjectReference, Observation, Owner, Provider, Refusal, Resource, Supplier, SyncStatus};
use zirbana_accounts_tests::{AwsProtocol, Bytes, Cloud, Outcome, Reply, Shelf, accounts, bought, census, keeps_the_contract, online, orders_once, reply};
use zirbana_managed_databases::Trust;
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::{
    AdministratorLogin, AdministratorSource, Capabilities, Capacity, Change, Engine, Firewall, Login, Network, Origin, Point, Request, Role, Route, Server, Source, SourceChange, SuspendTimeout,
};

use crate::scenarios::{
    BACKUP, CLUSTER, EMPTY, EVERYONE, LIMIT, NOBODY, OWNER, REMOVAL, TAKEN, capacity, instances, opened, order, range, resizes_and_replaces_firewall_rules, retains_a_restorable_backup, service,
    supplied,
};

// --- [VALUES] --------------------------------------------------------------------------

const ORDERS: &str = "DBInstances/orders";
const PROTECTED: &str = "far-hill-8/br-far-hill-8";
const REPORTS: &str = "old-sea-7/br-old-sea-7";

static LOGIN: LazyLock<Login> = LazyLock::new(|| Login { user: "deploy".to_owned(), password: SecretString::from("secret") });
static LARGER: LazyLock<Capacity> = LazyLock::new(|| capacity("large", None, Some(200)));
static SUSPENDED: LazyLock<Capacity> = LazyLock::new(|| Capacity { suspend_timeout: Some(SuspendTimeout::Never), ..capacity("large", None, None) });
static PUBLIC: LazyLock<Network> = LazyLock::new(|| Network { id: "vpc-1".to_owned(), dns_zone: None, public: true });
static PRIVATE: LazyLock<Network> = LazyLock::new(|| Network { public: false, ..PUBLIC.clone() });
static ZONED: LazyLock<Network> = LazyLock::new(|| Network { dns_zone: Some("internal".to_owned()), ..PRIVATE.clone() });
static OFFICE: LazyLock<BTreeSet<Source>> = LazyLock::new(|| [range("203.0.113.0/24")].into());
static VISITOR: LazyLock<BTreeSet<Source>> = LazyLock::new(|| [range("198.51.100.7")].into());
static SNAPSHOT: LazyLock<Point> = LazyLock::new(|| Point::Backup("snap-1".to_owned()));

// --- [FIXTURES] ------------------------------------------------------------------------

fn administered() -> Origin<'static> { Origin::Empty { engine: Engine::Postgres, version: Some("18"), administrator: Some(&LOGIN) } }

fn observed_server(condition: Condition) -> Observation<Server> {
    let (capacity, sources) = (Some(capacity("large", Some(2), Some(100))), Some([Source::SecurityGroup("sg-1".to_owned())].into()));
    let administrator = Some(AdministratorLogin { user: "deploy".to_owned(), database: "postgres".to_owned(), password: AdministratorSource::Caller });
    let server = Server { engine: Engine::Postgres.into(), version: None, capacity, state: None, role: Role::Primary, network: None, sources, endpoints: Vec::new(), administrator, .. };
    Observation::new("orders", "orders", None, condition, server)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDERS]

#[rstest]
#[case::digitalocean(
    Provider::Digitalocean,
    "db-s-1vcpu-1gb",
    "db-s-2vcpu-4gb",
    EMPTY,
    vec![(CLUSTER, Point::Backup(TAKEN.to_owned()))],
    [
        vec![[range("10.0.0.0/16"), range("203.0.113.7"), Source::Machine("163973392".to_owned()), Source::Tag("web".to_owned())].into(), [Source::EVERYONE].into()],
        vec![BTreeSet::new(), [Source::SecurityGroup("sg-1".to_owned())].into(), [range("2001:db8::/32")].into(), [Source::EVERYONE, Source::Tag("web".to_owned())].into()],
    ]
)]
#[case::azure(
    Provider::Azure,
    "Standard_D2s_v3",
    "Standard_D4s_v3",
    administered(),
    vec![("other", Point::Backup(TAKEN.to_owned()))],
    [
        vec![[range("1.2.3.0/31"), range("203.0.113.0/24")].into(), [range("198.51.100.0/24"), range("203.0.113.0/24")].into(), BTreeSet::new()],
        vec![[range("10.0.0.7/16")].into(), [Source::Tag("AzureCloud".to_owned())].into(), [range("2001:db8::/32")].into(), [Source::SecurityGroup("sg-1".to_owned())].into()],
    ]
)]
#[case::cloud_sql(
    Provider::Google,
    "db-custom-2-7680",
    "db-custom-4-15360",
    EMPTY,
    vec![("legacy", Point::Backup(BACKUP.to_owned())), ("other", Point::Time("2026-12-24T00:00:00Z".parse()?))],
    [
        vec![[range("192.0.2.0/24"), range("198.51.100.0/24")].into(), BTreeSet::new()],
        vec![[Source::Machine("7".to_owned())].into(), [range("10.0.0.0/16")].into(), [range("2001:db8::/32")].into()],
    ]
)]
fn a_supplier_orders_restores_changes_and_copies_a_server_whatever_is_lost(
    #[case] provider: Provider,
    #[case] size: &'static str,
    #[case] larger: &str,
    #[case] origin: Origin<'static>,
    #[case] copies: Vec<(&'static str, Point)>,
    #[case] sources: [Vec<BTreeSet<Source>>; 2],
) -> Outcome {
    supplied(provider, async |internet, service| {
        let servers: &dyn Supplier<Server> = &*service;
        keeps_the_contract::<Server, _>(internet, servers, async || Ok(capacity(size, Some(2), Some(100))), |capacity| Request { sources: Some(&EVERYONE), ..order("orders", origin, capacity) })
            .await?;
        for (server, point) in copies {
            orders_once::<Server, _>(internet, servers, async || Ok((capacity(size, None, None), point.clone())), |(capacity, point)| order("copy", Origin::Restored { server, point }, capacity))
                .await?;
        }
        let whole = capacity(size, Some(2), Some(100));
        let request = Request { sources: Some(&EVERYONE), ..order("orders", origin, &whole) };
        resizes_and_replaces_firewall_rules(internet, servers, &request, larger, async || Ok(()), sources).await?;
        internet.reset().await?;
        let source = opened(&service, &bought(servers, request, OWNER).await?, Some(OWNER)).await?;
        let copying = CopyOrder::prepare(&source, Point::Latest).await?.temporary(&*service, "2127-01-01T00:00:00Z".parse()?)?;
        let copy = bought(servers, copying.request("copy"), REMOVAL).await?;
        for _ in 0..2 {
            copying.discard(servers, "copy", REMOVAL, OWNER, LIMIT).await?;
        }
        let left = census(servers).await?.into_iter().find(|server| server.identity == copy.identity);
        assert_eq!((left, servers.require(&source.reference).await?), (None, source.server), "a copy that was discarded, and its source");
        assert_eq!(service.backups(&copy.identity.id).await?, [], "backups of a copy that was discarded");
        Ok(())
    })
}

#[test]
fn cloud_sql_neither_restores_over_a_server_nor_removes_the_one_of_a_new_owner() -> Outcome {
    supplied(Provider::Google, async |internet, service| {
        let servers: &dyn Supplier<Server> = &*service;
        let size = &capacity("db-custom-2-7680", None, None);
        let [backup, logged, unlogged] = [Point::Backup(BACKUP.to_owned()), Point::Time("2026-12-24T00:00:00Z".parse()?), Point::Time("2026-12-19T00:00:00Z".parse()?)];
        for (server, point, is_refused) in [("legacy", &backup, true), ("other", &logged, false)] {
            internet.reset().await?;
            let restore = order("copy", Origin::Restored { server, point }, size);
            bought(servers, restore.clone(), OWNER).await?;
            internet.written();
            let stranger = servers.create(restore, REMOVAL).await;
            assert_eq!((stranger.is_err(), internet.written()), (is_refused, usize::from(!is_refused)), "a stranger orders the same restore: {stranger:?}");
        }
        let early = servers.create(order("early", Origin::Restored { server: "other", point: &unlogged }, size), OWNER).await.err().and_then(|error| error.refusal());
        assert_matches!((early, internet.written()), (Some(Refusal::State(_)), 0), "a time before the log of the source");
        let original = bought(servers, order("orders", EMPTY, size), OWNER).await?;
        servers.mark(&original, REMOVAL).await?;
        internet.written();
        let removed = servers.delete(&original, OWNER).await.err().and_then(|error| error.refusal());
        assert_eq!((removed, internet.written()), (Some(Refusal::Foreign), 0), "the new owner keeps the server");
        retains_a_restorable_backup(internet, &*service, &order("orders", EMPTY, size), "projects/shop/backups/2").await
    })
}

#[rstest]
#[case::administrator_of_a_cluster(Provider::Digitalocean, |order| Request { origin: administered(), ..order })]
#[case::cluster_open_to_everyone(Provider::Digitalocean, |order| Request { sources: None, ..order })]
#[case::compute_that_stops(Provider::Digitalocean, |order| Request { capacity: &SUSPENDED, ..order })]
#[case::another_engine(Provider::Google, |order| Request { origin: Origin::Empty { engine: Engine::Valkey, version: None, administrator: None }, ..order })]
#[case::mysql_for_want_of_a_version(Provider::Google, |order| Request { origin: Origin::Empty { engine: Engine::Postgres, version: None, administrator: None }, ..order })]
#[case::another_administrator(Provider::Google, |order| Request { origin: administered(), ..order })]
#[case::no_administrator(Provider::Azure, identity)]
#[case::public_server_in_a_network(Provider::Azure, |order| Request { origin: administered(), network: Some(&PUBLIC), sources: None, ..order })]
#[case::firewall_in_a_network(Provider::Azure, |order| Request { origin: administered(), network: Some(&PRIVATE), ..order })]
#[case::zone_of_a_network(Provider::Aws, |order| Request { network: Some(&ZONED), sources: None, ..order })]
#[case::storage(Provider::Neon, |order| Request { capacity: &LARGER, ..order })]
#[case::end_of_a_new_server(Provider::Neon, |order| Request { expires_at: Some(Timestamp::MAX), ..order })]
#[case::network_of_yours(Provider::Neon, |order| Request { network: Some(&PUBLIC), ..order })]
#[case::snapshot(Provider::Neon, |order| Request { origin: Origin::Restored { server: REPORTS, point: &SNAPSHOT }, ..order })]
#[case::addresses_of_a_branch(Provider::Neon, |order| Request { origin: Origin::Restored { server: REPORTS, point: &Point::Latest }, sources: Some(&NOBODY), ..order }, false)]
#[case::addresses_a_copy_loses(Provider::Neon, |order| Request { origin: Origin::Restored { server: PROTECTED, point: &Point::Latest }, sources: Some(&OFFICE), ..order }, false)]
fn an_order_no_supplier_can_fill_is_refused_before_it_is_sent(
    #[case] provider: Provider,
    #[case] edit: fn(Request<'static>) -> Request<'static>,
    #[case(default(true))] is_known_offline: bool,
) -> Outcome {
    static SMALL: LazyLock<Capacity> = LazyLock::new(|| capacity("0.25-2", None, None));
    supplied(provider, async |internet, service| {
        let (servers, request): (&dyn Supplier<Server>, _) = (&*service, edit(Request { sources: Some(&EVERYONE), ..order("orders", EMPTY, &SMALL) }));
        let stated = servers.review(&request).err().and_then(|error| error.refusal());
        let ordered = servers.order(&request, OWNER, None, &[], Duration::from_mins(1)).await.err().and_then(|error| error.refusal());
        assert_matches!(ordered, Some(Refusal::Unsupported(_) | Refusal::Invalid(_)));
        assert_eq!((stated, internet.written()), (ordered.filter(|_| is_known_offline), 0), "what a plan can say without a request, and what was sent");
        Ok(())
    })
}

// --- [CHANGES]

#[rstest]
#[case::cloud_sql(Provider::Google, Shelf::google(instances), "db-custom-2-7680", "db-custom-4-15360", |request: &zirbana_accounts_tests::Request<Bytes>| {
    (request.method() == Method::PUT).then(|| reply(StatusCode::PRECONDITION_FAILED, r#"{ "error": { "code": 412, "message": "Condition does not match.", "errors": [{ "reason": "staleData" }] } }"#))
})]
#[case::rds(Provider::Aws, Shelf::aws(|_| ()), "db.t4g.micro", "db.m7g.large", |request: &zirbana_accounts_tests::Request<Bytes>| {
    request.body().starts_with(b"Action=ModifyDBInstance").then(|| AwsProtocol::Query.failure(StatusCode::BAD_REQUEST, "InvalidDBInstanceState"))
})]
fn a_change_goes_out_again_once_the_server_is_free_and_never_to_the_one_of_a_new_owner(
    #[case] provider: Provider,
    #[case] shelf: Shelf,
    #[case] size: &str,
    #[case] larger: &str,
    #[case] busy: fn(&zirbana_accounts_tests::Request<Bytes>) -> Option<Reply>,
) -> Outcome {
    online(shelf.answering(1, busy), async |internet| {
        let service = service(provider, internet).await?;
        let servers: &dyn Supplier<Server> = &*service;
        let [small, large] = [size, larger].map(|size| capacity(size, None, None));
        let (seen, change) = (bought(servers, order("orders", EMPTY, &small), OWNER).await?, Change { capacity: Some(&large), .. });
        let held = servers.record(&seen, Some(OWNER)).await?;
        internet.written();
        let changed = servers.settle(&held, &change, REMOVAL, LIMIT).await?;
        assert_eq!((changed.observed.capacity.as_ref().map(|capacity| capacity.size.as_str()), internet.written()), (Some(larger), 2), "a change that was refused once");
        servers.mark(&changed, REMOVAL).await?;
        internet.written();
        let late = servers.apply(&seen, &change, OWNER).await.err().and_then(|error| error.refusal());
        assert_eq!((late, internet.written()), (Some(Refusal::Foreign), 0), "a server that went to somebody else since the look");
        Ok(())
    })
}

#[rstest]
#[case::failed_server_is_repaired(observed_server(Condition::Failed("the storage is full".to_owned())), Change { capacity: Some(&LARGER), .. }, Ok(SyncStatus::OutOfSync))]
#[case::failed_server_stays_as_it_is(observed_server(Condition::Failed("the storage is full".to_owned())), Change { .. }, Err(ErrorKind::ResourceBusy))]
#[case::busy_server_waits(observed_server(Condition::Pending), Change { capacity: Some(&LARGER), .. }, Ok(SyncStatus::Progressing))]
#[case::deleting_server(observed_server(Condition::Leaving), Change { capacity: Some(&LARGER), .. }, Err(ErrorKind::ResourceBusy))]
#[case::source_beside_unknown_ones(
    observed_server(Condition::Ready).map(|server| Server { sources: None, ..server }),
    Change { sources: Some(SourceChange::Adjust { admit: &VISITOR, withdraw: &NOBODY }), .. },
    Err(ErrorKind::ResourceBusy)
)]
#[case::password_nobody_keeps(observed_server(Condition::Pending), Change { administrator: Some(AdministratorSource::SecretStore), .. }, Err(ErrorKind::Unsupported))]
#[case::nobody_admitted(observed_server(Condition::Pending), Change { sources: Some(SourceChange::Replace(&NOBODY)), .. }, Err(ErrorKind::Unsupported))]
#[case::compute_that_stops(observed_server(Condition::Pending), Change { capacity: Some(&SUSPENDED), .. }, Err(ErrorKind::Unsupported))]
fn a_change_waits_for_a_busy_server_and_is_refused_where_the_supplier_has_none_like_it(
    #[case] server: Observation<Server>,
    #[case] change: Change<'static>,
    #[case] expected: Result<SyncStatus, ErrorKind>,
) {
    let capabilities = Capabilities { firewall: Firewall::OpenWithoutSources, .. };
    let status = match Server::compare(&server, &change, capabilities).status() {
        SyncStatus::Refused(refusal) => Err(refusal.kind()),
        status => Ok(status),
    };
    assert_eq!(status, expected);
}

// --- [RDS]

#[rstest]
#[case::still_creating(json!({ "DBInstanceStatus": "creating" }), [false, true])]
#[case::with_data(json!({}), [true, false])]
#[case::replica(json!({ "ReadReplicaSourceDBInstanceIdentifier": "main" }), [false, false])]
#[case::copy_with_an_end(json!({ "TagList": { "Tag": [{ "Key": Owner::KEY, "Value": OWNER }, { "Key": "expires-at", "Value": "1798761600" }] } }), [false, false])]
fn rds_leaves_a_snapshot_or_the_automated_backups_of_a_server_that_holds_data(#[case] state: Value, #[case] want: [bool; 2]) -> Outcome {
    let shelf = Arc::new(Shelf::aws(move |objects| {
        let owner = json!({ "Tag": [{ "Key": Owner::KEY, "Value": OWNER }] });
        objects.stock(ORDERS, &json!({ "DBInstanceIdentifier": "orders", "DbiResourceId": "db-orders", "TagList": owner }));
        objects.edit(ORDERS, &state);
    }));
    online(Arc::clone(&shelf), async |internet| {
        let service = service(Provider::Aws, internet).await?;
        let servers: &dyn Supplier<Server> = &*service;
        let identity = Identity { id: "orders".to_owned(), immutable: "db-orders".to_owned() };
        servers.remove(&ObjectReference::new::<Server>(identity, Some(OWNER)), REMOVAL).await?;
        let left = [format!("DBSnapshots/final-{}", REMOVAL.simple()), "DBInstanceAutomatedBackups/orders".to_owned()].map(|place| shelf.change(|objects| objects.get(&place).is_some()));
        assert_eq!((servers.read(Lookup::Id("orders")).await?, left), (None, want), "the server, its final snapshot and its automated backups");
        Ok(())
    })
}

#[test]
fn an_rds_copy_starts_with_the_settings_of_its_source() -> Outcome {
    let shelf = Arc::new(Shelf::aws(|objects| {
        let groups = json!({ "DBParameterGroup": [{ "DBParameterGroupName": "preloading" }] });
        let source = json!({
            "DBInstanceIdentifier": "orders", "DbiResourceId": "db-orders", "DBParameterGroups": groups, "IAMDatabaseAuthenticationEnabled": "true", "StorageType": "io2", "Iops": "1000",
        });
        objects.stock(ORDERS, &source);
    }));
    online(Arc::clone(&shelf), async |internet| {
        let service = service(Provider::Aws, internet).await?;
        let (servers, point): (&dyn Supplier<Server>, _) = (&*service, Point::Time("2026-12-24T00:00:00Z".parse()?));
        servers.create(order("copy", Origin::Restored { server: "orders", point: &point }, &capacity("db.m7g.large", None, None)), OWNER).await?;
        let settings = [ORDERS, "DBInstances/copy"].map(|place| {
            shelf.change(|objects| ["DBParameterGroups", "IAMDatabaseAuthenticationEnabled", "StorageType", "Iops"].map(|setting| objects.get(place).map(|server| server[setting].clone())))
        });
        let [source, copy] = settings;
        assert_eq!(copy, source);
        Ok(())
    })
}

#[test]
fn an_rds_server_is_ordered_by_the_name_that_the_id_of_its_zone_stands_for() -> Outcome {
    let shelf = Shelf::aws(|objects| objects.stock("AvailabilityZones/use1-az2", &json!({ "zoneId": "use1-az2", "zoneName": "us-east-1b" })));
    online(shelf, async |internet| {
        let servers: &dyn Supplier<Server> = &accounts::aws(internet, "us-east-1").await.in_zone(Some("use1-az2"));
        let server = bought(servers, order("orders", EMPTY, &capacity("db.m7g.large", None, None)), OWNER).await?;
        assert_eq!(server.observed.zone.as_deref(), Some("us-east-1b"), "RDS takes no ID of a zone");
        Ok(())
    })
}

// --- [TRUST]

#[rstest]
#[case::authority_of_the_instance("GOOGLE_MANAGED_INTERNAL_CA", "203.0.113.5", Trust::Server("its certificate".to_owned()))]
#[case::shared_authority("GOOGLE_MANAGED_CAS_CA", "a1.b2.europe-west1.sql.goog", Trust::Authority("its certificate".to_owned()))]
#[case::authority_of_the_customer("CUSTOMER_MANAGED_CAS_CA", "a1.b2.europe-west1.sql.goog", Trust::Authority("its certificate".to_owned()))]
fn cloud_sql_is_reached_by_what_its_certificate_proves(#[case] mode: &'static str, #[case] host: &str, #[case] trust: Trust) -> Outcome {
    const PLACE: &str = "v1/projects/shop/instances/orders";
    let shelf = Shelf::google(move |objects| {
        instances(objects);
        let names = json!([{ "name": "a1.b2.europe-west1.sql.goog", "connectionType": "PUBLIC", "dnsScope": "INSTANCE" }]);
        let access = json!({ "tier": "db-custom-2-7680", "ipConfiguration": { "ipv4Enabled": true, "serverCaMode": mode } });
        objects.stock(PLACE, &json!({ "name": "orders", "ipAddresses": [{ "type": "PRIMARY", "ipAddress": "203.0.113.5" }], "dnsNames": names, "settings": access }));
        objects.stock(&format!("{PLACE}/connectSettings"), &json!({ "serverCaMode": mode, "serverCaCert": { "cert": "its certificate" } }));
    });
    online(shelf, async |internet| {
        let service = service(Provider::Google, internet).await?;
        let server = (&*service as &dyn Supplier<Server>).read(Lookup::Id("orders")).await?.ok_or("the instance is missing")?;
        let reached = server.observed.endpoint(Route::Public).map(|endpoint| endpoint.host.to_string());
        assert_eq!((reached.as_deref(), service.trust(&server).await?), (Some(host), trust));
        Ok(())
    })
}

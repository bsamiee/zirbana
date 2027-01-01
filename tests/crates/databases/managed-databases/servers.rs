use core::{assert_matches, convert::identity};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::sync::{Arc, LazyLock};

use jiff::Timestamp;
use reqwest::{Method, StatusCode};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{Condition, Identity, Lookup, ObjectReference, Observation, Owner, Provider, Refusal, Resource, Supplier, SyncStatus};
use zirbana_accounts_tests::{Bytes, Cloud, Objects, Outcome, Reply, Shelf, accounts, bought, online, reply};
use zirbana_managed_databases::Trust;
use zirbana_managed_databases::servers::{
    AdministratorLogin, AdministratorSource, Capabilities, Capacity, Change, Engine, Network, Origin, Point, Request, Role, Route, Server, Source, SourceChange, SuspendTimeout,
};

use crate::suppliers::{BACKUP, EMPTY, LIMIT, LOGIN, OWNER, REMOVAL, adopted, capacity, cloud_sql, order, range, rds, served, stocked, supplied};

// --- [VALUES] --------------------------------------------------------------------------

static EVERYONE: LazyLock<BTreeSet<Source>> = LazyLock::new(|| [Source::EVERYONE].into());
static OFFICE: LazyLock<BTreeSet<Source>> = LazyLock::new(|| [range("203.0.113.0/24")].into());
static NOBODY: BTreeSet<Source> = BTreeSet::new();
static LARGER: LazyLock<Capacity> = LazyLock::new(|| capacity("large", None, Some(200)));
static SUSPENDED: LazyLock<Capacity> = LazyLock::new(|| Capacity { suspend_timeout: Some(SuspendTimeout::Never), ..capacity("large", None, None) });
static PUBLIC: LazyLock<Network> = LazyLock::new(|| Network { id: "vpc-1".to_owned(), dns_zone: None, public: true });
static PRIVATE: LazyLock<Network> = LazyLock::new(|| Network { public: false, ..PUBLIC.clone() });
static ZONED: LazyLock<Network> = LazyLock::new(|| Network { dns_zone: Some("internal".to_owned()), ..PRIVATE.clone() });
static SNAPSHOT: LazyLock<Point> = LazyLock::new(|| Point::Backup("snap-1".to_owned()));

// --- [FIXTURES] ------------------------------------------------------------------------

fn administered() -> Origin<'static> { Origin::Empty { engine: Engine::Postgres, version: Some("18"), administrator: Some(&LOGIN) } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDERS]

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
#[case::network_of_yours(Provider::Neon, |order| Request { network: Some(&PRIVATE), ..order })]
#[case::snapshot(Provider::Neon, |order| Request { origin: Origin::Restored { server: "old-sea-7/br-old-sea-7", point: &SNAPSHOT }, ..order })]
#[case::addresses_of_a_branch(Provider::Neon, |order| Request { origin: Origin::Restored { server: "old-sea-7/br-old-sea-7", point: &Point::Latest }, sources: Some(&NOBODY), ..order }, false)]
#[case::addresses_a_copy_loses(Provider::Neon, |order| Request { origin: Origin::Restored { server: "far-hill-8/br-far-hill-8", point: &Point::Latest }, sources: Some(&OFFICE), ..order }, false)]
fn an_order_no_supplier_can_fill_is_refused_before_it_is_sent(
    #[case] provider: Provider,
    #[case] edit: fn(Request<'static>) -> Request<'static>,
    #[case(default(true))] is_known_offline: bool,
) -> Outcome {
    static SIZE: LazyLock<Capacity> = LazyLock::new(|| capacity("0.25-2", None, None));
    supplied(provider, async |internet, _, servers| {
        let request = edit(Request { sources: Some(&EVERYONE), ..order("orders", EMPTY, &SIZE) });
        let stated = servers.review(&request).err().and_then(|error| error.refusal());
        let ordered = servers.order(&request, OWNER, None, LIMIT).await.err().and_then(|error| error.refusal());
        assert_matches!(ordered, Some(Refusal::Unsupported(_) | Refusal::Invalid(_)));
        assert_eq!((stated, internet.written()), (ordered.filter(|_| is_known_offline), 0), "what a plan can say without a request, and what was sent");
        Ok(())
    })
}

#[test]
fn cloud_sql_neither_restores_over_a_server_nor_removes_the_one_of_a_new_owner() -> Outcome {
    supplied(Provider::Google, async |internet, _, servers| {
        let size = capacity("db-custom-2-7680", None, None);
        let [backup, logged, unlogged] = [Point::Backup(BACKUP.to_owned()), Point::Time("2026-12-24T00:00:00Z".parse()?), Point::Time("2026-12-19T00:00:00Z".parse()?)];
        for (server, point, refusal) in [("legacy", &backup, Some(ErrorKind::ResourceBusy)), ("other", &logged, None)] {
            let restore = order("copy", Origin::Restored { server, point }, &size);
            bought(servers, restore.clone(), OWNER).await?;
            internet.written();
            let stranger = servers.create(restore, REMOVAL).await.err().map(|error| error.kind());
            assert_eq!((stranger, internet.written()), (refusal, usize::from(refusal.is_none())), "a stranger orders the same restore of {server}");
        }
        let early = servers.create(order("early", Origin::Restored { server: "other", point: &unlogged }, &size), OWNER).await.err().and_then(|error| error.refusal());
        assert_matches!((early, internet.written()), (Some(Refusal::State(_)), 0), "a time before the log of the source");
        let original = bought(servers, order("orders", EMPTY, &size), OWNER).await?;
        servers.mark(&original, REMOVAL).await?;
        internet.written();
        let removed = servers.delete(&original, OWNER).await.err().and_then(|error| error.refusal());
        assert_eq!((removed, internet.written()), (Some(Refusal::Foreign), 0), "the new owner keeps the server");
        Ok(())
    })
}

// --- [CHANGES]

#[rstest]
#[case::cloud_sql(Provider::Google, Shelf::google(cloud_sql), "db-custom-4-15360", |request: &zirbana_accounts_tests::Request<Bytes>| {
    (request.method() == Method::PUT).then(|| reply(StatusCode::PRECONDITION_FAILED, r#"{ "error": { "code": 412, "message": "Condition does not match.", "errors": [{ "reason": "staleData" }] } }"#))
})]
#[case::rds(Provider::Aws, Shelf::aws(rds), "db.m7g.xlarge", |request: &zirbana_accounts_tests::Request<Bytes>| {
    request.body().starts_with(b"Action=ModifyDBInstance").then(|| reply(StatusCode::BAD_REQUEST, "<ErrorResponse><Error><Code>InvalidDBInstanceState</Code></Error></ErrorResponse>"))
})]
fn a_change_goes_out_again_once_the_server_is_free_and_never_to_the_one_of_a_new_owner(
    #[case] provider: Provider,
    #[case] shelf: Shelf,
    #[case] larger: &str,
    #[case] busy: fn(&zirbana_accounts_tests::Request<Bytes>) -> Option<Reply>,
) -> Outcome {
    served(provider, shelf.answering(1, busy), async |internet, service, servers| {
        let (held, change) = (adopted(service).await?, Change { capacity: Some(capacity(larger, None, None)), ..Change::default() });
        let seen = servers.require(&held).await?;
        internet.written();
        let changed = servers.change(&held, &change, REMOVAL, LIMIT).await?;
        assert_eq!((changed.observed.capacity.map(|capacity| capacity.size), internet.written()), (Some(larger.to_owned()), 2), "a change that was refused once");
        servers.mark(&seen, REMOVAL).await?;
        internet.written();
        let late = servers.apply(&seen, &change, OWNER).await.err().and_then(|error| error.refusal());
        assert_eq!((late, internet.written()), (Some(Refusal::Foreign), 0), "a server that went to somebody else since the look");
        Ok(())
    })
}

#[rstest]
#[case::failed_server_is_repaired(Condition::Failed("the storage is full".to_owned()), Change { capacity: Some(LARGER.clone()), ..Change::default() }, Ok(SyncStatus::OutOfSync))]
#[case::failed_server_stays_as_it_is(Condition::Failed("the storage is full".to_owned()), Change::default(), Err(ErrorKind::ResourceBusy))]
#[case::busy_server_waits(Condition::Pending, Change { capacity: Some(LARGER.clone()), ..Change::default() }, Ok(SyncStatus::Progressing))]
#[case::deleting_server(Condition::Leaving, Change { capacity: Some(LARGER.clone()), ..Change::default() }, Err(ErrorKind::ResourceBusy))]
#[case::source_beside_unknown_ones(Condition::Ready, Change { sources: Some(SourceChange::Adjust { admit: &OFFICE, withdraw: &NOBODY }), ..Change::default() }, Err(ErrorKind::ResourceBusy))]
#[case::password_nobody_keeps(Condition::Pending, Change { administrator: Some(AdministratorSource::SecretStore), ..Change::default() }, Err(ErrorKind::Unsupported))]
fn a_change_waits_for_a_busy_server_and_is_refused_where_the_supplier_has_none_like_it(
    #[case] condition: Condition,
    #[case] change: Change<SourceChange<'static>>,
    #[case] want: Result<SyncStatus, ErrorKind>,
) {
    let administrator = Some(AdministratorLogin { user: "deploy".to_owned(), database: "postgres".to_owned(), password: AdministratorSource::Caller });
    let capacity = Some(capacity("large", Some(2), Some(100)));
    let server = Server { engine: Engine::Postgres.into(), version: None, capacity, state: None, role: Role::Primary, network: None, sources: None, endpoints: Vec::new(), administrator, .. };
    let status = match Server::compare(&Observation::new("orders", "orders", None, condition, server), &change, Capabilities::default()).status() {
        SyncStatus::Refused(refusal) => Err(refusal.kind()),
        status => Ok(status),
    };
    assert_eq!(status, want);
}

// --- [RDS]

#[rstest]
#[case::still_creating(json!({ "DBInstanceStatus": "creating" }), [false, true])]
#[case::failed(json!({ "DBInstanceStatus": "failed" }), [false, true])]
#[case::with_data(json!({}), [true, false])]
#[case::replica(json!({ "ReadReplicaSourceDBInstanceIdentifier": "main" }), [false, false])]
#[case::copy_with_an_end(json!({ "TagList": { "Tag": [{ "Key": Owner::KEY, "Value": OWNER }, { "Key": "expires-at", "Value": "1798761600" }] } }), [false, false])]
fn rds_leaves_a_snapshot_or_the_automated_backups_of_a_server_that_holds_data(#[case] state: Value, #[case] want: [bool; 2]) -> Outcome {
    let shelf = Arc::new(Shelf::aws(move |objects| {
        rds(objects);
        for stated in [&json!({ "TagList": { "Tag": [{ "Key": Owner::KEY, "Value": OWNER }] } }), &state] {
            objects.edit("DBInstances/other", stated);
        }
    }));
    served(Provider::Aws, Arc::clone(&shelf), async |_, _, servers| {
        let identity = Identity { id: "other".to_owned(), immutable: "db-other".to_owned() };
        servers.remove(&ObjectReference::new::<Server>(identity, Some(OWNER)), REMOVAL, LIMIT).await?;
        let left = [Owner::name("DBSnapshots/final", REMOVAL), "DBInstanceAutomatedBackups/other".to_owned()].map(|place| shelf.change(|objects| objects.get(&place).is_some()));
        assert_eq!((servers.read(Lookup::Id("other")).await?, left), (None, want), "the server, its final snapshot and its automated backups");
        Ok(())
    })
}

#[test]
fn an_rds_copy_starts_with_the_settings_of_its_source() -> Outcome {
    let shelf = Arc::new(Shelf::aws(rds));
    served(Provider::Aws, Arc::clone(&shelf), async |_, _, servers| {
        servers.create(order("copy", Origin::Restored { server: "other", point: &Point::Latest }, &capacity("db.m7g.large", None, None)), OWNER).await?;
        let settings = |objects: &mut Objects, place: &str| {
            ["DBParameterGroups", "IAMDatabaseAuthenticationEnabled", "StorageType", "Iops", "VpcSecurityGroups"].map(|setting| objects.get(place).map(|server| server[setting].clone()))
        };
        let [source, copy] = ["DBInstances/other", "DBInstances/copy"].map(|place| shelf.change(|objects| settings(objects, place)));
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

// --- [LOGINS]

#[rstest]
#[case::by_a_token_of_rds(Provider::Aws, Ok("app"))]
#[case::nowhere_at_digitalocean(Provider::Digitalocean, Err(Refusal::Unsupported("its roles sign in with passwords alone")))]
fn a_role_signs_in_by_the_identity_of_the_account(#[case] provider: Provider, #[case] want: Result<&str, Refusal>) -> Outcome {
    supplied(provider, async |_, service, _| {
        let signed = stocked(service).await?.identity(Route::Public, "app", "orders").await;
        assert_eq!(signed.map(|access| access.login.user).map_err(|error| error.refusal()), want.map(str::to_owned).map_err(Some));
        Ok(())
    })
}

#[rstest]
#[case::authority_of_the_instance("GOOGLE_MANAGED_INTERNAL_CA", "203.0.113.5", Trust::Server("its certificate".to_owned()))]
#[case::shared_authority("GOOGLE_MANAGED_CAS_CA", "a1.b2.europe-west1.sql.goog", Trust::Authority("its certificate".to_owned()))]
fn cloud_sql_is_reached_by_what_its_certificate_proves(#[case] mode: &'static str, #[case] host: &str, #[case] trust: Trust) -> Outcome {
    const PLACE: &str = "v1/projects/shop/instances/other";
    let shelf = Shelf::google(move |objects| {
        cloud_sql(objects);
        let names = json!([{ "name": "a1.b2.europe-west1.sql.goog", "connectionType": "PUBLIC", "dnsScope": "INSTANCE" }]);
        objects.edit(PLACE, &json!({ "dnsNames": names, "settings": { "ipConfiguration": { "serverCaMode": mode } } }));
        objects.stock(&format!("{PLACE}/connectSettings"), &json!({ "serverCaMode": mode, "serverCaCert": { "cert": "its certificate" } }));
    });
    served(Provider::Google, shelf, async |_, service, servers| {
        let server = servers.read(Lookup::Id("other")).await?.ok_or("the instance is missing")?;
        let reached = server.observed.endpoint(Route::Public).map(|endpoint| endpoint.host.to_string());
        assert_eq!((reached.as_deref(), service.trust(&server).await?), (Some(host), trust));
        Ok(())
    })
}

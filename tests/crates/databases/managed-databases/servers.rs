use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::sync::LazyLock;
use std::sync::mpsc::{Sender, channel};

use async_trait::async_trait;
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use reqwest::{Method, StatusCode, Url};
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::{
    Declaration, Holder, Identity, Location, Lookup, ObjectReference, Observation, Owner, Provider, ProviderError, Records, Refusal, Resource, Supplier, SyncStatus, aws, azure, digitalocean, google,
};
use zirbana_accounts_tests::{Answers, Bytes, Cloud, Internet, Objects, Outcome, Reply, Shelf, bought, google_key, keeps_the_contract, online, orders_once, reply};
use zirbana_managed_databases::servers::{
    Access, Capabilities, Capacity, Change, Engine, Firewall, Login, Network, Origin, Point, Request, Role, Route, Server, Software, Source, SourceChange, State, SuspendTimeout, Trust,
};

use crate::scenarios::{Order, REMOVAL, capacity, discards_an_unfinished_copy, resizes_and_replaces_firewall_rules, retains_a_restorable_backup};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const OWNER: Uuid = Uuid::from_u128(1);

const CREATING: &str = "creating";
const AVAILABLE: &str = "available";
const REPLICA: &str = "replica";
const COPY: &str = "copy";

static LARGER: LazyLock<Capacity> = LazyLock::new(|| capacity("large", None, Some(200)));
static SUSPENDED: LazyLock<Capacity> = LazyLock::new(|| Capacity { suspend_timeout: Some(SuspendTimeout::Never), ..capacity("large", None, None) });
static NOBODY: BTreeSet<Source> = BTreeSet::new();
static VISITOR: Source = Source::Network(IpNet::V4(Ipv4Net::new_assert(Ipv4Addr::new(198, 51, 100, 7), 32)));

#[derive(Debug)]
struct Rds {
    sent: Sender<BTreeMap<String, String>>,
    transfer: Option<Uuid>,
}

#[async_trait]
impl Cloud for Rds {
    async fn answer(&self, request: zirbana_accounts_tests::Request<Bytes>) -> Reply {
        let form = str::from_utf8(request.body()).ok().and_then(|form| Url::parse(&format!("http://rds/?{form}")).ok());
        let form = form.iter().flat_map(|form| form.query_pairs().into_owned()).collect::<BTreeMap<_, _>>();
        let (action, lookup) = (form.get("Action").cloned().unwrap_or_default(), form.get("DBInstanceIdentifier").cloned());
        if !action.starts_with("Describe") {
            drop(self.sent.send(form));
        }
        let listed = [CREATING, AVAILABLE, REPLICA, COPY].into_iter().filter(|state| lookup.as_deref().is_none_or(|id| id == *state));
        let instances = listed.format_with("", |state, out| {
            let source = if state == REPLICA { "orders" } else { "" };
            let expiry = if state == COPY { "<Tag><Key>expires-at</Key><Value>1798761600</Value></Tag>" } else { "" };
            let (resource, owner) = lookup.as_ref().map_or((state, OWNER), |_| self.transfer.map_or(("replacement", OWNER), |owner| (state, owner)));
            out(&format_args!(
                "<DBInstance><DBInstanceIdentifier>{state}</DBInstanceIdentifier><DbiResourceId>db-{resource}</DbiResourceId><DBInstanceArn>arn:{state}</DBInstanceArn>\
                 <Engine>postgres</Engine><DBInstanceStatus>{state}</DBInstanceStatus>\
                 <DBParameterGroups><DBParameterGroup><DBParameterGroupName>preloading</DBParameterGroupName></DBParameterGroup></DBParameterGroups>\
                 <IAMDatabaseAuthenticationEnabled>true</IAMDatabaseAuthenticationEnabled><StorageType>io2</StorageType><Iops>1000</Iops>\
                 <AvailabilityZone>us-east-1b</AvailabilityZone><ReadReplicaSourceDBInstanceIdentifier>{source}</ReadReplicaSourceDBInstanceIdentifier>\
                 <TagList><Tag><Key>{}</Key><Value>{owner}</Value></Tag>{expiry}</TagList></DBInstance>",
                Owner::KEY
            ))
        });
        reply(StatusCode::OK, format!("<{action}Response><{action}Result><DBInstances>{instances}</DBInstances></{action}Result></{action}Response>"))
    }

    async fn reset(&self) -> Outcome { Ok(()) }
}

#[derive(Debug, Default)]
struct BusyRds(AtomicUsize);

#[async_trait]
impl Cloud for BusyRds {
    async fn answer(&self, request: zirbana_accounts_tests::Request<Bytes>) -> Reply {
        if self.writes(&request) && self.0.fetch_add(1, Ordering::Relaxed) == 0 {
            let refusal = "<Error><Type>Sender</Type><Code>InvalidDBInstanceState</Code><Message>The instance is not available</Message></Error>";
            return reply(StatusCode::BAD_REQUEST, format!("<ErrorResponse>{refusal}</ErrorResponse>"));
        }
        let class = if self.0.load(Ordering::Relaxed) > 1 { "db.m7g.large" } else { "db.t4g.micro" };
        let instance = format!(
            "<DBInstanceIdentifier>orders</DBInstanceIdentifier><DbiResourceId>db-orders</DbiResourceId><DBInstanceArn>arn:orders</DBInstanceArn><Engine>postgres</Engine>\
             <DBInstanceStatus>available</DBInstanceStatus><DBInstanceClass>{class}</DBInstanceClass><TagList><Tag><Key>{}</Key><Value>{OWNER}</Value></Tag></TagList>",
            Owner::KEY
        );
        let action = action(&request).unwrap_or_default();
        let result = if action == "GetCallerIdentity" { "<Account>123456789012</Account>".to_owned() } else { format!("<DBInstances><DBInstance>{instance}</DBInstance></DBInstances>") };
        reply(StatusCode::OK, format!("<{action}Response><{action}Result>{result}</{action}Result></{action}Response>"))
    }

    fn writes(&self, request: &zirbana_accounts_tests::Request<Bytes>) -> bool { action(request) == Some("ModifyDBInstance") }
}

#[derive(Debug)]
struct ChangedMeanwhile {
    shelf: Shelf,
    is_known: AtomicBool,
}

#[async_trait]
impl Cloud for ChangedMeanwhile {
    async fn answer(&self, request: zirbana_accounts_tests::Request<Bytes>) -> Reply {
        if request.method() == Method::PUT && !self.is_known.swap(true, Ordering::Relaxed) {
            let refusal = json!({ "error": { "code": 412, "message": "Condition does not match.", "errors": [{ "reason": "staleData" }] } });
            return reply(StatusCode::PRECONDITION_FAILED, refusal.to_string());
        }
        self.shelf.answer(request).await
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

fn action(request: &zirbana_accounts_tests::Request<Bytes>) -> Option<&str> { str::from_utf8(request.body()).ok()?.split('&').find_map(|field| field.strip_prefix("Action=")) }

fn fields<const COUNT: usize>(form: &BTreeMap<String, String>, names: [&str; COUNT]) -> [Option<String>; COUNT] { names.map(|name| form.get(name).cloned()) }

fn instance_of_a_mode(request: &zirbana_accounts_tests::Request<Bytes>) -> Option<serde_json::Value> {
    let path = request.uri().path().split('/').collect::<Vec<_>>();
    match path.as_slice() {
        [.., "instances", mode] => Some(json!({
            "name": mode, "databaseVersion": "POSTGRES_18", "state": "RUNNABLE", "instanceType": "CLOUD_SQL_INSTANCE", "region": "europe-west1",
            "ipAddresses": [{ "type": "PRIMARY", "ipAddress": "203.0.113.5" }],
            "dnsNames": [{ "name": "a1.b2.europe-west1.sql.goog", "connectionType": "PUBLIC", "dnsScope": "INSTANCE" }],
            "settings": { "tier": "db-custom-2-7680", "ipConfiguration": { "ipv4Enabled": true, "serverCaMode": mode } }
        })),
        [.., "instances", mode, "connectSettings"] => Some(json!({ "serverCaMode": mode, "serverCaCert": { "cert": "its certificate" } })),
        _ => None,
    }
}

pub(crate) fn subscription() -> Result<azure::Subscription, ProviderError> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    Ok(azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } })
}

pub(crate) fn project(zone: Option<&str>) -> Outcome<google::Project> {
    let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
    Ok(google::Project { client, id: "shop".to_owned(), location: Location { region: Some("europe-west1".to_owned()), zone: zone.map(str::to_owned) } })
}

async fn rds(endpoint: &str) -> aws::Account {
    let credential = aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None });
    let config = aws::connect(credential, Some("us-east-1")).await.into_builder().endpoint_url(endpoint).build();
    aws::Account::new(&config, Location { region: Some("us-east-1".to_owned()), zone: Some("us-east-1a".to_owned()) })
}

fn clusters(objects: &mut Objects) {
    const OTHER: &str = "ffffffff-ffff-ffff-ffff-ffffffffffff";
    let connection = json!({ "host": "db.example.com", "port": 25_060, "user": "doadmin", "password": "secret", "database": "defaultdb" });
    objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": [], "connection": connection }));
    let rules = json!([{ "type": "ip_addr", "value": "203.0.113.0/24" }, { "type": "ip_addr", "value": "10.0.0.0/16" }]);
    objects.stock(
        "databases",
        &format!("databases/{OTHER}"),
        &json!({ "id": OTHER, "name": "other", "engine": "mysql", "size": "db-s-1vcpu-1gb", "num_nodes": 2, "storage_size_mib": 102_400, "rules": rules }),
    );
}

pub(crate) fn team() -> Result<digitalocean::Team, ProviderError> { Ok(digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()))) }

pub(crate) fn observed_server(failure: Option<&str>, state: Option<State>) -> Observation<Server> {
    let (capacity, sources) = (Some(capacity("large", Some(2), Some(100))), Some([Source::SecurityGroup("sg-1".to_owned())].into()));
    let server = Server { engine: Engine::Postgres.into(), version: None, capacity, state, role: Role::Primary, network: None, sources, endpoints: Vec::new(), .. };
    Observation { failure: failure.map(str::to_owned), ..Observation::new("orders", "orders", None, false, server) }
}

async fn is_refused(internet: &Internet, servers: &dyn Access, requests: &[(&str, Request<'_>)]) -> Outcome {
    for (subject, request) in requests {
        let stated = servers.supports(request).err().and_then(|error| error.refusal());
        let ordered = servers.create(request.clone(), OWNER).await.err().and_then(|error| error.refusal());
        assert!(stated.is_some() && stated == ordered, "{subject} at {}: {stated:?} before the order, {ordered:?} after it", servers.provider());
    }
    assert_eq!(internet.written(), 0, "orders sent to {}", servers.provider());
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

#[test]
fn cloud_sql_retries_restores_without_overwriting_an_existing_server() -> Outcome {
    const BACKUP: &str = "projects/shop/backups/1";
    let shelf = Shelf::google(|objects| {
        objects.publish("instances", &json!({ "state": "RUNNABLE", "instanceType": "CLOUD_SQL_INSTANCE", "databaseVersion": "POSTGRES_18", "region": "europe-west1", "gceZone": "europe-west1-c" }));
        let access = json!({ "authorizedNetworks": [{ "name": "office", "value": "203.0.113.0/24" }, { "value": "192.0.2.0/24" }] });
        let settings = json!({ "tier": "db-custom-2-7680", "availabilityType": "REGIONAL", "dataDiskSizeGb": "100", "ipConfiguration": access });
        objects.stock("instances", "v1/projects/shop/instances/other", &json!({ "name": "other", "settings": settings }));
        objects.stock("backups", &format!("v1/{BACKUP}"), &json!({ "name": BACKUP, "instance": "legacy", "databaseVersion": "POSTGRES_18" }));
    });
    online(shelf, async |internet| {
        let project = &project(Some("europe-west1-b"))?;
        let (servers, order): (&dyn Supplier<Server>, _) = (project, &Order::new("db-custom-2-7680", None));
        let (copy, past) = (&order.restored("legacy", Point::Backup(BACKUP.to_owned())), &order.restored("other", Point::Time("2026-12-24T00:00:00Z".parse()?)));
        keeps_the_contract::<Server, _>(internet, project, async || Ok(order.clone()), Order::request).await?;
        for (restore, is_refused) in [(copy, true), (past, false)] {
            orders_once::<Server, _>(internet, project, async || Ok(restore.clone()), Order::request).await?;
            internet.reset().await?;
            bought(servers, restore.request(), OWNER).await?;
            internet.written();
            let stranger = servers.create(restore.request(), REMOVAL).await;
            assert_eq!((stranger.is_err(), internet.written()), (is_refused, usize::from(!is_refused)), "a stranger orders the same restore: {stranger:?}");
        }
        internet.reset().await?;
        let original = bought(servers, order.request(), OWNER).await?;
        servers.mark(&original, REMOVAL).await?;
        internet.written();
        let admitted = servers.apply(&original, &Change { sources: Some(SourceChange::Replace(&[Source::EVERYONE].into())), .. }, Uuid::new_v4()).await;
        let removed = servers.delete(&original, Uuid::new_v4()).await;
        let denied = [admitted, removed].map(|answer| answer.err().and_then(|error| error.refusal()));
        assert_eq!((denied, internet.written()), ([Some(Refusal::Foreign); 2], 0), "the new owner retains the server and its access rules");
        internet.reset().await?;
        let refused = order.restored("other", Point::Time("2026-12-19T00:00:00Z".parse()?));
        let refusal = servers.create(refused.request(), Uuid::new_v4()).await.err().and_then(|error| error.refusal());
        assert_eq!((refusal.is_some(), internet.written()), (true, 0), "a time before the log of the source: {refusal:?}");
        let sources = [json!([[{ "network": "192.0.2.0/24" }, { "network": "198.51.100.0/24" }], []]), json!([[{ "machine": "7" }], [{ "network": "10.0.0.0/16" }], [{ "network": "2001:db8::/32" }]])];
        resizes_and_replaces_firewall_rules(internet, project, order, "db-custom-4-15360", async || Ok(()), sources).await?;
        retains_a_restorable_backup(internet, project, order, "projects/shop/backups/2").await?;
        let discarded = discards_an_unfinished_copy(internet, project, order).await?;
        assert_eq!(project.backups(&discarded).await?, [], "backups of a copy that was removed");
        Ok(())
    })
}

#[test]
fn digitalocean_keeps_the_contract() -> Outcome {
    online(Shelf::digitalocean(clusters), async |internet| {
        let (team, order) = (&team()?, &Order::new("db-s-1vcpu-1gb", None).admitting([Source::EVERYONE]));
        keeps_the_contract::<Server, _>(internet, team, async || Ok(order.clone()), Order::request).await?;
        let copied = async || Ok(order.restored(&bought::<Server>(team, order.request(), Uuid::new_v4()).await?.identity.id, Point::Backup("2026-12-24T00:00:00Z".to_owned())));
        orders_once::<Server, _>(internet, team, copied, Order::request).await?;
        let admitted = json!([[{ "network": "10.0.0.0/16" }, { "network": "203.0.113.7/32" }, { "machine": "163973392" }, { "tag": "web" }], [{ "network": "0.0.0.0/0" }]]);
        let refused = json!([[], [{ "securityGroup": "sg-1" }], [{ "network": "2001:db8::/32" }], [{ "network": "0.0.0.0/0" }, { "tag": "web" }]]);
        resizes_and_replaces_firewall_rules(internet, team, order, "db-s-2vcpu-4gb", async || Ok(()), [admitted, refused]).await?;
        discards_an_unfinished_copy(internet, team, order).await.map(drop)
    })
}

#[test]
fn azure_keeps_the_contract() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        objects.publish("configurations", &json!({}));
        let place = "subscriptions/prod/resourcegroups/shop/providers/microsoft.dbforpostgresql/flexibleservers/other";
        let properties = json!({ "highAvailability": { "mode": "ZoneRedundant" }, "storage": { "storageSizeGB": 100 } });
        objects.stock("flexibleServers", place, &json!({ "id": format!("/{place}"), "name": "other", "location": "westus", "sku": { "name": "Standard_D2s_v3" }, "properties": properties }));
        for (name, first, last) in [("office", "1.2.3.0", "1.2.3.2"), ("runners", "198.51.100.0", "198.51.100.255")] {
            objects.stock("firewallRules", &format!("{place}/firewallrules/{name}"), &json!({ "name": name, "properties": { "startIpAddress": first, "endIpAddress": last } }));
        }
    });
    online(shelf, async |internet| {
        let subscription = &subscription()?;
        let order = &Order::new("Standard_D2s_v3", Some(Login { user: "deploy".to_owned(), password: SecretString::from("secret") }));
        keeps_the_contract::<Server, _>(internet, subscription, async || Ok(order.clone()), Order::request).await?;
        let copied = async || Ok(order.restored(&bought::<Server>(subscription, order.request(), Uuid::new_v4()).await?.identity.id, Point::Backup("2026-12-24T00:00:00Z".to_owned())));
        orders_once::<Server, _>(internet, subscription, copied, Order::request).await?;
        let admitted = json!([[{ "network": "1.2.3.0/31" }, { "network": "203.0.113.0/24" }], [{ "network": "198.51.100.0/24" }, { "network": "203.0.113.0/24" }], []]);
        let refused = json!([[{ "network": "10.0.0.7/16" }], [{ "tag": "AzureCloud" }], [{ "network": "2001:db8::/32" }], [{ "securityGroup": "sg-1" }]]);
        resizes_and_replaces_firewall_rules(internet, subscription, order, "Standard_D4s_v3", async || Ok(()), [admitted, refused]).await?;
        discards_an_unfinished_copy(internet, subscription, order).await.map(drop)
    })
}

#[test]
fn rds_is_asked_for_a_final_snapshot_wherever_it_can_take_one() -> Outcome {
    let (sent, forms) = channel();
    online(Rds { sent, transfer: None }, async |internet| {
        let servers: &dyn Supplier<Server> = &rds(&internet.address).await;
        let copy = format!("final-{}", REMOVAL.simple());
        for (state, removal) in
            [(CREATING, [None, Some("true"), Some("false")]), (AVAILABLE, [Some(copy.as_str()), None, None]), (REPLICA, [None, Some("true"), None]), (COPY, [None, Some("true"), Some("true")])]
        {
            let identity = Identity { id: state.to_owned(), immutable: format!("db-{state}") };
            servers.remove(&ObjectReference::new::<Server>(identity, Some(OWNER)), REMOVAL).await?;
            let removed = fields(&forms.try_recv()?, ["FinalDBSnapshotIdentifier", "SkipFinalSnapshot", "DeleteAutomatedBackups"]);
            assert_eq!(removed, removal.map(|field| field.map(str::to_owned)), "{state}: the copy, no copy, and whether automated backups go");
        }
        Ok(())
    })
}

#[test]
fn a_change_goes_out_again_when_rds_still_worked_on_another_one() -> Outcome {
    online(BusyRds::default(), async |internet| {
        let servers: &dyn Supplier<Server> = &rds(&internet.address).await;
        let held = ObjectReference::new::<Server>(Identity { id: "orders".to_owned(), immutable: "db-orders".to_owned() }, Some(OWNER));
        let wanted = capacity("db.m7g.large", None, None);
        let server = servers.settle(&held, &Change { capacity: Some(&wanted), .. }, REMOVAL, servers.limits().step).await?;
        assert_eq!((server.observed.capacity.map(|capacity| capacity.size), internet.written()), (Some(wanted.size.clone()), 2));
        Ok(())
    })
}

#[test]
fn a_change_goes_out_again_when_cloud_sql_was_changed_since_it_was_read() -> Outcome {
    let shelf = Shelf::google(|objects| {
        objects.publish("instances", &json!({ "state": "RUNNABLE", "instanceType": "CLOUD_SQL_INSTANCE", "databaseVersion": "POSTGRES_18", "region": "europe-west1" }));
    });
    online(ChangedMeanwhile { shelf, is_known: AtomicBool::new(false) }, async |internet| {
        let servers: &dyn Supplier<Server> = &project(Some("europe-west1-b"))?;
        let server = bought(servers, Order::new("db-custom-2-7680", None).request(), OWNER).await?;
        let (held, wanted) = (servers.record(&server, Some(OWNER)).await?, capacity("db-custom-4-15360", None, None));
        internet.written();
        let changed = servers.settle(&held, &Change { capacity: Some(&wanted), .. }, REMOVAL, servers.limits().step).await?;
        assert_eq!((changed.observed.capacity.map(|capacity| capacity.size), internet.written()), (Some(wanted.size.clone()), 2));
        Ok(())
    })
}

#[test]
fn an_rds_copy_starts_with_the_settings_of_its_source() -> Outcome {
    let (sent, forms) = channel();
    online(Rds { sent, transfer: None }, async |internet| {
        let servers: &dyn Supplier<Server> = &rds(&internet.address).await;
        let order = Order::new("db.m7g.large", None).restored(AVAILABLE, Point::Time("2026-12-24T00:00:00Z".parse()?));
        servers.create(order.request(), OWNER).await?;
        let settings = fields(&forms.try_recv()?, ["SourceDBInstanceIdentifier", "DBParameterGroupName", "EnableIAMDatabaseAuthentication", "StorageType", "Iops"]);
        assert_eq!(settings, ["available", "preloading", "true", "io2", "1000"].map(|field| Some(field.to_owned())));
        Ok(())
    })
}

#[rstest]
#[case::authority_of_the_instance("GOOGLE_MANAGED_INTERNAL_CA", "203.0.113.5", Trust::Server("its certificate".to_owned()))]
#[case::shared_authority("GOOGLE_MANAGED_CAS_CA", "a1.b2.europe-west1.sql.goog", Trust::Authority("its certificate".to_owned()))]
#[case::authority_of_the_customer("CUSTOMER_MANAGED_CAS_CA", "a1.b2.europe-west1.sql.goog", Trust::Authority("its certificate".to_owned()))]
fn cloud_sql_is_reached_by_what_its_certificate_proves(#[case] mode: &str, #[case] host: &str, #[case] trust: Trust) -> Outcome {
    online(Answers(instance_of_a_mode), async |_| {
        let project = &project(None)?;
        let server = (project as &dyn Supplier<Server>).read(Lookup::Id(mode)).await?.ok_or("the instance is missing")?;
        let connection = project.connection(&server, Route::Public, None).await?;
        assert_eq!((connection.endpoint.host.to_string().as_str(), connection.trust), (host, trust));
        Ok(())
    })
}

#[rstest]
#[case::replacement(None, Refusal::Replaced)]
#[case::transferred(Some(REMOVAL), Refusal::Foreign)]
fn rds_keeps_the_mark_when_the_second_read_disagrees(#[case] transfer: Option<Uuid>, #[case] reason: Refusal) -> Outcome {
    let (sent, _) = channel();
    online(Rds { sent, transfer }, async |internet| {
        let servers: &dyn Supplier<Server> = &rds(&internet.address).await;
        let identity = Identity { id: AVAILABLE.to_owned(), immutable: format!("db-{AVAILABLE}") };
        let outcome = servers.release(&ObjectReference::new::<Server>(identity, Some(OWNER))).await;
        assert_eq!(outcome.err().and_then(|error| error.refusal()), Some(reason));
        Ok(())
    })
}

// --- [ORDERS]

#[test]
fn an_order_no_supplier_can_fill_is_refused_before_it_is_sent() -> Outcome {
    let login = Login { user: "deploy".to_owned(), password: SecretString::from("secret") };
    let plain = Order::new("small", None).admitting([Source::EVERYONE]);
    let [public, private] = [true, false].map(|public| Network { id: "vpc-1".to_owned(), dns_zone: None, public });
    let zoned = Network { dns_zone: Some("internal".to_owned()), ..private.clone() };
    let valkey = Origin::Empty { engine: Engine::Valkey, version: None, administrator: None };
    let unversioned = Origin::Empty { engine: Engine::Postgres, version: None, administrator: None };
    let administered = Origin::Empty { engine: Engine::Postgres, version: Some("18"), administrator: Some(&login) };
    let order = plain.request();
    online(Shelf::digitalocean(clusters), async |internet| {
        let requests = [
            ("an administrator", Request { origin: administered, ..order.clone() }),
            ("no sources", Request { sources: None, ..order.clone() }),
            ("nobody", Request { sources: Some(&NOBODY), ..order.clone() }),
            ("compute that stops", Request { capacity: &SUSPENDED, ..order.clone() }),
        ];
        let team = &team()?;
        is_refused(internet, team, &requests).await?;
        Ok((team as &dyn Access).supports(&Request { origin: valkey, ..order.clone() })?)
    })?;
    online(Shelf::google(|_| ()), async |internet| {
        let requests = [
            ("another engine", Request { origin: valkey, ..order.clone() }),
            ("no version", Request { origin: unversioned, ..order.clone() }),
            ("another administrator", Request { origin: administered, ..order.clone() }),
            ("compute that stops", Request { capacity: &SUSPENDED, ..order.clone() }),
        ];
        is_refused(internet, &project(None)?, &requests).await
    })?;
    online(Shelf::azure(|_| ()), async |internet| {
        let requests = [
            ("no administrator", order.clone()),
            ("a public server in a network", Request { origin: administered, network: Some(&public), sources: None, ..order.clone() }),
            ("a firewall in a network", Request { origin: administered, network: Some(&private), ..order.clone() }),
        ];
        is_refused(internet, &subscription()?, &requests).await
    })?;
    let (sent, forms) = channel();
    online(Rds { sent, transfer: None }, async |internet| {
        let requests =
            [("a network", order.clone()), ("nobody", Request { sources: Some(&NOBODY), ..order.clone() }), ("a DNS zone", Request { network: Some(&zoned), sources: None, ..order.clone() })];
        is_refused(internet, &rds(&internet.address).await, &requests).await?;
        assert!(forms.try_recv().is_err(), "an order reached RDS");
        Ok(())
    })
}

// --- [OBSERVATIONS]

#[test]
fn a_survey_distinguishes_project_servers() -> Outcome {
    online(Shelf::digitalocean(clusters), async |_| {
        let (owner, larger, team) = (Uuid::new_v4(), capacity("db-s-2vcpu-4gb", None, None), &team()?);
        let servers: &dyn Supplier<Server> = team;
        let id = bought(servers, Order::new("db-s-1vcpu-1gb", None).admitting([Source::EVERYONE]).request(), owner).await?.identity.id;
        let survey = servers.survey(&Records { requests: [owner].into(), ..Records::default() }, &[Declaration::new(&id, [Change { capacity: Some(&larger), .. }])]).await;
        let found = survey.resources.iter().map(|held| (held.found.observed.engine.clone(), held.holder.clone(), held.declared.clone())).collect::<Vec<_>>();
        let resized = vec![("owner", SyncStatus::Synced), ("capacity", SyncStatus::OutOfSync)];
        assert_eq!(found, [(Engine::Postgres.into(), Holder::Project, resized), (Software::Other("mysql".to_owned()), Holder::Nobody, Vec::new())]);
        Ok(())
    })
}

#[rstest]
#[case::admitted_beside_others("203.0.113.0/24", SourceChange::Admit(&VISITOR), Some("198.51.100.7/32 203.0.113.0/24"))]
#[case::admitted_already("198.51.100.7/32 203.0.113.0/24", SourceChange::Admit(&VISITOR), None)]
#[case::withdrawn_from_others("198.51.100.7/32 203.0.113.0/24", SourceChange::Withdraw(&VISITOR), Some("203.0.113.0/24"))]
#[case::withdrawn_already("203.0.113.0/24", SourceChange::Withdraw(&VISITOR), None)]
fn one_source_changes_beside_those_of_others(#[case] present: &str, #[case] change: SourceChange<'static>, #[case] desired: Option<&str>) -> Outcome {
    let sources = |ranges: &str| ranges.split(' ').map(|range| range.parse().map(Source::Network)).collect::<Result<BTreeSet<_>, _>>();
    let found = observed_server(None, None);
    let server = |sources| Observation { ready: true, observed: Server { sources, ..found.observed.clone() }, ..found.clone() };
    let compare = |server: &Observation<Server>| Server::compare(server, &Change { sources: Some(change), .. }, Provider::Google, Capabilities { .. });
    let differences = compare(&server(Some(sources(present)?))).differences.into_iter().map(|difference| difference.desired).collect::<Vec<_>>();
    let desired = desired.map(sources).transpose()?.map(serde_json::to_value).transpose()?;
    assert_eq!(differences, desired.into_iter().collect::<Vec<_>>());
    assert_eq!(compare(&server(None)).refusal.map(Refusal::kind), Some(ErrorKind::ResourceBusy), "a server whose supplier does not say who reaches it");
    Ok(())
}

#[rstest]
#[case::failed_server_is_repaired(Some("the storage is full"), None, Change { capacity: Some(&LARGER), .. }, Ok(SyncStatus::OutOfSync))]
#[case::failed_server_stays_as_it_is(Some("the storage is full"), None, Change { .. }, Err(ErrorKind::ResourceBusy))]
#[case::busy_server_waits(None, None, Change { capacity: Some(&LARGER), .. }, Ok(SyncStatus::Progressing))]
#[case::deleting_server(None, Some(State::Deleting), Change { capacity: Some(&LARGER), .. }, Err(ErrorKind::ResourceBusy))]
#[case::password_nobody_keeps(None, None, Change { managed_administrator: true, .. }, Err(ErrorKind::Unsupported))]
#[case::nobody_admitted(None, None, Change { sources: Some(SourceChange::Replace(&NOBODY)), .. }, Err(ErrorKind::Unsupported))]
#[case::compute_that_stops(None, None, Change { capacity: Some(&SUSPENDED), .. }, Err(ErrorKind::Unsupported))]
fn a_change_waits_for_a_busy_server_and_is_refused_where_the_supplier_has_none_like_it(
    #[case] failure: Option<&str>,
    #[case] state: Option<State>,
    #[case] change: Change<'static>,
    #[case] expected: Result<SyncStatus, ErrorKind>,
) {
    let capabilities = Capabilities { firewall: Firewall::OpenWithoutSources, .. };
    let status = match Server::compare(&observed_server(failure, state), &change, Provider::Aws, capabilities).status() {
        SyncStatus::Refused(refusal) => Err(refusal.kind()),
        status => Ok(status),
    };
    assert_eq!(status, expected);
}

use core::time::Duration;
use std::sync::mpsc::{Sender, channel};

use async_trait::async_trait;
use itertools::Itertools;
use reqwest::{StatusCode, Url};
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::{
    Declaration, Holder, Identity, Location, Lookup, ObjectReference, Observation, Owner, Provider, ProviderError, Records, Refusal, Resource, Supplier, SyncStatus, aws, azure, digitalocean, google,
};
use zirbana_accounts_tests::{Bytes, Cloud, Objects, Outcome, Reply, Request, Shelf, bought, census, google_key, keeps_the_contract, online, reply, swept};
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::pools::Pool;
use zirbana_managed_databases::servers::{Access, Capabilities, Change, Engine, Login, Point, Role, Server, Software, Source, State};

use crate::scenarios::{Order, REMOVAL, capacity, discards_an_unfinished_copy, resizes_and_replaces_firewall_rules, retains_a_restorable_backup};

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNER: Uuid = Uuid::from_u128(1);

const WITHOUT_FINAL_SNAPSHOT: &[&str] = &["creating", "failed", "incompatible-create", "incompatible-network", "incompatible-restore", "insufficient-capacity", "restore-error", "upgrade-failed"];
const WITH_FINAL_SNAPSHOT: &[&str; 2] = &["available", "storage-full"];
const REPLICA: &str = "replica";
const COPY: &str = "copy";

#[derive(Debug)]
struct Rds {
    removed: Sender<[Option<String>; 3]>,
    transfer: Option<Uuid>,
}

#[async_trait]
impl Cloud for Rds {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let form = str::from_utf8(request.body()).ok().and_then(|form| Url::parse(&format!("http://rds/?{form}")).ok());
        let field = |name: &str| form.as_ref()?.query_pairs().find(|(field, _)| field == name).map(|(_, value)| value.into_owned());
        let action = field("Action").unwrap_or_default();
        let removed = (action == "DeleteDBInstance").then(|| ["FinalDBSnapshotIdentifier", "SkipFinalSnapshot", "DeleteAutomatedBackups"].map(field));
        removed.into_iter().for_each(|removal| drop(self.removed.send(removal)));
        let lookup = field("DBInstanceIdentifier");
        let listed = WITHOUT_FINAL_SNAPSHOT.iter().chain(WITH_FINAL_SNAPSHOT).chain(&[REPLICA, COPY]);
        let instances = listed.filter(|state| lookup.as_deref().is_none_or(|id| id == **state)).format_with("", |state, out| {
            let source = if *state == REPLICA { "orders" } else { "" };
            let expiry = if *state == COPY { "<Tag><Key>expires-at</Key><Value>1798761600</Value></Tag>" } else { "" };
            let (resource, owner) = lookup.as_ref().map_or((*state, OWNER), |_| self.transfer.map_or(("replacement", OWNER), |owner| (*state, owner)));
            out(&format_args!(
                "<DBInstance><DBInstanceIdentifier>{state}</DBInstanceIdentifier><DbiResourceId>db-{resource}</DbiResourceId><DBInstanceArn>arn:{state}</DBInstanceArn>\
                 <Engine>postgres</Engine><DBInstanceStatus>{state}</DBInstanceStatus>\
                 <AvailabilityZone>us-east-1b</AvailabilityZone><ReadReplicaSourceDBInstanceIdentifier>{source}</ReadReplicaSourceDBInstanceIdentifier>\
                 <TagList><Tag><Key>{}</Key><Value>{owner}</Value></Tag>{expiry}</TagList></DBInstance>",
                Owner::KEY
            ))
        });
        reply(StatusCode::OK, format!("<{action}Response><{action}Result><DBInstances>{instances}</DBInstances></{action}Result></{action}Response>"))
    }

    async fn reset(&self) -> Outcome { Ok(()) }
}

async fn rds(endpoint: &str) -> aws::Account {
    let credential = aws::Credential::Key(AccessKey { id: "testing", secret: "testing", session_token: None });
    let config = aws::connect(credential, Some("us-east-1")).await.into_builder().endpoint_url(endpoint).build();
    aws::Account::new(&config, Location { region: Some("us-east-1".to_owned()), zone: Some("us-east-1a".to_owned()) })
}

fn clusters(objects: &mut Objects) {
    const OTHER: &str = "ffffffff-ffff-ffff-ffff-ffffffffffff";
    objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": [] }));
    let rules = json!([{ "type": "ip_addr", "value": "203.0.113.0/24" }, { "type": "ip_addr", "value": "10.0.0.0/16" }]);
    objects.stock(
        "databases",
        &format!("databases/{OTHER}"),
        &json!({ "id": OTHER, "name": "other", "engine": "mysql", "size": "db-s-1vcpu-1gb", "num_nodes": 2, "storage_size_mib": 102_400, "rules": rules }),
    );
}

pub(crate) fn team() -> Result<digitalocean::Team, ProviderError> { Ok(digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()))) }

fn observed_server(failure: Option<&str>, state: Option<State>) -> Observation<Server> {
    let (capacity, sources) = (Some(capacity("large", Some(2), Some(100))), Some([Source::SecurityGroup("sg-1".to_owned())].into()));
    let server = Server { engine: Engine::Postgres.into(), version: None, capacity, state, role: Role::Primary, network: None, sources, endpoints: Vec::new(), .. };
    Observation { failure: failure.map(str::to_owned), ..Observation::new("orders", "orders", None, false, server) }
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
        let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
        let project = &google::Project { client, id: "shop".to_owned(), location: Location { region: None, zone: Some("europe-west1-b".to_owned()) } };
        let (servers, order): (&dyn Supplier<Server>, _) = (project, &Order::new("db-custom-2-7680", None));
        let (copy, past) = (&order.restored("legacy", Point::Backup(BACKUP.to_owned())), &order.restored("other", Point::Time("2026-12-24T00:00:00Z".parse()?)));
        for &(fault, loss) in internet.losses() {
            for (restore, is_refused) in [(copy, true), (past, false)] {
                let restored = async |line: &_| {
                    internet.reset().await?;
                    let owner = Uuid::new_v4();
                    let answer = internet.losing(line, loss, servers.create(restore.request(), owner)).await;
                    let missing = usize::from(servers.read(Lookup::Owner(owner)).await?.is_none());
                    internet.written();
                    servers.create(restore.request(), owner).await?;
                    let stranger = servers.create(restore.request(), Uuid::new_v4()).await;
                    assert_eq!((stranger.is_err(), internet.written()), (is_refused, missing + usize::from(!is_refused)), "{line} {loss}: a restore answered {answer:?}, sent again and by a stranger");
                    Ok(())
                };
                swept(fault, restored).await?;
            }
        }
        keeps_the_contract::<Server, _>(internet, project, async || Ok(order.clone()), Order::request).await?;
        for restore in [copy, past] {
            keeps_the_contract::<Server, _>(internet, project, async || Ok(restore.clone()), Order::request).await?;
        }
        internet.reset().await?;
        let original = bought(servers, order.request(), OWNER).await?;
        servers.mark(&original, REMOVAL).await?;
        internet.written();
        let admitted = servers.apply(&original, &Change { sources: Some(&[Source::EVERYONE].into()), .. }, Uuid::new_v4()).await;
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
fn a_failed_copy_of_a_cloud_sql_server_is_discarded_without_a_backup() -> Outcome {
    let shelf = Shelf::google(|objects| {
        let copy = Owner::name("copy", OWNER);
        let settings = json!({ "tier": "db-custom-2-7680", "dataDiskSizeGb": "100" });
        let failed = json!({ "name": copy, "state": "FAILED", "instanceType": "CLOUD_SQL_INSTANCE", "databaseVersion": "POSTGRES_18", "region": "europe-west1", "settings": settings });
        objects.stock("instances", &format!("v1/projects/shop/instances/{copy}"), &failed);
    });
    online(shelf, async |_| {
        let copy = Owner::name("copy", OWNER);
        let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
        let project = &google::Project { client, id: "shop".to_owned(), location: Location { region: Some("europe-west1".to_owned()), zone: None } };
        let source = ObjectReference { identity: Identity { id: "orders".to_owned(), immutable: "orders".to_owned() }, owner: None, account: None, scope: None };
        let (since, expires_at) = ("2026-12-24T00:00:00Z".parse()?, "2027-01-01T00:00:00Z".parse()?);
        let capacity = capacity("db-custom-2-7680", None, Some(100));
        let order = CopyOrder { source, engine: Engine::Postgres, point: Point::Latest, since, capacity, network: None, sources: None, expires_at };
        order.discard(project, "copy", OWNER, REMOVAL, Duration::from_mins(1)).await?;
        let left = (project as &dyn Supplier<Server>).read(Lookup::Id(&copy)).await?;
        assert_eq!((left, project.backups(&copy).await?), (None, Vec::new()), "the failed copy, and its backups");
        Ok(())
    })
}

#[test]
fn digitalocean_keeps_the_contract() -> Outcome {
    online(Shelf::digitalocean(clusters), async |internet| {
        let (team, order) = (&team()?, &Order::new("db-s-1vcpu-1gb", None));
        keeps_the_contract::<Server, _>(internet, team, async || Ok(order.clone()), Order::request).await?;
        let copied = async || Ok(order.restored(&bought::<Server>(team, order.request(), Uuid::new_v4()).await?.identity.id, Point::Backup("2026-12-24T00:00:00Z".to_owned())));
        keeps_the_contract::<Server, _>(internet, team, copied, Order::request).await?;
        let admitted = json!([[{ "network": "10.0.0.0/16" }, { "network": "203.0.113.7/32" }, { "machine": "163973392" }, { "tag": "web" }], [{ "network": "0.0.0.0/0" }]]);
        let refused = json!([[], [{ "securityGroup": "sg-1" }], [{ "network": "2001:db8::/32" }], [{ "network": "0.0.0.0/0" }, { "tag": "web" }]]);
        resizes_and_replaces_firewall_rules(internet, team, order, "db-s-2vcpu-4gb", async || Ok(()), [admitted, refused]).await?;
        discards_an_unfinished_copy(internet, team, order).await.map(drop)
    })
}

#[test]
fn removal_leaves_a_pool_reassigned_to_another_login_or_mode() -> Outcome {
    let identity = Identity { id: "cluster".to_owned(), immutable: "cluster".to_owned() };
    let server = ObjectReference { identity, owner: Some(OWNER), account: None, scope: None };
    let shelf = Shelf::digitalocean(|objects| {
        for (owner, mode, user) in [(OWNER, "transaction", "ledger"), (REMOVAL, "session", "shop")] {
            let name = Owner::name("pool", owner);
            objects.stock("pools", &format!("databases/cluster/pools/{name}"), &json!({ "name": name, "mode": mode, "db": "orders", "user": user, "size": 4 }));
        }
    });
    online(shelf, async |internet| {
        let pools: &dyn Supplier<Pool> = &team()?;
        for owner in [OWNER, REMOVAL] {
            let outcome = pools.remove(&Pool::record(&server, owner, "shop"), REMOVAL).await;
            assert_eq!((outcome.err().and_then(|error| error.refusal()), internet.written()), (Some(Refusal::Replaced), 0), "{owner}");
        }
        Ok(())
    })
}

#[test]
fn azure_keeps_the_contract() -> Outcome {
    let shelf = Shelf::azure(|objects| {
        let place = "subscriptions/prod/resourcegroups/shop/providers/microsoft.dbforpostgresql/flexibleservers/other";
        let properties = json!({ "highAvailability": { "mode": "ZoneRedundant" }, "storage": { "storageSizeGB": 100 } });
        objects.stock("flexibleServers", place, &json!({ "id": format!("/{place}"), "name": "other", "location": "westus", "sku": { "name": "Standard_D2s_v3" }, "properties": properties }));
        for (name, first, last) in [("office", "1.2.3.0", "1.2.3.2"), ("runners", "198.51.100.0", "198.51.100.255")] {
            objects.stock("firewallRules", &format!("{place}/firewallrules/{name}"), &json!({ "name": name, "properties": { "startIpAddress": first, "endIpAddress": last } }));
        }
    });
    online(shelf, async |internet| {
        let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        let subscription = &azure::Subscription { client, id: "prod".to_owned(), group: Some("shop".to_owned()), location: Location { region: Some("westus".to_owned()), zone: None } };
        let order = &Order::new("Standard_D2s_v3", Some(Login { user: "deploy".to_owned(), password: SecretString::from("secret") }));
        keeps_the_contract::<Server, _>(internet, subscription, async || Ok(order.clone()), Order::request).await?;
        let copied = async || Ok(order.restored(&bought::<Server>(subscription, order.request(), Uuid::new_v4()).await?.identity.id, Point::Backup("2026-12-24T00:00:00Z".to_owned())));
        keeps_the_contract::<Server, _>(internet, subscription, copied, Order::request).await?;
        let admitted = json!([[{ "network": "1.2.3.0/31" }, { "network": "203.0.113.0/24" }], []]);
        let refused = json!([[{ "network": "10.0.0.7/16" }], [{ "tag": "AzureCloud" }], [{ "network": "2001:db8::/32" }], [{ "securityGroup": "sg-1" }]]);
        resizes_and_replaces_firewall_rules(internet, subscription, order, "Standard_D4s_v3", async || Ok(()), [admitted, refused]).await?;
        discards_an_unfinished_copy(internet, subscription, order).await.map(drop)
    })
}

#[test]
fn rds_is_asked_for_a_final_snapshot_wherever_it_can_take_one() -> Outcome {
    let (sent, removals) = channel();
    online(Rds { removed: sent, transfer: None }, async |internet| {
        let servers: &dyn Supplier<Server> = &rds(&internet.address).await;
        let copy = format!("final-{}", REMOVAL.simple());
        for (states, removal) in [
            (WITHOUT_FINAL_SNAPSHOT, [None, Some("true"), Some("false")]),
            (WITH_FINAL_SNAPSHOT, [Some(copy.as_str()), None, None]),
            (&[REPLICA], [None, Some("true"), None]),
            (&[COPY], [None, Some("true"), Some("true")]),
        ] {
            for state in states {
                let identity = Identity { id: (*state).to_owned(), immutable: format!("db-{state}") };
                servers.remove(&ObjectReference { identity, owner: Some(OWNER), account: None, scope: None }, REMOVAL).await?;
                assert_eq!(removals.try_recv()?, removal.map(|field| field.map(str::to_owned)), "{state}: the copy, no copy, and whether automated backups go");
            }
        }
        Ok(())
    })
}

#[rstest]
#[case::replacement(None, Refusal::Replaced)]
#[case::transferred(Some(REMOVAL), Refusal::Foreign)]
fn rds_keeps_the_mark_when_the_second_read_disagrees(#[case] transfer: Option<Uuid>, #[case] reason: Refusal) -> Outcome {
    let (removed, _) = channel();
    online(Rds { removed, transfer }, async |internet| {
        let servers: &dyn Supplier<Server> = &rds(&internet.address).await;
        let &[id, ..] = WITH_FINAL_SNAPSHOT;
        let identity = Identity { id: id.to_owned(), immutable: format!("db-{id}") };
        let outcome = servers.release(&ObjectReference { identity, owner: Some(OWNER), account: None, scope: None }).await;
        assert_eq!(outcome.err().and_then(|error| error.refusal()), Some(reason));
        Ok(())
    })
}

// --- [OBSERVATIONS]

#[test]
fn a_survey_distinguishes_project_servers() -> Outcome {
    online(Shelf::digitalocean(clusters), async |_| {
        let (owner, larger, team) = (Uuid::new_v4(), capacity("db-s-2vcpu-4gb", None, None), &team()?);
        let servers: &dyn Supplier<Server> = team;
        let id = bought(servers, Order::new("db-s-1vcpu-1gb", None).request(), owner).await?.identity.id;
        let survey = servers.survey(&Records { requests: [owner].into(), ..Records::default() }, &[Declaration::new(&id, [Change { capacity: Some(&larger), .. }])]).await;
        let found = survey.resources.iter().map(|held| (held.found.observed.engine.clone(), held.holder.clone(), held.declared.clone())).collect::<Vec<_>>();
        let resized = vec![("owner", SyncStatus::Synced), ("capacity", SyncStatus::OutOfSync)];
        assert_eq!(found, [(Engine::Postgres.into(), Holder::Project, resized), (Software::Other("mysql".to_owned()), Holder::Nobody, Vec::new())]);
        Ok(())
    })
}

#[test]
fn a_team_without_clusters_lists_no_servers() -> Outcome {
    online(Shelf::digitalocean(|_| ()), async |_| {
        assert_eq!(census::<Server>(&team()?).await?, []);
        Ok(())
    })
}

#[rstest]
#[case::failed_server_is_repaired(Some("the storage is full"), None, SyncStatus::OutOfSync)]
#[case::busy_server_waits(None, None, SyncStatus::Refused(Refusal::State("it is not ready for a change")))]
#[case::deleting_server_rejects_changes(None, Some(State::Deleting), SyncStatus::Refused(Refusal::State("it is being deleted")))]
fn a_failed_server_can_resize_while_busy_servers_cannot(#[case] failure: Option<&str>, #[case] state: Option<State>, #[case] expected: SyncStatus) {
    assert_eq!(Server::compare(&observed_server(failure, state), &Change { capacity: Some(&capacity("large", None, Some(200))), .. }, Provider::Aws, Capabilities::default()).status(), expected);
}

#[test]
fn a_deleting_server_needs_no_removal() {
    assert_eq!([None, Some(State::Deleting)].map(|state| Server::removal(&observed_server(None, state))), [SyncStatus::OutOfSync, SyncStatus::Progressing]);
}

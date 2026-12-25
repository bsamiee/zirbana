#![cfg(target_os = "linux")]

use std::sync::mpsc::{Sender, channel};

use async_trait::async_trait;
use itertools::Itertools;
use reqwest::{StatusCode, Url};
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{
    Declaration, Holder, Identity, Location, Lookup, Observation, Owner, Provider, ProviderError, Recorded, Records, Refusal, Resource, Standing, Supplier, aws, azure, digitalocean, google,
};
use zirbana_accounts_tests::{Bytes, Cloud, Objects, Outcome, Reply, Request, Shelf, bought, census, google_key, keeps_the_contract, online, reply, swept};
use zirbana_managed_databases::offers::Catalog;
use zirbana_managed_databases::servers::{self, Change, Engine, Login, Role, Server, Software, Source, State};

use crate::laws::{Order, REMOVAL, capacity, changes_what_is_stated_alone, leaves_one_copy};

// --- [MODULES] -------------------------------------------------------------------------

mod laws;

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNER: Uuid = Uuid::from_u128(1);

const UNABLE: &[&str] = &["creating", "failed", "incompatible-create", "incompatible-network", "incompatible-restore", "insufficient-capacity", "restore-error", "upgrade-failed"];
const ABLE: &[&str] = &["available", "storage-full"];
const REPLICA: &str = "replica";

#[derive(Debug)]
struct Rds(Sender<[Option<String>; 3]>);

#[async_trait]
impl Cloud for Rds {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let form = str::from_utf8(request.body()).ok().and_then(|form| Url::parse(&format!("http://rds/?{form}")).ok());
        let field = |name: &str| form.as_ref()?.query_pairs().find(|(field, _)| field == name).map(|(_, value)| value.into_owned());
        let removed = field("DBInstanceIdentifier").map(|_| ["FinalDBSnapshotIdentifier", "SkipFinalSnapshot", "DeleteAutomatedBackups"].map(field));
        removed.into_iter().for_each(|removal| drop(self.0.send(removal)));
        let action = field("Action").unwrap_or_default();
        let instances = UNABLE.iter().chain(ABLE).chain(&[REPLICA]).format_with("", |state, out| {
            let source = if *state == REPLICA { "orders" } else { "" };
            out(&format_args!(
                "<DBInstance><DBInstanceIdentifier>{state}</DBInstanceIdentifier><DbiResourceId>db-{state}</DbiResourceId><Engine>postgres</Engine><DBInstanceStatus>{state}</DBInstanceStatus>\
                 <AvailabilityZone>us-east-1b</AvailabilityZone><ReadReplicaSourceDBInstanceIdentifier>{source}</ReadReplicaSourceDBInstanceIdentifier>\
                 <TagList><Tag><Key>{}</Key><Value>{OWNER}</Value></Tag></TagList></DBInstance>",
                Owner::KEY
            ))
        });
        reply(StatusCode::OK, format!("<{action}Response><{action}Result><DBInstances>{instances}</DBInstances></{action}Result></{action}Response>"))
    }

    async fn reset(&self) -> Outcome { Ok(()) }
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

fn team() -> Result<digitalocean::Team, ProviderError> { Ok(digitalocean::Team::new(digitalocean::Client::connect("token")?, Some("fra1".to_owned()))) }

fn held(failure: Option<&str>, state: Option<State>) -> Observation<Server> {
    let (capacity, sources) = (Some(capacity("large", Some(2), Some(100))), Some([Source::SecurityGroup("sg-1".to_owned())].into()));
    let server = Server { engine: Engine::Postgres.into(), version: None, capacity, state, role: Role::Primary, zone: None, network: None, sources, endpoints: Vec::new(), connection_name: None };
    Observation { failure: failure.map(str::to_owned), ..Observation::new("orders", "orders", None, false, server) }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

#[test]
fn cloud_sql_keeps_the_contract_and_never_restores_over_a_server_that_stands() -> Outcome {
    const BACKUP: &str = "projects/shop/backups/1";
    let shelf = Shelf::google(|objects| {
        objects.publish("instances", &json!({ "state": "RUNNABLE", "instanceType": "CLOUD_SQL_INSTANCE", "databaseVersion": "POSTGRES_18", "region": "europe-west1", "gceZone": "europe-west1-c" }));
        let access = json!({ "authorizedNetworks": [{ "name": "office", "value": "203.0.113.0/24" }, { "value": "10.0.0.0/16" }] });
        let settings = json!({ "tier": "db-custom-2-7680", "availabilityType": "REGIONAL", "dataDiskSizeGb": "100", "ipConfiguration": access });
        objects.stock("instances", "v1/projects/shop/instances/other", &json!({ "name": "other", "settings": settings }));
        objects.stock("backups", &format!("v1/{BACKUP}"), &json!({ "name": BACKUP, "instance": "legacy", "databaseVersion": "POSTGRES_18" }));
    });
    online(shelf, async |internet| {
        let client = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
        let project = &google::Project { client, id: "shop".to_owned(), location: Location { region: None, zone: Some("europe-west1-b".to_owned()) } };
        let (servers, order): (&dyn Supplier<Server>, _) = (project, &Order::new("db-custom-2-7680", None));
        let copy = &order.copy("legacy", BACKUP);
        for &(fault, loss) in internet.losses() {
            let restored = async |line: &_| {
                internet.reset().await?;
                let owner = Uuid::new_v4();
                let answer = internet.losing(line, loss, servers.create(copy.request(), owner)).await;
                let stands = servers.read(Lookup::Owner(owner)).await?.is_some();
                internet.written();
                servers.create(copy.request(), owner).await?;
                let stranger = servers.create(copy.request(), Uuid::new_v4()).await;
                assert_eq!((stranger.is_err(), internet.written()), (true, usize::from(!stands)), "{line} {loss}: a restore answered {answer:?}, sent again and by a stranger");
                Ok(())
            };
            swept(fault, restored).await?;
        }
        keeps_the_contract::<Server, _>(internet, project, async || Ok(order.clone()), Order::request).await?;
        keeps_the_contract::<Server, _>(internet, project, async || Ok(copy.clone()), Order::request).await?;
        let sources = [json!([[{ "network": "10.0.0.0/16" }, { "network": "198.51.100.0/24" }], []]), json!([[{ "machine": "7" }]])];
        changes_what_is_stated_alone(internet, project, order, "db-custom-4-15360", async || Ok(()), sources).await?;
        leaves_one_copy(internet, project, order, "projects/shop/backups/2").await
    })
}

#[test]
fn digitalocean_keeps_the_contract() -> Outcome {
    online(Shelf::digitalocean(clusters), async |internet| {
        let (team, order) = (&team()?, &Order::new("db-s-1vcpu-1gb", None));
        keeps_the_contract::<Server, _>(internet, team, async || Ok(order.clone()), Order::request).await?;
        let copied = async || Ok(order.copy(&bought::<Server>(team, order.request(), Uuid::new_v4()).await?.identity.id, "2026-12-24T00:00:00Z"));
        keeps_the_contract::<Server, _>(internet, team, copied, Order::request).await?;
        let admitted = json!([[{ "network": "10.0.0.0/16" }, { "network": "203.0.113.7/32" }, { "machine": "163973392" }, { "tag": "web" }], [{ "network": "0.0.0.0/0" }]]);
        let refused = json!([[], [{ "securityGroup": "sg-1" }]]);
        changes_what_is_stated_alone(internet, team, order, "db-s-2vcpu-4gb", async || Ok(()), [admitted, refused]).await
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
        let copied = async || Ok(order.copy(&bought::<Server>(subscription, order.request(), Uuid::new_v4()).await?.identity.id, "2026-12-24T00:00:00Z"));
        keeps_the_contract::<Server, _>(internet, subscription, copied, Order::request).await?;
        let admitted = json!([[{ "network": "1.2.3.0/31" }, { "network": "203.0.113.0/24" }], []]);
        let refused = json!([[{ "network": "10.0.0.7/16" }], [{ "tag": "AzureCloud" }], [{ "network": "2001:db8::/32" }], [{ "securityGroup": "sg-1" }]]);
        changes_what_is_stated_alone(internet, subscription, order, "Standard_D4s_v3", async || Ok(()), [admitted, refused]).await
    })
}

#[test]
fn rds_is_asked_for_a_final_snapshot_wherever_it_can_take_one() -> Outcome {
    let (sent, removals) = channel();
    online(Rds(sent), async |internet| {
        let credential = aws::Credential::Key { id: "testing", secret: "testing", session_token: None };
        let config = aws::connect(credential, Some("us-east-1")).await.into_builder().endpoint_url(&internet.address).build();
        let servers: &dyn Supplier<Server> = &aws::Account::new(&config, Location { region: Some("us-east-1".to_owned()), zone: Some("us-east-1a".to_owned()) });
        let copy = format!("final-{}", REMOVAL.simple());
        for (states, removal) in [(UNABLE, [None, Some("true"), Some("false")]), (ABLE, [Some(copy.as_str()), None, None]), (&[REPLICA], [None, Some("true"), None])] {
            for state in states {
                let identity = Identity { id: (*state).to_owned(), immutable: format!("db-{state}") };
                servers.remove(&Recorded { identity, owner: Some(OWNER), account: None }, REMOVAL).await?;
                assert_eq!(removals.try_recv()?, removal.map(|field| field.map(str::to_owned)), "{state}: the copy, no copy, and whether automated backups go");
            }
        }
        Ok(())
    })
}

// --- [OBSERVED]

#[test]
fn a_survey_tells_the_servers_of_a_project_from_every_other() -> Outcome {
    online(Shelf::digitalocean(clusters), async |_| {
        let (owner, larger, team) = (Uuid::new_v4(), capacity("db-s-2vcpu-4gb", None, None), &team()?);
        let servers: &dyn Supplier<Server> = team;
        let id = bought(servers, Order::new("db-s-1vcpu-1gb", None).request(), owner).await?.identity.id;
        let survey = servers.survey(&Records { requests: [owner].into(), ..Records::default() }, &[Declaration { id: &id, changes: vec![Change::Resize(&larger)] }]).await;
        let found = survey.resources.iter().map(|held| (held.found.observed.engine.clone(), held.holder.clone(), held.declared.clone())).collect::<Vec<_>>();
        let resized = vec![("owner", Standing::Settled), ("capacity", Standing::Differs)];
        assert_eq!(found, [(Engine::Postgres.into(), Holder::Project, resized), (Software::Other("mysql".to_owned()), Holder::Nobody, Vec::new())]);
        let observed = serde_json::to_value(&survey.resources.first().ok_or("nothing was surveyed")?.found.observed)?;
        assert!(Server::MANAGED.iter().all(|field| observed.get(field).is_some()), "{observed}");
        Ok(())
    })
}

#[test]
fn a_cluster_runs_the_engine_it_was_ordered_with() -> Outcome {
    online(Shelf::digitalocean(clusters), async |_| {
        let (team, order) = (&team()?, &Order::new("db-s-1vcpu-1gb", None));
        for &engine in Catalog::engines(team) {
            let name = &engine.to_string();
            let found = bought::<Server>(team, servers::Request { name, engine, ..order.request() }, Uuid::new_v4()).await?;
            assert_eq!(found.observed.engine, Software::Known(engine));
        }
        Ok(())
    })
}

#[test]
fn a_cluster_that_comes_to_nothing_says_why_and_one_at_work_does_not() -> Outcome {
    const ENDED: &[&str] = &["decommissioned", "poweroff", "unhealthy"];
    const AT_WORK: &[&str] = &["creating", "forking", "migrating", "online", "resizing"];
    let stocked = |objects: &mut Objects| {
        for status in ENDED.iter().chain(AT_WORK) {
            objects.stock("databases", &format!("databases/{status}"), &json!({ "id": status, "name": status, "engine": "pg", "region": "fra1", "status": status, "rules": [] }));
        }
    };
    online(Shelf::digitalocean(stocked), async |_| {
        let found = census::<Server>(&team()?).await?;
        let told = |is_failed: bool| found.iter().filter(|held| held.failure.is_some() == is_failed).filter_map(|held| held.name.as_deref()).sorted().collect::<Vec<_>>();
        assert_eq!((told(true), told(false)), (ENDED.to_vec(), AT_WORK.to_vec()));
        assert_eq!(found.iter().filter(|held| held.ready).filter_map(|held| held.name.as_deref()).collect::<Vec<_>>(), ["online"]);
        Ok(())
    })
}

#[test]
fn a_team_without_clusters_lists_none() -> Outcome {
    online(Shelf::digitalocean(|_| ()), async |_| {
        assert_eq!(census::<Server>(&team()?).await?, []);
        Ok(())
    })
}

#[rstest]
#[case::failed_server_is_repaired(Some("the storage is full"), None, Standing::Differs)]
#[case::busy_server_waits(None, None, Standing::Refused(Refusal::State("it is not ready for a change")))]
#[case::server_on_its_way_out(None, Some(State::Deleting), Standing::Refused(Refusal::State("it is being deleted")))]
fn a_change_reaches_a_failed_server_and_no_busy_one(#[case] failure: Option<&str>, #[case] state: Option<State>, #[case] expected: Standing) {
    assert_eq!(Server::compare(&held(failure, state), &Change::Resize(&capacity("large", None, Some(200))), Provider::Aws), expected);
}

#[test]
fn a_repeated_removal_sends_nothing() {
    assert_eq!([None, Some(State::Deleting)].map(|state| Server::removal(&held(None, state))), [Standing::Differs, Standing::Underway]);
}

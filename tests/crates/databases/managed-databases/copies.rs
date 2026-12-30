use core::sync::atomic::{AtomicUsize, Ordering};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use reqwest::StatusCode;
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, ObjectReference, Observation, Owner, Supplier};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, bought, online, reply};
use zirbana_managed_databases::copies::{Copied, CopyOrder, Cutoff};
use zirbana_managed_databases::servers::{Access, Administrator, Billing, CopyMethod, Copying, Login, Point, Role, Server, Source, Trust};

use crate::scenarios::{Order, REMOVAL, capacity};
use crate::servers::{OWNER, observed_server, project, subscription, team};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOUR: NonZero<u64> = NonZero::new(3_600).unwrap();

#[derive(Debug)]
struct FlexibleServers {
    shelf: Shelf,
    parameters: Mutex<BTreeMap<(String, String), (String, bool)>>,
    restarts: Arc<AtomicUsize>,
}

#[async_trait]
impl Cloud for FlexibleServers {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        const PRELOADED: &str = "shared_preload_libraries";
        let path = request.uri().path().to_ascii_lowercase();
        let parts = path.split('/').collect::<Vec<_>>();
        match (request.method().as_str(), parts.as_slice()) {
            ("GET", [.., server, "configurations"]) => {
                let defaults =
                    [("max_connections", json!({ "value": "859", "source": "system-default" })), ("server_version", json!({ "value": "18.7", "source": "user-override", "isReadOnly": true }))];
                let parameters = self.parameters.lock();
                let changed = parameters.iter().filter(|((holder, _), _)| holder == server);
                let changed = changed.map(|((_, name), (value, pending))| (name.as_str(), json!({ "value": value, "source": "user-override", "isConfigPendingRestart": pending })));
                reply(
                    StatusCode::OK,
                    json!({ "value": defaults.into_iter().chain(changed).map(|(name, properties)| json!({ "name": name, "properties": properties })).collect::<Vec<_>>() }).to_string(),
                )
            }
            ("PUT", [.., server, "configurations", name]) => {
                let body = serde_path_to_error::deserialize::<_, serde_json::Value>(&mut serde_json::Deserializer::from_slice(request.body())).unwrap_or_default();
                let value = body.pointer("/properties/value").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
                self.parameters.lock().insert(((*server).to_owned(), (*name).to_owned()), (value, *name == PRELOADED));
                reply(StatusCode::OK, "{}")
            }
            ("POST", [.., server, "restart"]) => {
                self.restarts.fetch_add(1, Ordering::Relaxed);
                self.parameters.lock().iter_mut().filter(|((holder, _), _)| holder == server).for_each(|(_, (_, pending))| *pending = false);
                reply(StatusCode::OK, "{}")
            }
            _ => self.shelf.answer(request).await,
        }
    }

    async fn reset(&self) -> Outcome {
        self.parameters.lock().clear();
        self.shelf.reset().await
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDERS]

#[test]
fn a_copy_ends_with_an_administrator_of_its_own() -> Outcome {
    const SOURCE: &str = "ffffffff-ffff-ffff-ffff-ffffffffffff";
    let shelf = Shelf::digitalocean(|objects| {
        objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": [], "connection": { "database": "defaultdb" } }));
        objects.stock("databases", &format!("databases/{SOURCE}"), &json!({ "id": SOURCE, "name": "orders", "engine": "advanced_pg" }));
    });
    online(shelf, async |internet| {
        let (team, owner) = (&team()?, Uuid::new_v4());
        let servers: &dyn Supplier<Server> = team;
        let source = servers.read(Lookup::Id(SOURCE)).await?.ok_or("the source is missing")?;
        let source = servers.record(&source, None).await?;
        let (expires_at, sources) = ("2127-01-01T00:00:00Z".parse()?, BTreeSet::from([Source::Network("203.0.113.9/32".parse()?)]));
        let present = CopyOrder::prepare(team, &source, Point::Latest).await?;
        assert!(present.clone().temporary(team, "2026-01-01T00:00:00Z".parse()?).is_err_and(|error| error.refusal().is_some()), "a copy that would end before it is made");
        let order = CopyOrder { sources: Some(sources.clone()), ..present.temporary(team, expires_at)? };
        let copy = servers.record(&bought(servers, order.request("copy"), owner).await?, Some(owner)).await?;
        let complete = async || order.complete(team, &copy, None, owner, Duration::from_hours(1)).await;
        let Copied { server, administrator: Administrator { connection, login, database }, .. } = complete().await?;
        assert_eq!((server.observed.expires_at, server.observed.sources), (Some(expires_at), Some(sources)));
        assert_eq!((login.user.as_str(), database.as_str(), connection.trust), ("doadmin", "defaultdb", Trust::PublicRoots));
        internet.written();
        complete().await?;
        assert_eq!(internet.written(), 1, "writes of a copy that is completed again, which only renews its administrator");
        Ok(())
    })
}

#[test]
fn a_copy_starts_from_data_its_source_still_has() -> Outcome {
    const SOURCE: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";
    let shelf = Shelf::digitalocean(|objects| {
        let connection = json!({ "host": "db.example.com", "port": 25_060, "user": "doadmin", "password": "secret", "database": "defaultdb" });
        objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": [], "connection": connection }));
        objects.stock("databases", &format!("databases/{SOURCE}"), &json!({ "id": SOURCE, "name": "orders", "created_at": "2026-01-01T00:00:00Z" }));
        objects.stock("backups", &format!("databases/{SOURCE}/backups/1"), &json!({ "created_at": "2026-12-28T03:00:00Z", "size_gigabytes": 0.5 }));
    });
    online(shelf, async |_| {
        let team = &team()?;
        let servers: &dyn Supplier<Server> = team;
        let source = servers.record(&servers.read(Lookup::Id(SOURCE)).await?.ok_or("the source is missing")?, None).await?;
        let (now, backup) = (Timestamp::now(), "2026-12-28T03:00:00Z");
        for (point, is_there) in [
            (Point::Time(now - SignedDuration::from_hours(24)), true),
            (Point::Time(now - SignedDuration::from_hours(8 * 24)), false),
            (Point::Time(now + SignedDuration::from_hours(1)), false),
            (Point::Backup(backup.to_owned()), true),
            (Point::Backup("2026-12-27T03:00:00Z".to_owned()), false),
        ] {
            let prepared = CopyOrder::prepare(team, &source, point.clone()).await;
            assert_eq!(prepared.map(|order| order.point).map_err(|error| error.refusal().is_some()), is_there.then_some(point).ok_or(true));
        }
        let taken = backup.parse::<Timestamp>()?;
        let order = CopyOrder::prepare(team, &source, Point::Backup(backup.to_owned())).await?;
        let copy = servers.record(&bought(servers, order.request("copy"), OWNER).await?, Some(OWNER)).await?;
        let Copied { cutoff, .. } = order.complete(team, &copy, None, OWNER, Duration::from_hours(1)).await?;
        assert_eq!(cutoff, Cutoff { earliest: taken, latest: taken }, "time of the data in a restored backup");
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
        let project = &project(None)?;
        let source = ObjectReference::new::<Server>(Identity { id: "orders".to_owned(), immutable: "orders".to_owned() }, None);
        let (since, expires_at) = ("2026-12-24T00:00:00Z".parse()?, Some("2127-01-01T00:00:00Z".parse()?));
        let (copying, capacity) = (Copying { method: CopyMethod::Clone, billing: Billing { .. }, .. }, capacity("db-custom-2-7680", None, Some(100)));
        let order = CopyOrder { source, point: Point::Latest, since, copying, capacity, network: None, sources: None, parameters: BTreeMap::new(), expires_at };
        order.discard(project, "copy", OWNER, REMOVAL, Duration::from_hours(1)).await?;
        let left = (project as &dyn Supplier<Server>).read(Lookup::Id(&copy)).await?;
        assert_eq!((left, project.backups(&copy).await?), (None, Vec::new()), "the failed copy, and its backups");
        Ok(())
    })
}

#[test]
fn an_azure_copy_gets_the_parameters_its_restore_leaves_out() -> Outcome {
    let shelf = Shelf::azure(|objects| objects.publish("flexibleServers", &json!({ "location": "westus", "properties": { "administratorLogin": "deploy" } })));
    let restarts = Arc::<AtomicUsize>::default();
    let cloud = FlexibleServers { shelf, parameters: Mutex::default(), restarts: Arc::clone(&restarts) };
    online(cloud, async |_| {
        let subscription = &subscription()?;
        let servers: &dyn Supplier<Server> = subscription;
        let password = SecretString::from("secret");
        let order = Order::new("Standard_D2s_v3", Some(Login { user: "deploy".to_owned(), password: password.clone() }));
        let original = bought(servers, order.request(), OWNER).await?;
        let parameters = BTreeMap::from([("azure.extensions", "VECTOR"), ("shared_preload_libraries", "pg_cron")].map(|(name, value)| (name.to_owned(), value.to_owned())));
        subscription.configure(&original, &parameters, OWNER, Duration::from_hours(1)).await?;
        assert_eq!(restarts.swap(0, Ordering::Relaxed), 1, "restarts of the source");
        let source = servers.record(&original, Some(OWNER)).await?;
        let order = CopyOrder::prepare(subscription, &source, Point::Latest).await?.temporary(subscription, "2127-01-01T00:00:00Z".parse()?)?;
        let copy = servers.record(&bought(servers, order.request("copy"), REMOVAL).await?, Some(REMOVAL)).await?;
        for restarted in [1, 0] {
            let Copied { server, .. } = order.complete(subscription, &copy, Some(&password), REMOVAL, Duration::from_hours(1)).await?;
            assert_eq!((subscription.parameters(&server).await?, restarts.swap(0, Ordering::Relaxed)), (parameters.clone(), restarted), "parameters of the copy, and its restarts");
        }
        Ok(())
    })
}

// --- [TERMS]

#[rstest]
#[case::present_data(None, Point::Latest, Some(CopyMethod::Clone))]
#[case::present_data_in_its_own_zone(Some("europe-west1-c"), Point::Latest, Some(CopyMethod::Clone))]
#[case::present_data_in_another_zone(Some("europe-west1-b"), Point::Latest, Some(CopyMethod::Restore))]
#[case::earlier_time(None, Point::Time(Timestamp::UNIX_EPOCH), Some(CopyMethod::Restore))]
#[case::replica(None, Point::Latest, None)]
fn cloud_sql_says_how_it_copies(#[case] zone: Option<&str>, #[case] point: Point, #[case] want: Option<CopyMethod>) -> Outcome {
    online(Shelf::google(|_| ()), async |_| {
        let project = project(zone)?;
        let source = observed_server(None, None);
        let role = if want.is_some() { Role::Primary } else { Role::Replica };
        let source = Observation { observed: Server { role, zone: Some("europe-west1-c".to_owned()), ..source.observed }, ..source };
        assert_eq!(project.copying(&source, &point).map(|copying| copying.method).map_err(|error| error.refusal().is_some()), want.ok_or(true));
        Ok(())
    })
}

#[rstest]
#[case::rds_restore_to_a_time(Billing { includes_creation: true, minimum_seconds: 600, .. }, [1_200, 60], 1_260)]
#[case::rds_restore_of_a_snapshot(Billing { minimum_seconds: 600, .. }, [1_200, 60], 600)]
#[case::digitalocean_after_one_minute(Billing { includes_creation: true, increment_seconds: HOUR, .. }, [0, 60], 3_600)]
#[case::digitalocean_in_its_second_hour(Billing { includes_creation: true, increment_seconds: HOUR, .. }, [900, 2_760], 7_200)]
#[case::cloud_sql(Billing { .. }, [300, 90], 90)]
fn a_copy_is_billed_by_the_rules_of_its_supplier(#[case] billing: Billing, #[case] times: [u64; 2], #[case] want: u64) {
    let [creation, service] = times.map(Duration::from_secs);
    assert_eq!(billing.billed(creation, service), Duration::from_secs(want));
}

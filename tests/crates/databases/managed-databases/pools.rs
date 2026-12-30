use core::num::NonZero;
use std::{collections::BTreeMap, sync::nonpoison::Mutex};

use async_trait::async_trait;
use reqwest::StatusCode;
use rstest::rstest;
use serde::Deserialize;
use serde_json::json;
use url::Host;
use uuid::Uuid;
use zirbana_accounts::{Identity, Location, ObjectReference, Observation, Refusal, Supplier};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, online, reply};
use zirbana_managed_databases::pools::{self, Allotment, Pool, Pooler, Pooling, Tenant};
use zirbana_managed_databases::servers::{Endpoint, Engine, Role, Route, Server};

use crate::servers::team;

// --- [FIXTURES] ------------------------------------------------------------------------

const CLUSTER: &str = "cluster";
const CONNECTIONS: u64 = 20;
const PORT: NonZero<u16> = NonZero::new(5432).unwrap();

#[derive(Debug, Deserialize)]
struct StoredPool {
    #[serde(default)]
    name: String,
    mode: String,
    db: String,
    user: String,
    size: u64,
}

#[derive(Debug, Default)]
struct Cluster(Mutex<BTreeMap<String, StoredPool>>);

impl Cluster {
    fn holding(pools: impl IntoIterator<Item = StoredPool>) -> Self { Self(Mutex::new(pools.into_iter().map(|pool| (pool.name.clone(), pool)).collect())) }

    fn place(&self, body: &[u8], name: Option<&str>) -> Reply {
        let pool = match serde_path_to_error::deserialize::<_, StoredPool>(&mut serde_json::Deserializer::from_slice(body)) {
            Ok(stated) => StoredPool { name: name.map_or(stated.name, str::to_owned), ..stated },
            Err(error) => return reply(StatusCode::BAD_REQUEST, json!({ "id": "bad_request", "message": error.to_string() }).to_string()),
        };
        let mut pools = self.0.lock();
        let others = pools.values().filter(|other| other.name != pool.name).map(|other| other.size).sum::<u64>();
        if others + pool.size > CONNECTIONS {
            return reply(StatusCode::UNPROCESSABLE_ENTITY, json!({ "id": "unprocessable_entity", "message": "The pools exceed the connections of the cluster" }).to_string());
        }
        pools.insert(pool.name.clone(), pool);
        reply(StatusCode::NO_CONTENT, "")
    }
}

#[async_trait]
impl Cloud for Cluster {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let described = |StoredPool { name, mode, db, user, size }: &StoredPool| {
            let connection = json!({ "host": "pools.example.com", "port": 25061, "database": name });
            json!({ "name": name, "mode": mode, "db": db, "user": user, "size": size, "connection": connection })
        };
        let path = request.uri().path().trim_start_matches("/v2/").split('/').collect::<Vec<_>>();
        match (request.method().as_str(), path.as_slice()) {
            ("GET", ["databases", CLUSTER, "pools"]) => reply(StatusCode::OK, json!({ "pools": self.0.lock().values().map(described).collect::<Vec<_>>() }).to_string()),
            ("GET", ["databases", CLUSTER, "pools", name]) => match self.0.lock().get(*name) {
                Some(pool) => reply(StatusCode::OK, json!({ "pool": described(pool) }).to_string()),
                None => reply(StatusCode::NOT_FOUND, "{}"),
            },
            ("POST", ["databases", CLUSTER, "pools"]) => self.place(request.body(), None),
            ("PUT", ["databases", CLUSTER, "pools", name]) => self.place(request.body(), Some(name)),
            ("DELETE", ["databases", CLUSTER, "pools", name]) if self.0.lock().remove(*name).is_some() => reply(StatusCode::NO_CONTENT, ""),
            _ => reply(StatusCode::NOT_FOUND, "{}"),
        }
    }
}

fn cluster() -> (ObjectReference, Observation<Server>) {
    let identity = Identity { id: CLUSTER.to_owned(), immutable: CLUSTER.to_owned() };
    let server = Server { engine: Engine::Postgres.into(), version: None, capacity: None, state: None, role: Role::Primary, network: None, sources: None, endpoints: Vec::new(), .. };
    let location = Location { region: Some("fra1".to_owned()), zone: None };
    (ObjectReference::new::<Server>(identity, None), Observation { location, ..Observation::new(CLUSTER, CLUSTER, None, true, server) })
}

fn stocked(user: &str, holder: &str, mode: &str, size: u64) -> StoredPool {
    let id = Pool::of_user(&cluster().0, user).identity.id;
    StoredPool { name: id.trim_start_matches("cluster/").to_owned(), mode: mode.to_owned(), db: "orders".to_owned(), user: holder.to_owned(), size }
}

fn connections(count: u32) -> NonZero<u32> { NonZero::new(count).unwrap_or(NonZero::<u32>::MIN) }

async fn sizes(pools: &dyn Pooling) -> Outcome<BTreeMap<String, u32>> {
    let listed = pools.pools().ok_or("the team has pools")?.pools_of(CLUSTER).await?;
    Ok(listed.into_iter().filter_map(|pool| Some((pool.observed.user?, pool.observed.size.get()))).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_change_of_a_pool_names_its_server_and_nothing_that_moves_there() -> Outcome {
    let (_, server) = cluster();
    let restarting = Observation { ready: false, ..server.clone() };
    let written = [&server, &restarting]
        .map(|server| serde_json::to_value(pools::Change { target: pools::Request { server, database: "orders", user: "shop", size: connections(20) }, previous_database: None }));
    let want = json!({ "target": { "server": CLUSTER, "database": "orders", "user": "shop", "size": 20 }, "previousDatabase": null });
    assert_eq!(written.into_iter().collect::<Result<Vec<_>, _>>()?, vec![want; 2]);
    Ok(())
}

#[test]
fn a_login_shares_the_pool_of_the_one_it_replaces_until_that_one_leaves() -> Outcome {
    online(Cluster::default(), async |_| {
        let (team, (reference, server)) = (&team()?, cluster());
        let pooler = (team as &dyn Pooling).pooler(&reference, &server, Route::Public);
        let whole = Tenant { database: "orders", previous_database: None, user: "shop", former_user: None, size: connections(20) };
        pooler.serve(&whole).await?;
        for _ in 0..2 {
            let pooled = pooler.serve(&Tenant { user: "shop_next", former_user: Some("shop"), ..whole }).await?.ok_or("the login has no pool")?;
            assert_eq!((pooled.endpoint.host.to_string(), pooled.endpoint.port.get()), ("pools.example.com".to_owned(), 25_061));
            assert_eq!(sizes(team).await?, BTreeMap::from([("shop".to_owned(), 10), ("shop_next".to_owned(), 10)]), "connections while both logins work");
        }
        let failures = pooler.close(["shop"]).await;
        assert!(failures.is_empty(), "{failures:?}");
        let resized = ["shop_next", "absent"].map(|user| Allotment { users: vec![user], size: connections(20) });
        pooler.resize(&resized, 40).await?;
        assert_eq!(sizes(team).await?, BTreeMap::from([("shop_next".to_owned(), 20)]), "connections once the former login has left");
        Ok(())
    })
}

#[test]
fn logins_divide_what_the_pools_of_others_leave() -> Outcome {
    online(Cluster::holding([stocked("ledger", "ledger", "transaction", 4), stocked("shop", "shop", "transaction", 16)]), async |_| {
        let (team, (reference, server)) = (&team()?, cluster());
        let pooler = (team as &dyn Pooling).pooler(&reference, &server, Route::Public);
        let asked = ["shop", "blog"].map(|user| Allotment { users: vec![user], size: connections(20) });
        assert_eq!(pooler.divide(&asked, CONNECTIONS).await?, Some(vec![connections(8), connections(8)]));
        assert_eq!(sizes(team).await?, BTreeMap::from([("ledger".to_owned(), 4), ("shop".to_owned(), 8)]), "pools before any grows");
        assert_eq!(pooler.divide(&asked, 4).await?, None, "logins beside a pool that holds every connection");
        Ok(())
    })
}

#[test]
fn pools_grow_into_what_another_one_left_and_give_way_to_one_that_grows() -> Outcome {
    let pools = [("shop", 8), ("shop_next", 8), ("lent", 4)].map(|(user, size)| stocked(user, user, "transaction", size));
    online(Cluster::holding(pools), async |_| {
        let (team, (reference, server)) = (&team()?, cluster());
        let pooler = (team as &dyn Pooling).pooler(&reference, &server, Route::Public);
        for (own, lent) in [(8, 12), (17, 3)] {
            let asked = [Allotment { users: vec!["lent"], size: connections(lent) }, Allotment { users: vec!["shop", "shop_next", "gone"], size: connections(own) }];
            pooler.resize(&asked, 20).await?;
            let expected = [("shop", own.div_ceil(2)), ("shop_next", own / 2), ("lent", lent)].map(|(user, size)| (user.to_owned(), size));
            assert_eq!(sizes(team).await?, BTreeMap::from(expected), "{own} connections for two logins of one app beside {lent}");
        }
        Ok(())
    })
}

#[test]
fn a_server_with_a_pooled_host_needs_no_pool_of_its_own() -> Outcome {
    let endpoint = Endpoint { host: Host::parse("ep-1-pooler.example.com")?, port: PORT, role: Role::Primary, private: None, pooled: true, .. };
    online(Cluster::default(), async |internet| {
        let tenant = Tenant { database: "orders", previous_database: None, user: "shop", former_user: Some("former"), size: connections(5) };
        let pooled = Pooler::Endpoint(&endpoint).serve(&tenant).await?.ok_or("the login has no pool")?;
        assert_eq!((pooled.endpoint, pooled.database.as_str(), internet.written()), (endpoint.clone(), "orders", 0));
        assert_eq!(Pooler::Absent.serve(&tenant).await?, None, "a server without a pooler");
        Ok(())
    })
}

#[rstest]
#[case::another_login("ledger", "transaction")]
#[case::another_mode("shop", "session")]
fn removal_leaves_a_pool_reassigned_to_another_login_or_mode(#[case] holder: &str, #[case] mode: &str) -> Outcome {
    online(Cluster::holding([stocked("shop", holder, mode, 4)]), async |internet| {
        let pools: &dyn Supplier<Pool> = &team()?;
        let outcome = pools.remove(&Pool::of_user(&cluster().0, "shop"), Uuid::from_u128(7)).await;
        assert_eq!((outcome.err().and_then(|error| error.refusal()), internet.written()), (Some(Refusal::Replaced), 0));
        Ok(())
    })
}

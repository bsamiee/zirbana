use core::num::NonZero;
use std::collections::BTreeMap;

use reqwest::Method;
use rstest::rstest;
use serde_json::json;
use zirbana_accounts::{Lookup, Observation, Provider, Refusal, Supplier};
use zirbana_accounts_tests::{Internet, Outcome, accounts, census, keeps_the_contract};
use zirbana_managed_databases::ServerClient;
use zirbana_managed_databases::pools::{self, Allotment, Pool, Pooler};
use zirbana_managed_databases::servers::{Route, Server};

use crate::scenarios::{CLUSTER, opened, supplied};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn listed(client: &ServerClient) -> Outcome<Vec<Observation<Pool>>> { Ok(census(&*client.service.pools(&client.server).ok_or("the supplier has no pools")?).await?) }
async fn sizes(client: &ServerClient) -> Outcome<BTreeMap<String, u32>> { Ok(listed(client).await?.into_iter().filter_map(|pool| Some((pool.observed.user?, pool.observed.size.get()))).collect()) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn connections(count: u32) -> NonZero<u32> { NonZero::new(count).unwrap_or(NonZero::<u32>::MIN) }
fn allotted<'input>(users: &[&'input str], size: u32) -> Allotment<'input> { Allotment { users: users.to_vec(), size: connections(size) } }
fn sized<const COUNT: usize>(pools: [(&str, u32); COUNT]) -> BTreeMap<String, u32> { pools.map(|(user, size)| (user.to_owned(), size)).into() }

fn with_pools(pools: &[(&str, u32)], run: impl AsyncFnOnce(&Internet, &ServerClient, Pooler<'_>) -> Outcome) -> Outcome {
    supplied(Provider::Digitalocean, async |internet, service| {
        let servers: &dyn Supplier<Server> = &*service;
        let client = opened(&service, &servers.read(Lookup::Id(CLUSTER)).await?.ok_or("the cluster is missing")?, None).await?;
        let pooler = client.pooler(Route::Public);
        for &(user, size) in pools {
            pooler.serve(user, "orders", &allotted(&[user], size)).await?;
        }
        run(internet, &client, pooler).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_pool_keeps_the_contract() -> Outcome {
    with_pools(&[], async |internet, client, _| {
        let pools = client.service.pools(&client.server).ok_or("the supplier has no pools")?;
        keeps_the_contract::<Pool, _>(internet, &*pools, async || Ok(connections(4)), |size| pools::Request { user: "shop", database: "orders", size: *size }).await
    })
}

#[test]
fn a_pool_follows_its_login_to_another_database() -> Outcome {
    with_pools(&[("shop", 4)], async |_, client, pooler| {
        pooler.serve("shop", "sales", &allotted(&["shop"], 4)).await?;
        assert_eq!(listed(client).await?.iter().map(|pool| pool.observed.database.as_str()).collect::<Vec<_>>(), ["sales"]);
        Ok(())
    })
}

#[test]
fn a_login_shares_the_pool_of_the_one_it_replaces_until_that_one_leaves() -> Outcome {
    with_pools(&[("shop", 20)], async |_, client, pooler| {
        for _ in 0..2 {
            let pooled = pooler.serve("shop_next", "orders", &allotted(&["shop", "shop_next"], 20)).await?.ok_or("the login has no pool")?;
            assert_eq!((pooled.endpoint.host.to_string(), pooled.endpoint.port.get()), ("db.example.com".to_owned(), 25_061));
            assert_eq!(sizes(client).await?, sized([("shop", 10), ("shop_next", 10)]), "connections while both logins work");
        }
        let failures = pooler.close(["shop"]).await;
        assert!(failures.is_empty(), "{failures:?}");
        pooler.resize(&[allotted(&["shop_next"], 20), allotted(&["absent"], 20)], 40).await?;
        assert_eq!(sizes(client).await?, sized([("shop_next", 20)]), "connections once the former login has left");
        Ok(())
    })
}

#[test]
fn logins_divide_what_the_pools_of_others_leave() -> Outcome {
    with_pools(&[("ledger", 4), ("shop", 16)], async |_, client, pooler| {
        let allotments = [allotted(&["shop"], 20), allotted(&["blog"], 20)];
        assert_eq!(pooler.divide(&allotments, 20).await?, Some(vec![connections(8); 2]));
        assert_eq!(sizes(client).await?, sized([("ledger", 4), ("shop", 8)]), "pools before any grows");
        assert_eq!(pooler.divide(&allotments, 4).await?, None, "logins beside a pool that holds every connection");
        Ok(())
    })
}

#[test]
fn pools_grow_into_what_another_one_left_and_give_way_to_one_that_grows() -> Outcome {
    with_pools(&[("shop", 8), ("shop_next", 8), ("lent", 4)], async |_, client, pooler| {
        for (own, lent, want) in [(8, 12, [("shop", 4), ("shop_next", 4), ("lent", 12)]), (17, 3, [("shop", 9), ("shop_next", 8), ("lent", 3)])] {
            pooler.resize(&[allotted(&["lent"], lent), allotted(&["shop", "shop_next", "gone"], own)], 20).await?;
            assert_eq!(sizes(client).await?, sized(want), "{own} connections for two logins of one app beside {lent}");
        }
        Ok(())
    })
}

#[rstest]
#[case::another_login("ledger", "transaction")]
#[case::another_mode("shop", "session")]
fn a_pool_that_somebody_gave_to_another_login_or_mode_outlives_its_own(#[case] user: &str, #[case] mode: &str) -> Outcome {
    with_pools(&[("shop", 4)], async |_, client, pooler| {
        let pools = listed(client).await?;
        let name = pools.first().and_then(|pool| pool.name.as_deref()).ok_or("the pool is missing")?;
        let given = json!({ "mode": mode, "db": "orders", "user": user, "size": 4 });
        accounts::digitalocean(None)?.client.submit(Method::PUT, ["databases", CLUSTER, "pools", name], Some(&given)).await?;
        let served = pooler.serve("shop", "orders", &allotted(&["shop"], 8)).await.map_err(|error| error.refusal());
        let closed = pooler.close(["shop"]).await.into_iter().map(|(_, error)| error.refusal()).collect::<Vec<_>>();
        assert_eq!((served, closed), (Err(Some(Refusal::Replaced)), vec![Some(Refusal::Replaced)]), "the answers to its former owner");
        assert_eq!(sizes(client).await?, sized([(user, 4)]), "the pool that is left");
        Ok(())
    })
}

use core::num::NonZero;
use std::collections::BTreeMap;

use reqwest::Method;
use rstest::rstest;
use serde_json::json;
use zirbana_accounts::{Condition, Intent, Lookup, ObjectReference, Observation, Provider, Refusal, Supplier};
use zirbana_accounts_tests::{Internet, Outcome, accounts, keeps_the_contract};
use zirbana_managed_databases::ServerClient;
use zirbana_managed_databases::pools::{self, Allotment, Pool, Pooler};
use zirbana_managed_databases::servers::{Route, Server};

use crate::scenarios::{CLUSTER, OWNER, opened, supplied};
use crate::servers::observed_server;

// --- [FIXTURES] ------------------------------------------------------------------------

fn connections(count: u32) -> NonZero<u32> { NonZero::new(count).unwrap_or(NonZero::<u32>::MIN) }

const fn asked<'input>(server: &'input Observation<Server>, user: &'input str, size: NonZero<u32>) -> pools::Request<'input> { pools::Request { server, database: "orders", user, size, .. } }

fn allotted<'input>(users: &[&'input str], size: u32) -> Allotment<'input> { Allotment { users: users.to_vec(), size: connections(size) } }

fn sized<const COUNT: usize>(pools: [(&str, u32); COUNT]) -> BTreeMap<String, u32> { pools.map(|(user, size)| (user.to_owned(), size)).into() }

async fn sizes(client: &ServerClient) -> Outcome<BTreeMap<String, u32>> {
    let listed = client.service.pools_of(CLUSTER).await?;
    Ok(listed.into_iter().filter_map(|pool| Some((pool.observed.user?, pool.observed.size.get()))).collect())
}

fn with_pools(pools: &[(&str, u32)], run: impl AsyncFnOnce(&Internet, &ServerClient, Pooler<'_>) -> Outcome) -> Outcome {
    supplied(Provider::Digitalocean, async |internet, service| {
        let servers: &dyn Supplier<Server> = &*service;
        let client = opened(&service, &servers.read(Lookup::Id(CLUSTER)).await?.ok_or("the cluster is missing")?, None).await?;
        let pooler = client.pooler(Route::Public);
        for &(user, size) in pools {
            pooler.serve(asked(&client.server, user, connections(size)), None).await?;
        }
        run(internet, &client, pooler).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_pool_keeps_the_contract() -> Outcome {
    with_pools(&[], async |internet, client, _| {
        let pools = client.service.pools().ok_or("the supplier has no pools")?;
        keeps_the_contract::<Pool, _>(internet, pools, async || Ok(client.server.clone()), |server| asked(server, "shop", connections(4))).await
    })
}

#[test]
fn a_change_of_a_pool_is_the_same_while_its_server_restarts() -> Outcome {
    let server = observed_server(Condition::Ready);
    let restarting = Observation { condition: Condition::Pending, ..server.clone() };
    let object = &Pool::of_user(&ObjectReference::new::<Server>(server.identity.clone(), None), "shop");
    let order = |server, size| Intent::<Pool>::Change { object, change: &asked(server, "shop", connections(size)), forced: None }.order(OWNER);
    let first = order(&server, 20)?;
    assert_eq!([order(&restarting, 20)?.has_same_ask(&first), order(&server, 10)?.has_same_ask(&first)], [true, false], "the same size while the server restarts, and another size");
    Ok(())
}

#[test]
fn a_login_shares_the_pool_of_the_one_it_replaces_until_that_one_leaves() -> Outcome {
    with_pools(&[("shop", 20)], async |_, client, pooler| {
        for _ in 0..2 {
            let pooled = pooler.serve(asked(&client.server, "shop_next", connections(20)), Some("shop")).await?.ok_or("the login has no pool")?;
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
        let pools = client.service.pools_of(CLUSTER).await?;
        let name = pools.first().and_then(|pool| pool.name.as_deref()).ok_or("the pool is missing")?;
        let given = json!({ "mode": mode, "db": "orders", "user": user, "size": 4 });
        accounts::digitalocean(None)?.client.submit(Method::PUT, ["databases", CLUSTER, "pools", name], Some(&given)).await?;
        let refusals = pooler.close(["shop"]).await.into_iter().map(|(_, error)| error.refusal()).collect::<Vec<_>>();
        assert_eq!((refusals, client.service.pools_of(CLUSTER).await?.len()), (vec![Some(Refusal::Replaced)], 1), "the answer to its former owner, and the pools left");
        Ok(())
    })
}

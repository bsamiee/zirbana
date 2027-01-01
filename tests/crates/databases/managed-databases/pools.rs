use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeMap;

use reqwest::Method;
use rstest::rstest;
use serde_json::json;
use zirbana_accounts::{Provider, Refusal};
use zirbana_accounts_tests::{Internet, Outcome, accounts, census, keeps_the_contract};
use zirbana_managed_databases::ServerClient;
use zirbana_managed_databases::pools::{self, Allotment, Pool};
use zirbana_managed_databases::servers::Route;

use crate::suppliers::{CLUSTER, stocked, supplied};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn listed(client: &ServerClient) -> Outcome<Vec<Pool>> {
    let pools = client.service.pools(&client.server).ok_or("the supplier has no pools")?;
    Ok(census(&*pools).await?.into_iter().map(|pool| pool.observed).collect())
}

async fn sizes(client: &ServerClient) -> Outcome<BTreeMap<String, u32>> { Ok(listed(client).await?.into_iter().filter_map(|pool| Some((pool.user?, pool.size.get()))).collect()) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn connections(count: u32) -> NonZero<u32> { NonZero::new(count).unwrap_or(NonZero::<u32>::MIN) }
fn allotted<'input>(user: &'input str, others: &[&'input str], size: u32) -> Allotment<'input> { Allotment { user, others: others.to_vec(), size: connections(size) } }
fn sized<const COUNT: usize>(pools: [(&str, u32); COUNT]) -> BTreeMap<String, u32> { pools.map(|(user, size)| (user.to_owned(), size)).into() }

fn with_pools(pools: &[(&str, u32)], run: impl AsyncFnOnce(&Internet, &ServerClient) -> Outcome) -> Outcome {
    supplied(Provider::Digitalocean, async |internet, service, _| {
        let client = stocked(service).await?;
        let allotments = pools.iter().map(|&(user, size)| allotted(user, &[], size)).collect::<Vec<_>>();
        let divided = client.divide_pools(Route::Public, &allotments, &[], 20).await?;
        for (user, _) in pools {
            divided.serve(user, "orders").await?;
        }
        run(internet, &client).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_pool_keeps_the_contract() -> Outcome {
    with_pools(&[], async |internet, client| {
        let pools = client.service.pools(&client.server).ok_or("the supplier has no pools")?;
        keeps_the_contract::<Pool, _>(internet, &*pools, async || Ok(connections(4)), |size| pools::Request { user: "shop", database: "orders", size: *size }).await
    })
}

#[test]
fn a_login_shares_the_pool_of_the_one_it_replaces_and_leads_to_another_database_afterwards() -> Outcome {
    with_pools(&[("shop", 20)], async |_, client| {
        let allotments = [allotted("shop_next", &["shop"], 20)];
        let divided = client.divide_pools(Route::Public, &allotments, &[], 20).await?;
        let pooled = divided.serve("shop_next", "orders").await?.ok_or("the login has no pool")?;
        assert_eq!((pooled.endpoint.host.to_string(), pooled.endpoint.port.get()), ("db.example.com".to_owned(), 25_061));
        assert_eq!(sizes(client).await?, sized([("shop", 10), ("shop_next", 10)]), "connections while both logins work");
        let failures = client.close_pools(["shop"]).await;
        assert!(failures.is_empty(), "{failures:?}");
        client.divide_pools(Route::Public, &allotments, &[], 20).await?.serve("shop_next", "sales").await?;
        let left = listed(client).await?.into_iter().map(|Pool { user, database, size, .. }| (user, database, size)).collect::<Vec<_>>();
        assert_eq!(left, [(Some("shop_next".to_owned()), "sales".to_owned(), connections(20))], "the pool once the former login has left");
        Ok(())
    })
}

#[test]
fn logins_divide_what_the_pools_of_others_leave() -> Outcome {
    with_pools(&[("ledger", 4), ("shop", 16)], async |_, client| {
        let allotments = [allotted("shop", &[], 20), allotted("blog", &[], 20)];
        let divided = client.divide_pools(Route::Public, &allotments, &[], 20).await?;
        assert_eq!(sizes(client).await?, sized([("ledger", 4), ("shop", 8)]), "pools before the next one is made");
        divided.serve("blog", "orders").await?;
        let crowded = client.divide_pools(Route::Public, &allotments, &[], 4).await?;
        assert_matches!(crowded.serve("blog", "orders").await.map_err(|error| error.refusal()), Err(Some(pools::EXHAUSTED)), "logins beside a pool that holds every connection");
        assert_eq!(sizes(client).await?, sized([("blog", 8), ("ledger", 4), ("shop", 8)]), "pools that nobody divided again");
        Ok(())
    })
}

#[test]
fn pools_grow_into_what_another_one_left_and_give_way_to_one_that_grows() -> Outcome {
    with_pools(&[("shop", 8), ("shop_next", 8), ("lent", 4)], async |_, client| {
        for (own, lent, want) in [(8, 12, [("shop", 4), ("shop_next", 4), ("lent", 12)]), (17, 3, [("shop", 9), ("shop_next", 8), ("lent", 3)])] {
            client.divide_pools(Route::Public, &[allotted("lent", &[], lent), allotted("shop_next", &["shop", "gone"], own)], &[], 20).await?;
            assert_eq!(sizes(client).await?, sized(want), "{own} connections for two logins of one app beside {lent}");
        }
        client.divide_pools(Route::Public, &[allotted("shop_next", &["shop"], 20)], &["lent"], 20).await?;
        assert_eq!(sizes(client).await?, sized([("shop", 9), ("shop_next", 8), ("lent", 2)]), "pools beside one that leaves");
        Ok(())
    })
}

#[rstest]
#[case::another_login("ledger", "transaction")]
#[case::another_mode("shop", "session")]
fn a_pool_that_somebody_gave_to_another_login_or_mode_outlives_its_own(#[case] user: &str, #[case] mode: &str) -> Outcome {
    with_pools(&[], async |_, client| {
        let divided = client.divide_pools(Route::Public, &[allotted("shop", &[], 4)], &[], 20).await?;
        let name = divided.serve("shop", "orders").await?.ok_or("the login has no pool")?.database;
        let given = json!({ "mode": mode, "db": "orders", "user": user, "size": 4 });
        accounts::digitalocean(None)?.client.submit(Method::PUT, ["databases", CLUSTER, "pools", &name], Some(&given)).await?;
        let divided = client.divide_pools(Route::Public, &[allotted("shop", &[], 8)], &[], 20).await?;
        let served = divided.serve("shop", "orders").await.map_err(|error| error.refusal());
        let closed = client.close_pools(["shop"]).await.into_iter().map(|(_, error)| error.refusal()).collect::<Vec<_>>();
        assert_eq!((served, closed), (Err(Some(Refusal::Replaced)), vec![Some(Refusal::Replaced)]), "the answers to its former owner");
        assert_eq!(sizes(client).await?, sized([(user, 4)]), "the pool that is left");
        Ok(())
    })
}

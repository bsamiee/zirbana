#![cfg(target_os = "linux")]

use core::iter;
use std::collections::BTreeMap;

use futures::future::join;
use proptest::collection::btree_map;
use proptest::option;
use proptest::prelude::Strategy;
use proptest::sample::select;
use proptest::test_runner::{TestCaseError, TestRunner};
use reqwest::Method;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Lookup, ProviderError, Recorded, Refusal};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, bought, connected, converges, keeps_the_contract, online};
use zirbana_edge::Tunnel;
use zirbana_edge::cloudflare::{CacheRule, CacheRules, Tunnels};

// --- [FIXTURES] ------------------------------------------------------------------------

const ACCOUNT: &str = "00000000000000000000000000000004";
const HOSTS: [&str; 6] = ["shop.example.com", "api.example.com", "v1.api.example.com", "*.example.com", "*.api.example.com", "*.v1.api.example.com"];

async fn nothing() -> Outcome { Ok(()) }

fn shelf() -> Shelf { Shelf::cloudflare(|objects| objects.stock("cfd_tunnel", &format!("accounts/{ACCOUNT}/cfd_tunnel/other"), &json!({ "id": "other" }))) }

fn origins() -> impl Strategy<Value = u16> + Clone { 8000_u16..8006 }

fn origin(port: u16) -> String { format!("http://10.0.0.7:{port}") }

fn changed(routes: impl IntoIterator<Item = (&'static str, Option<u16>)>) -> Result<BTreeMap<String, Option<Url>>, url::ParseError> {
    routes.into_iter().map(|(host, port)| Ok((host.to_owned(), port.map(|port| origin(port).parse()).transpose()?))).collect()
}

fn first_match(ingress: &[Value], host: &str) -> Option<String> {
    let matches = |rule: &&Value| rule["path"].is_null() && rule["hostname"].as_str().is_none_or(|name| name.strip_prefix('*').map_or(name == host, |suffix| host.ends_with(suffix)));
    ingress.iter().find(matches).and_then(|rule| rule["service"].as_str()).map(str::to_owned)
}

fn narrowest(routes: &BTreeMap<&str, u16>, host: &str) -> Option<String> {
    let covering = routes.iter().filter(|(name, _)| name.strip_prefix('*').map_or(**name == host, |suffix| host.ends_with(suffix)));
    covering.max_by_key(|(name, _)| (!name.starts_with('*'), name.len())).map(|(_, port)| origin(*port))
}

async fn is_routed(internet: &Internet, held: BTreeMap<&'static str, u16>, change: BTreeMap<&'static str, Option<u16>>) -> Outcome {
    internet.reset().await?;
    let client = Client::connect("token")?;
    let tunnels = Tunnels::new(client.clone(), Uuid::from_u128(4));
    let recorded = Recorded { identity: bought::<Tunnel>(&*tunnels, (), Uuid::from_u128(7)).await?.identity, owner: Some(Uuid::from_u128(7)) };
    let at = |method| client.request(method, ["accounts", ACCOUNT, "cfd_tunnel", &recorded.identity.id, "configurations"]);
    let rule = |host: &str, port: u16| json!({ "hostname": host, "service": origin(port), "originRequest": { "connectTimeout": 10 } });
    let scoped = json!({ "hostname": "shop.example.com", "path": "^/files", "service": "http://10.0.0.9" });
    let mut routes = held.iter().map(|(host, port)| (*host, *port)).collect::<Vec<_>>();
    routes.sort_by_key(|(host, _)| (host.starts_with('*'), usize::MAX - host.len()));
    let ingress = iter::once(scoped.clone()).chain(routes.iter().map(|(host, port)| rule(host, *port))).chain([json!({ "service": "http_status:503" })]).collect::<Vec<_>>();
    if !held.is_empty() {
        client.write::<Value>(at(Method::PUT)?.json(&json!({ "config": { "ingress": ingress, "warp-routing": { "enabled": true } } }))).await?;
    }

    tunnels.change(&recorded, &changed(change.clone())?, Uuid::from_u128(8)).await?;
    let written = client.read::<Value>(at(Method::GET)?).await?;
    let after = written.pointer("/config/ingress").and_then(Value::as_array).cloned().unwrap_or_default();
    let stated = change.iter().filter_map(|(host, port)| Some((*host, (*port)?)));
    let wanted = held.iter().filter(|(host, _)| !change.contains_key(*host)).map(|(host, port)| (*host, *port)).chain(stated).collect::<BTreeMap<_, _>>();
    for host in ["shop.example.com", "api.example.com", "new.example.com", "v1.api.example.com", "v2.api.example.com", "a.v1.api.example.com", "example.org"] {
        let rest = (!after.is_empty()).then(|| if held.is_empty() { "http_status:404" } else { "http_status:503" }.to_owned());
        assert_eq!(first_match(&after, host), narrowest(&wanted, host).or(rest), "{host} in {after:?}");
    }
    assert!(held.is_empty() || after.contains(&scoped) && written.pointer("/config/warp-routing/enabled") == Some(&json!(true)), "what the change does not name stays: {written}");
    let mut kept = after.iter().filter(|route| route["hostname"].as_str().is_some_and(|host| held.contains_key(host) && wanted.contains_key(host)) && route["path"].is_null());
    assert!(kept.all(|route| route.pointer("/originRequest/connectTimeout") == Some(&json!(10))), "a route keeps its options: {after:?}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TUNNELS]

#[test]
fn a_tunnel_keeps_the_contract() -> Outcome {
    online(shelf(), async |internet| {
        let tunnels = Tunnels::new(Client::connect("token")?, Uuid::from_u128(4));
        keeps_the_contract::<Tunnel, _>(internet, &tunnels, nothing, |()| ()).await?;
        let opened = async || {
            let (owner, first) = (Uuid::new_v4(), changed([("shop.example.com", Some(8000)), ("old.example.com", Some(8001))])?);
            let held = Recorded { identity: bought::<Tunnel>(&*tunnels, (), owner).await?.identity, owner: Some(owner) };
            tunnels.change(&held, &first, Uuid::new_v4()).await?;
            Ok(held)
        };
        let second = changed([("api.example.com", Some(8002)), ("old.example.com", None)])?;
        let left = async |held: &Recorded| Ok(tunnels.require(held).await?.observed.routes);
        converges(internet, opened, async |held| Ok(tunnels.change(held, &second, Uuid::new_v4()).await.map(drop)?), left).await
    })
}

#[test]
fn every_hostname_reaches_its_narrowest_route_after_a_change() -> Outcome {
    let drawn = (btree_map(select(&HOSTS[..]), origins(), 0..6), btree_map(select(&HOSTS[..]), option::of(origins()), 1..4));
    connected(shelf(), |internet, runtime| {
        let routed = |(held, change)| runtime.block_on(async { is_routed(internet, held, change).await.map_err(|error| TestCaseError::fail(error.to_string())) });
        Ok(TestRunner::default().run(&drawn, routed)?)
    })
}

#[test]
fn a_route_lost_to_another_writer_is_reported() -> Outcome {
    online(shelf(), async |_| {
        let tunnels = Tunnels::new(Client::connect("token")?, Uuid::from_u128(4));
        let owner = Uuid::new_v4();
        let held = Recorded { identity: bought::<Tunnel>(&*tunnels, (), owner).await?.identity, owner: Some(owner) };
        let (shop, api) = (changed([("shop.example.com", Some(8000))])?, changed([("api.example.com", Some(8001))])?);
        let (first, second) = join(tunnels.change(&held, &shop, Uuid::new_v4()), tunnels.change(&held, &api, Uuid::new_v4())).await;
        let routes = tunnels.require(&held).await?.observed.routes.unwrap_or_default();
        let told = [&first, &second].into_iter().filter_map(|answer| answer.as_ref().err()).collect::<Vec<_>>();
        assert_eq!((routes.len(), told.len()), (1, 1), "both wrote at once, {routes:?} stayed and {told:?} was told");
        assert!(told.into_iter().all(|error| !error.rejected()), "its own route was written");
        Ok(())
    })
}

// --- [CACHE_RULES]

#[test]
fn a_cache_rule_keeps_the_contract() -> Outcome {
    let shelf = Shelf::cloudflare(|objects| {
        let rule = json!({ "id": "other", "ref": "other", "expression": "http.host eq \"www.example.com\"", "action": "set_cache_settings", "action_parameters": { "cache": false }, "enabled": true });
        objects.stock("rulesets", "zones/shop/rulesets/held", &json!({ "id": "held", "rules": [rule] }));
    });
    online(shelf, async |internet| {
        let (client, owner) = (Client::connect("token")?, Uuid::new_v4());
        let rules = CacheRules::new(client.clone(), "shop".to_owned());
        keeps_the_contract::<CacheRule, _>(internet, &*rules, nothing, |()| "api.example.com").await?;
        let edited = async || {
            let id = bought::<CacheRule>(&*rules, "api.example.com", owner).await?.identity.id;
            let path = ["zones", "shop", "rulesets"].into_iter().chain(id.split('/').next()).chain(["rules"]).chain(id.split('/').nth(1));
            let by_hand = json!({ "ref": "api.example.com", "description": format!("owning-request={owner}"), "expression": "http.host eq \"api.example.com\"", "action": "set_cache_settings", "enabled": false });
            client.write::<Value>(client.request(Method::PATCH, path)?.json(&by_hand)).await?;
            Ok(id)
        };
        let kept = async |id: &String| Ok(rules.read(Lookup::Id(id)).await?.map(|found| (found.observed, found.owner)));
        converges(internet, edited, async |_| Ok(rules.respect_origin("api.example.com", owner).await.map(drop)?), kept).await?;
        internet.written();
        let refused = [rules.respect_origin("www.example.com", owner).await.map(drop), rules.withdraw("www.example.com", owner).await];
        let refused = refused.map(|answer| answer.err().and_then(|error: ProviderError| error.refusal()));
        assert_eq!((refused, internet.written()), ([Some(Refusal::Foreign); 2], 0), "a rule nobody recorded belongs to someone else");
        Ok(())
    })
}

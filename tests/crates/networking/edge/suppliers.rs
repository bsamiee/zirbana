#![cfg(target_os = "linux")]

use core::iter;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::future::join;
use http::{Method, StatusCode};
use proptest::collection::btree_map;
use proptest::option;
use proptest::prelude::Strategy;
use proptest::sample::select;
use proptest::test_runner::{TestCaseError, TestRunner};
use rstest::rstest;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{ProviderError, Recorded, Refusal};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Outcome, Reply, Request, Shelf, bought, connected, converges, keeps_the_contract, online, reply};
use zirbana_edge::Tunnel;
use zirbana_edge::cloudflare::{CacheRules, Tunnels};

// --- [FIXTURES] ------------------------------------------------------------------------

const ACCOUNT: &str = "00000000000000000000000000000004";
const HOSTS: [&str; 6] = ["shop.example.com", "api.example.com", "v1.api.example.com", "*.example.com", "*.api.example.com", "*.v1.api.example.com"];

#[derive(Debug, Clone, Copy)]
enum Look {
    Nobody,
    Current,
    OneBehind,
    Unread,
    Deleted,
    Replaced,
}

#[derive(Debug)]
struct Connectors {
    shelf: Shelf,
    seen: AtomicUsize,
    looks: &'static [Look],
}

#[async_trait]
impl Cloud for Connectors {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let asked = request.uri().path().strip_suffix("/connections").filter(|_| request.method() == Method::GET).map(str::to_owned);
        let Some(tunnel) = asked else { return self.shelf.answer(request).await };
        let sent = async |method: Method, path: &str, body: Value| self.shelf.answer(Request::builder().method(method).uri(path).body(Bytes::from(body.to_string())).unwrap_or_default()).await;
        let configurations = format!("{tunnel}/configurations");
        let held = sent(Method::GET, &configurations, Value::Null).await;
        let held = str::from_utf8(held.body()).ok().and_then(|text| text.parse::<Value>().ok()).unwrap_or_default();
        let version = held.pointer("/result/version").and_then(Value::as_i64).unwrap_or_default();
        let replica = |id: &str, runs: i64, connections: Value| json!({ "id": id, "config_version": runs, "conns": connections });
        let connectors = match self.looks.get(self.seen.fetch_add(1, Ordering::Relaxed)).or(self.looks.last()) {
            Some(Look::Current) => json!([replica("new", version, json!([{}])), replica("gone", version - 1, Value::Null)]),
            Some(Look::OneBehind) => json!([replica("new", version, json!([{}])), replica("old", version - 1, json!([{}]))]),
            Some(Look::Unread) => return reply(StatusCode::NOT_IMPLEMENTED, ""),
            Some(Look::Replaced) => {
                sent(Method::PUT, &configurations, json!({ "config": { "ingress": [{ "service": "http_status:404" }] } })).await;
                json!([replica("new", version + 1, json!([{}]))])
            }
            Some(Look::Deleted) => {
                sent(Method::DELETE, &tunnel, Value::Null).await;
                json!([])
            }
            Some(Look::Nobody) | None => json!([]),
        };
        reply(StatusCode::OK, json!({ "success": true, "result": connectors }).to_string())
    }

    async fn reset(&self) -> Outcome {
        self.seen.store(0, Ordering::Relaxed);
        self.shelf.reset().await
    }
}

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
    let recorded = Recorded { identity: bought::<Tunnel>(&*tunnels, (), Uuid::from_u128(7)).await?.identity, owner: Some(Uuid::from_u128(7)), account: None };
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
            let held = Recorded { identity: bought::<Tunnel>(&*tunnels, (), owner).await?.identity, owner: Some(owner), account: None };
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
fn routes_changed_at_the_same_moment_all_stay() -> Outcome {
    online(shelf(), async |_| {
        let tunnels = Tunnels::new(Client::connect("token")?, Uuid::from_u128(4));
        let owner = Uuid::new_v4();
        let held = Recorded { identity: bought::<Tunnel>(&*tunnels, (), owner).await?.identity, owner: Some(owner), account: None };
        let (shop, api) = (changed([("shop.example.com", Some(8000))])?, changed([("api.example.com", Some(8001))])?);
        let (first, second) = join(tunnels.change(&held, &shop, Uuid::new_v4()), tunnels.change(&held, &api, Uuid::new_v4())).await;
        drop((first?, second?));
        let routes = tunnels.require(&held).await?.observed.routes.unwrap_or_default();
        assert_eq!(routes.into_keys().collect::<Vec<_>>(), ["api.example.com", "shop.example.com"]);
        Ok(())
    })
}

#[rstest]
#[case::every_connector_runs_it(&[Look::Nobody, Look::OneBehind, Look::Current], None)]
#[case::a_look_fails_between(&[Look::OneBehind, Look::Unread, Look::Current], None)]
#[case::another_writer_replaced_it(&[Look::Replaced, Look::Current], None)]
#[case::deleted_meanwhile(&[Look::OneBehind, Look::Deleted, Look::Current], Some(Refusal::Absent))]
#[case::one_never_follows(&[Look::OneBehind], Some(Refusal::State("the connector does not run its current routes")))]
fn a_hostname_is_served_once_every_connector_runs_its_route(#[case] looks: &'static [Look], #[case] refused: Option<Refusal>) -> Outcome {
    online(Connectors { shelf: shelf(), seen: AtomicUsize::new(0), looks }, async |_| {
        let (tunnels, owner) = (Tunnels::new(Client::connect("token")?, Uuid::from_u128(4)), Uuid::new_v4());
        let held = Recorded { identity: bought::<Tunnel>(&*tunnels, (), owner).await?.identity, owner: Some(owner), account: None };
        let routes = changed([("shop.example.com", Some(8000))])?;
        let served = tunnels.serve(&held, &routes, Duration::from_mins(1), async |_| Ok::<_, ProviderError>(())).await;
        assert_eq!(served.as_ref().err().and_then(ProviderError::refusal), refused, "{looks:?} ended as {served:?}");
        if served.is_ok() {
            let left = tunnels.require(&held).await?.observed.routes.unwrap_or_default();
            assert_eq!(left, BTreeMap::from([("shop.example.com".to_owned(), origin(8000))]), "{looks:?}");
        }
        Ok(())
    })
}

// --- [CACHE_RULES]

#[test]
fn a_cache_rule_comes_back_after_an_edit_and_leaves_those_of_others() -> Outcome {
    let shelf = Shelf::cloudflare(|objects| {
        let rule = json!({ "id": "other", "ref": "other", "expression": "http.host eq \"api.example.com\"", "action": "set_cache_settings", "action_parameters": { "cache": false }, "enabled": true });
        objects.stock("rulesets", "zones/shop/rulesets/held", &json!({ "id": "held", "rules": [rule] }));
    });
    online(shelf, async |internet| {
        let (client, owner) = (Client::connect("token")?, Uuid::from_u128(7));
        let rules = CacheRules::new(client.clone(), "shop".to_owned());
        let held = async || {
            let ruleset = client.read::<Value>(client.request(Method::GET, ["zones", "shop", "rulesets", "phases", "http_request_cache_settings", "entrypoint"])?).await?;
            Ok::<_, Box<dyn core::error::Error>>(ruleset.pointer("/rules").and_then(Value::as_array).cloned().unwrap_or_default())
        };
        let edited = async || -> Outcome<Value> {
            rules.respect_origin("api.example.com", owner).await?;
            let rule = held().await?.pop().ok_or("the rule is missing")?;
            let id = rule.pointer("/id").and_then(Value::as_str).unwrap_or_default();
            let stated = |field: &str| rule.get(field).cloned();
            let by_hand =
                json!({ "ref": stated("ref"), "expression": stated("expression"), "action": stated("action"), "description": format!("keep owning-request={owner} until May"), "enabled": false });
            client.write::<Value>(client.request(Method::PATCH, ["zones", "shop", "rulesets", "held", "rules", id])?.json(&by_hand)).await?;
            let later =
                json!({ "ref": "later", "expression": "true", "action": "set_cache_settings", "action_parameters": { "edge_ttl": { "mode": "override_origin", "default": 60 } }, "enabled": true });
            client.write::<Value>(client.request(Method::POST, ["zones", "shop", "rulesets", "held", "rules"])?.json(&later)).await?;
            Ok(rule)
        };
        let settled = async |_: &Value| {
            let rows = held().await?;
            Ok(rows.iter().map(|rule| ["ref", "enabled", "description", "action_parameters", "expression"].map(|field| rule.get(field).cloned())).collect::<Vec<_>>())
        };
        converges(internet, edited, async |_| Ok(rules.respect_origin("api.example.com", owner).await?), settled).await?;
        let rows = held().await?;
        let last = rows.last().ok_or("the rule is missing")?;
        assert_eq!(
            (rows.len(), last.pointer("/enabled"), last.pointer("/action_parameters/edge_ttl/mode")),
            (3, Some(&json!(true)), Some(&json!("bypass_by_default"))),
            "it decides over a later rule: {rows:?}"
        );
        assert_eq!(last.pointer("/description"), Some(&json!(format!("keep until May owning-request={owner}"))), "a team's words stay");

        internet.written();
        rules.withdraw("api.example.com", Uuid::from_u128(8)).await?;
        assert_eq!(internet.written(), 0, "another owner has no rule here");
        rules.withdraw("api.example.com", owner).await?;
        assert_eq!(
            held().await?.iter().filter_map(|rule| rule.pointer("/expression")?.as_str().map(str::to_owned)).collect::<Vec<_>>(),
            ["http.host eq \"api.example.com\"", "true"],
            "the rules of others stay"
        );
        Ok(())
    })
}

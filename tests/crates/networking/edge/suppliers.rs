#![cfg(target_os = "linux")]

use core::mem::{Discriminant, discriminant};
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::future::join;
use http::{Method, StatusCode};
use proptest::collection::{btree_map, vec};
use proptest::option;
use proptest::sample::select;
use proptest::test_runner::{TestCaseError, TestRunner};
use rstest::rstest;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{ProviderError, Recorded, Refusal};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, bought, connected, converges, keeps_the_contract, online, reply};
use zirbana_edge::Tunnel;
use zirbana_edge::cloudflare::{CacheRules, Tunnels, check_certificate};

// --- [FIXTURES] ------------------------------------------------------------------------

const ACCOUNT: &str = "00000000000000000000000000000004";
const OWNER: Uuid = Uuid::from_u128(7);
const HOSTS: [&str; 6] = ["shop.example.com", "api.example.com", "v1.api.example.com", "*.example.com", "*.api.example.com", "*.v1.api.example.com"];

#[derive(Debug, Clone, Copy)]
enum Look {
    Nobody,
    Current,
    OneBehind,
    Unread,
    Deleted,
    Replaced,
    Raced,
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
        let sent = async |method: Method, path: &str, body: Value| self.shelf.answer(Request::builder().method(method).uri(path).body(Bytes::from(body.to_string())).unwrap_or_default()).await;
        let rival = json!({ "config": { "ingress": [{ "service": "http_status:404" }] } });
        let Some(tunnel) = asked else {
            if request.method() == Method::PUT && matches!(self.looks, [Look::Raced]) {
                sent(Method::PUT, request.uri().path(), rival).await;
            }
            return self.shelf.answer(request).await;
        };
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
                sent(Method::PUT, &configurations, rival).await;
                json!([replica("new", version + 1, json!([{}]))])
            }
            Some(Look::Deleted) => {
                sent(Method::DELETE, &tunnel, Value::Null).await;
                json!([])
            }
            Some(Look::Nobody | Look::Raced) | None => json!([]),
        };
        reply(StatusCode::OK, json!({ "success": true, "result": connectors }).to_string())
    }

    async fn reset(&self) -> Outcome {
        self.seen.store(0, Ordering::Relaxed);
        self.shelf.reset().await
    }
}

#[derive(Debug)]
struct Certificates {
    status: StatusCode,
    hosts: &'static [&'static str],
}

#[async_trait]
impl Cloud for Certificates {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let status = if request.uri().path().ends_with("/zones/shop/ssl/certificate_packs") { self.status } else { StatusCode::NOT_FOUND };
        reply(status, json!({ "success": status.is_success(), "result": [{ "hosts": self.hosts }] }).to_string())
    }
}

fn shelf() -> Shelf { Shelf::cloudflare(|objects| objects.stock("cfd_tunnel", &format!("accounts/{ACCOUNT}/cfd_tunnel/other"), &json!({ "id": "other" }))) }

async fn account() -> Result<(Client, Tunnels), ProviderError> {
    let client = Client::connect("token")?;
    Ok((client.clone(), Tunnels::open(Account { client, id: Some(ACCOUNT.to_owned()) }).await?))
}

fn origin(port: u16) -> String { format!("http://10.0.0.7:{port}") }

fn changed(routes: impl IntoIterator<Item = (&'static str, Option<u16>)>) -> Result<BTreeMap<String, Option<Url>>, url::ParseError> {
    routes.into_iter().map(|(host, port)| Ok((host.to_owned(), port.map(|port| origin(port).parse()).transpose()?))).collect()
}

fn covers(name: &str, visitor: &str) -> bool { name.is_empty() || name == visitor || name.strip_prefix('*').is_some_and(|suffix| visitor.ends_with(suffix)) }

fn is_open(rule: &Value) -> bool { rule["path"].as_str().is_none_or(str::is_empty) }

fn answering<'rules>(rules: impl IntoIterator<Item = &'rules Value>, visitor: &str) -> Option<(&'rules str, String)> {
    let rule = rules.into_iter().find(|rule| is_open(rule) && covers(rule["hostname"].as_str().unwrap_or_default(), visitor))?;
    Some((rule["hostname"].as_str().unwrap_or_default(), rule["service"].as_str()?.to_owned()))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TUNNELS]

#[test]
fn a_tunnel_keeps_the_contract_and_every_route_of_changes_made_together() -> Outcome {
    online(shelf(), async |internet| {
        let (_, tunnels) = account().await?;
        keeps_the_contract::<Tunnel, _>(internet, &tunnels, async || Ok(()), |()| ()).await?;
        let (shop, old) = (changed([("shop.example.com", Some(8000))])?, changed([("old.example.com", Some(8001))])?);
        let next = changed([("api.example.com", Some(8002)), ("old.example.com", None)])?;
        let left = async |held: &Recorded| -> Outcome<Option<BTreeMap<String, String>>> { Ok(tunnels.require(held).await?.observed.routes) };
        let routed = async || -> Outcome<Recorded> {
            let held = Recorded { identity: bought::<Tunnel>(&*tunnels, (), OWNER).await?.identity, owner: Some(OWNER), account: None };
            let (first, second) = join(tunnels.change(&held, &shop, Uuid::from_u128(8)), tunnels.change(&held, &old, Uuid::from_u128(9))).await;
            first.and(second)?;
            assert_eq!(left(&held).await?.map(|routes| routes.len()), Some(2), "both changes stay");
            Ok(held)
        };
        converges(internet, routed, async |held| Ok(tunnels.change(held, &next, Uuid::from_u128(10)).await.map(drop)?), left).await
    })
}

#[test]
fn a_change_reaches_its_visitors_and_leaves_every_other_rule() -> Outcome {
    let drawn = (vec((select(&HOSTS[..]), select(&["", "^/files"][..]), 8000_u16..8003), 0..6), btree_map(select(&HOSTS[..]), option::of(8000_u16..8003), 1..4));
    connected(shelf(), |internet, runtime| {
        let routed = async |held: Vec<(&str, &str, u16)>, change: BTreeMap<&'static str, Option<u16>>| -> Outcome {
            internet.reset().await?;
            let (client, tunnels) = account().await?;
            let recorded = Recorded { identity: bought::<Tunnel>(&*tunnels, (), OWNER).await?.identity, owner: Some(OWNER), account: None };
            let at = |method| client.request(method, ["accounts", ACCOUNT, "cfd_tunnel", &recorded.identity.id, "configurations"]);
            let stated = held.iter().map(|(host, path, port)| json!({ "hostname": host, "path": path, "service": origin(*port), "originRequest": { "connectTimeout": 10 } }));
            let last = if held.is_empty() { "http_status:404" } else { "http_status:503" };
            let before = stated.chain([json!({ "service": last })]).collect::<Vec<_>>();
            if !held.is_empty() {
                client.write::<Value>(at(Method::PUT)?.json(&json!({ "config": { "ingress": before, "warp-routing": { "enabled": true } } }))).await?;
            }

            tunnels.change(&recorded, &changed(change.clone())?, Uuid::from_u128(8)).await?;
            let written = client.read::<Value>(at(Method::GET)?).await?;
            let after = written.pointer("/config/ingress").and_then(Value::as_array).unwrap_or(&before);
            let observed = tunnels.require(&recorded).await?.observed.routes.unwrap_or_default();
            for host in HOSTS {
                let visitor = host.replace('*', "new");
                let is_withdrawn = |rule: &&Value| change.iter().any(|(name, port)| port.is_none() && rule["hostname"] == *name);
                let standing = answering(before.iter().filter(|rule| !(is_open(rule) && is_withdrawn(rule))), &visitor);
                let opened = change.iter().filter_map(|(name, port)| Some((*name, origin((*port)?)))).filter(|(name, _)| covers(name, &visitor));
                let narrowest = standing.into_iter().chain(opened).max_by_key(|(name, _)| (name.starts_with(char::is_alphanumeric), name.len()));
                let reached = answering(after, &visitor);
                assert_eq!(reached.as_ref().map(|(_, service)| service), narrowest.as_ref().map(|(_, service)| service), "{visitor} in {after:?}");
                assert_eq!(observed.get(host), reached.as_ref().filter(|(name, _)| *name == host).map(|(_, service)| service), "the route of {host} in {after:?}");
            }
            let unnamed = |rules: &[Value]| rules.iter().filter(|rule| !(is_open(rule) && change.keys().any(|name| rule["hostname"] == *name))).cloned().collect::<Vec<_>>();
            assert_eq!((unnamed(after), written.pointer("/config/warp-routing/enabled").and_then(Value::as_bool)), (unnamed(&before), (!held.is_empty()).then_some(true)));
            let was_held = |rule: &&Value| held.iter().any(|(host, path, _)| path.is_empty() && rule["hostname"] == *host);
            assert!(after.iter().filter(was_held).all(|rule| rule.pointer("/originRequest/connectTimeout") == Some(&json!(10))), "a route keeps its options: {after:?}");
            Ok(())
        };
        Ok(TestRunner::default().run(&drawn, |(rules, change)| runtime.block_on(routed(rules, change)).map_err(|error| TestCaseError::fail(error.to_string())))?)
    })
}

#[rstest]
#[case::every_connector_runs_it(&[Look::Nobody, Look::OneBehind, Look::Current], None)]
#[case::a_look_fails_between(&[Look::OneBehind, Look::Unread, Look::Current], None)]
#[case::another_writer_replaced_it(&[Look::Replaced, Look::Current], None)]
#[case::deleted_meanwhile(&[Look::OneBehind, Look::Deleted, Look::Current], Some(discriminant(&Refusal::Absent)))]
#[case::one_never_follows(&[Look::OneBehind], Some(discriminant(&Refusal::State(""))))]
#[case::another_process_wrote_in_between(&[Look::Raced], Some(discriminant(&Refusal::State(""))))]
fn a_hostname_is_served_once_every_connector_runs_its_route(#[case] looks: &'static [Look], #[case] refused: Option<Discriminant<Refusal>>) -> Outcome {
    online(Connectors { shelf: shelf(), seen: AtomicUsize::new(0), looks }, async |_| {
        let (tunnels, owner) = (account().await?.1, Uuid::new_v4());
        let held = Recorded { identity: bought::<Tunnel>(&*tunnels, (), owner).await?.identity, owner: Some(owner), account: None };
        let routes = changed([("shop.example.com", Some(8000))])?;
        let served = tunnels.serve(&held, &routes, Duration::from_mins(1), async |_| Ok::<_, ProviderError>(())).await;
        assert_eq!(served.as_ref().err().and_then(ProviderError::refusal).map(|refusal| discriminant(&refusal)), refused, "{looks:?} ended as {served:?}");
        if served.is_ok() {
            let left = tunnels.require(&held).await?.observed.routes.unwrap_or_default();
            assert_eq!(left, BTreeMap::from([("shop.example.com".to_owned(), origin(8000))]), "{looks:?}");
        }
        Ok(())
    })
}

#[rstest]
#[case::the_zone("example.com", StatusCode::FORBIDDEN, &[], None)]
#[case::one_label_below("shop.example.com", StatusCode::FORBIDDEN, &[], None)]
#[case::every_name_one_label_below("*.example.com", StatusCode::FORBIDDEN, &[], None)]
#[case::deeper_under_its_own_name("v1.shop.example.com", StatusCode::OK, &["example.com", "v1.shop.example.com"], None)]
#[case::deeper_under_a_wildcard("v1.shop.example.com", StatusCode::OK, &["example.com", "*.shop.example.com"], None)]
#[case::every_deeper_name("*.shop.example.com", StatusCode::OK, &["*.shop.example.com"], None)]
#[case::a_wildcard_covers_one_label("v2.v1.shop.example.com", StatusCode::OK, &["*.shop.example.com"], Some("v2.v1.shop.example.com beside certificates for *.shop.example.com"))]
#[case::a_name_is_no_wildcard("*.shop.example.com", StatusCode::OK, &["*.example.com"], Some("*.shop.example.com beside certificates for *.example.com"))]
#[case::a_name_that_ends_alike("v1.shopexample.com", StatusCode::OK, &["*.example.com", "example.com"], Some("v1.shopexample.com beside certificates for *.example.com, example.com"))]
#[case::no_certificate("v1.shop.example.com", StatusCode::OK, &[], Some("v1.shop.example.com beside certificates for nothing"))]
#[case::certificates_the_token_may_not_read("v1.shop.example.com", StatusCode::FORBIDDEN, &[], Some("the certificate of v1.shop.example.com, for which its token needs `SSL and Certificates Read`,"))]
fn a_hostname_is_refused_that_no_certificate_covers(#[case] host: &str, #[case] status: StatusCode, #[case] hosts: &'static [&'static str], #[case] subject: Option<&str>) -> Outcome {
    online(Certificates { status, hosts }, async |_| {
        let refused = match check_certificate(&Client::connect("token")?, ("shop", "example.com"), host).await {
            Ok(()) => None,
            Err(ProviderError::Refused { resource, refusal: Refusal::Unsupported(_), .. }) => Some((StatusCode::OK, resource)),
            Err(ProviderError::Unread { location, source }) => Some((source.status().ok_or("the failed read holds no status")?, location)),
            Err(error) => return Err(error.into()),
        };
        assert_eq!(refused, subject.map(|subject| (status, subject.to_owned())), "{host} beside {hosts:?}, read with {status}");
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
        let client = Client::connect("token")?;
        let rules = CacheRules::new(client.clone(), "shop".to_owned());
        let at = |method, path: &[&str]| client.request(method, ["zones", "shop", "rulesets", "held"].into_iter().chain(path.iter().copied()));
        let held = async || -> Outcome<Vec<Value>> { Ok(client.read::<Value>(at(Method::GET, &[])?).await?.pointer("/rules").and_then(Value::as_array).cloned().unwrap_or_default()) };
        let edited = async || -> Outcome {
            rules.respect_origin("api.example.com", OWNER).await?;
            let rule = held().await?.pop().ok_or("the rule is missing")?;
            let stated = |field: &str| rule.get(field).and_then(Value::as_str).unwrap_or_default();
            let by_hand = json!({
                "ref": stated("ref"), "expression": stated("expression"), "action": stated("action"), "action_parameters": { "cache": false }, "enabled": false,
                "description": format!("keep owning-request={OWNER} until May")
            });
            client.write::<Value>(at(Method::PATCH, &["rules", stated("id")])?.json(&by_hand)).await?;
            let later =
                json!({ "ref": "later", "expression": "true", "action": "set_cache_settings", "action_parameters": { "edge_ttl": { "mode": "override_origin", "default": 60 } }, "enabled": true });
            client.write::<Value>(at(Method::POST, &["rules"])?.json(&later)).await?;
            Ok(())
        };
        converges(internet, edited, async |()| Ok(rules.respect_origin("api.example.com", OWNER).await?), async |()| held().await).await?;
        let rows = held().await?;
        let (last, others) = rows.split_last().ok_or("the rule is missing")?;
        let stands = ["/enabled", "/action_parameters/edge_ttl/mode", "/description"].map(|field| last.pointer(field).cloned().unwrap_or_default());
        let want = [json!(true), json!("bypass_by_default"), json!(format!("keep until May owning-request={OWNER}"))];
        assert_eq!((others.len(), stands), (2, want), "it decides over a later rule and keeps a team's words: {rows:?}");

        internet.written();
        rules.withdraw("api.example.com", Uuid::from_u128(8)).await?;
        assert_eq!(internet.written(), 0, "another owner has no rule here");
        rules.withdraw("api.example.com", OWNER).await?;
        assert_eq!(held().await?, others, "the rules of others stay");
        Ok(())
    })
}

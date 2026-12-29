#![cfg(target_os = "linux")]

use core::mem::discriminant;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::future::join;
use http::{Method, StatusCode};
use proptest::collection::{btree_map, vec};
use proptest::test_runner::{TestCaseError, TestRunner};
use proptest::{option, sample::select};
use rstest::rstest;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{ObjectReference, ProviderError, Refusal, Supplier, http::parse};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, bought, connected, converges, keeps_the_contract, online, reply};
use zirbana_edge::{CacheRules, Tunnel, Tunnels, check_certificate, serve};

// --- [FIXTURES] ------------------------------------------------------------------------

const ACCOUNT: &str = "00000000000000000000000000000004";
const OWNER: Uuid = Uuid::from_u128(7);

#[derive(Debug, Clone, Copy)]
enum Poll {
    Disconnected,
    Reconnecting,
    NoToken,
    Current,
    StaleReplica,
    ReadFailure,
    Deleted,
    Replaced,
    Extended,
    ConcurrentWrite,
}

#[derive(Debug)]
struct TunnelApi {
    shelf: Shelf,
    next_poll: AtomicUsize,
    polls: &'static [Poll],
}

#[async_trait]
impl Cloud for TunnelApi {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let tunnel_path = request.uri().path().strip_suffix("/connections").filter(|_| request.method() == Method::GET);
        let send = async |method: Method, path: &str, body: Value| self.shelf.answer(Request::builder().method(method).uri(path).body(Bytes::from(body.to_string())).unwrap_or_default()).await;
        let competing_config = || json!({ "config": { "ingress": [{ "hostname": "api.example.com", "service": origin(8001) }, { "service": "http_status:404" }] } });
        let Some(tunnel) = tunnel_path else {
            if request.uri().path().ends_with("/token") && matches!(self.polls, [Poll::NoToken]) {
                return reply(StatusCode::FORBIDDEN, "");
            }
            if request.method() == Method::PUT && matches!(self.polls, [Poll::ConcurrentWrite]) {
                send(Method::PUT, request.uri().path(), competing_config()).await;
            }
            return self.shelf.answer(request).await;
        };
        let configurations = format!("{tunnel}/configurations");
        let response = send(Method::GET, &configurations, Value::Null).await;
        let version = parse::<Value>(response.body()).ok().and_then(|body| body.pointer("/result/version")?.as_i64()).unwrap_or_default();
        let replica = |id: &str, revision: i64, connections: Value| json!({ "id": id, "config_version": revision, "conns": connections });
        let connectors = match self.polls.get(self.next_poll.fetch_add(1, Ordering::Relaxed)).or(self.polls.last()) {
            Some(Poll::Current | Poll::ConcurrentWrite) => json!([replica("new", version, json!([{}])), replica("gone", version - 1, Value::Null)]),
            Some(Poll::Reconnecting) => json!([replica("pending", version, json!([{"is_pending_reconnect": true}]))]),
            Some(Poll::StaleReplica) => json!([replica("new", version, json!([{}])), replica("old", version - 1, json!([{}]))]),
            Some(Poll::ReadFailure) => return reply(StatusCode::NOT_IMPLEMENTED, ""),
            Some(Poll::Extended) => {
                let routes = json!([
                    { "hostname": "shop.example.com", "service": origin(8000) },
                    { "hostname": "api.example.com", "service": origin(8001) },
                    { "service": "http_status:404" }
                ]);
                send(Method::PUT, &configurations, json!({ "config": { "ingress": routes }})).await;
                json!([replica("new", version + 1, json!([{}]))])
            }
            Some(Poll::Replaced) => {
                send(Method::PUT, &configurations, competing_config()).await;
                json!([replica("new", version + 1, json!([{}]))])
            }
            Some(Poll::Deleted) => {
                send(Method::DELETE, tunnel, Value::Null).await;
                json!([])
            }
            Some(Poll::Disconnected | Poll::NoToken) | None => json!([]),
        };
        reply(StatusCode::OK, json!({ "success": true, "result": connectors }).to_string())
    }

    async fn reset(&self) -> Outcome {
        self.next_poll.store(0, Ordering::Relaxed);
        self.shelf.reset().await
    }
}

#[derive(Debug)]
struct Certificates {
    status: StatusCode,
    hosts: &'static [&'static str],
    uploaded: &'static [&'static str],
}

#[async_trait]
impl Cloud for Certificates {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (status, hosts) = match request.uri().path() {
            path if path.ends_with("/zones/shop/ssl/certificate_packs") => (self.status, self.hosts),
            path if path.ends_with("/zones/shop/custom_certificates") => (self.status, self.uploaded),
            _ => return reply(StatusCode::NOT_FOUND, ""),
        };
        reply(status, json!({ "success": status.is_success(), "result": [{ "hosts": hosts, "status": "active" }] }).to_string())
    }
}

fn tunnel_inventory() -> Shelf { Shelf::cloudflare(|objects| objects.stock("cfd_tunnel", &format!("accounts/{ACCOUNT}/cfd_tunnel/other"), &json!({ "id": "other" }))) }

async fn tunnel_client() -> Result<(Client, Tunnels), ProviderError> {
    let client = Client::connect("token")?;
    Ok((client.clone(), Tunnels::open(Account { client, id: Some(ACCOUNT.to_owned()) }).await?))
}

async fn create_tunnel(tunnels: &Tunnels, owner: Uuid) -> Outcome<ObjectReference> {
    Ok(ObjectReference { identity: bought::<Tunnel>(tunnels, (), owner).await?.identity, owner: Some(owner), account: None, scope: None })
}

fn origin(port: u16) -> String { format!("http://10.0.0.7:{port}") }

fn route_changes(routes: impl IntoIterator<Item = (&'static str, Option<u16>)>) -> Result<BTreeMap<String, Option<Url>>, url::ParseError> {
    routes.into_iter().map(|(host, port)| Ok((host.to_owned(), port.map(|port| origin(port).parse()).transpose()?))).collect()
}

fn covers(name: &str, visitor: &str) -> bool { name.is_empty() || name == visitor || name.strip_prefix('*').is_some_and(|suffix| visitor.ends_with(suffix)) }

fn matches_all_paths(rule: &Value) -> bool { rule["path"].as_str().is_none_or(str::is_empty) }

fn first_route<'rules>(rules: impl IntoIterator<Item = &'rules Value>, visitor: &str) -> Option<(&'rules str, String)> {
    let rule = rules.into_iter().find(|rule| matches_all_paths(rule) && covers(rule["hostname"].as_str().unwrap_or_default(), visitor))?;
    Some((rule["hostname"].as_str().unwrap_or_default(), rule["service"].as_str()?.to_owned()))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TUNNELS]

#[test]
fn concurrent_tunnel_changes_preserve_both_routes() -> Outcome {
    online(tunnel_inventory(), async |internet| {
        let (_, tunnels) = tunnel_client().await?;
        let supplier: &dyn Supplier<Tunnel> = &tunnels;
        keeps_the_contract::<Tunnel, _>(internet, &tunnels, async || Ok(()), |()| ()).await?;
        let (shop, old) = (route_changes([("shop.example.com", Some(8000))])?, route_changes([("old.example.com", Some(8001))])?);
        let next = route_changes([("api.example.com", Some(8002)), ("old.example.com", None)])?;
        let read_routes = async |held: &ObjectReference| -> Outcome<Option<BTreeMap<String, String>>> { Ok(supplier.require(held).await?.observed.routes) };
        let routed = async || -> Outcome<ObjectReference> {
            let held = create_tunnel(&tunnels, OWNER).await?;
            let (first, second) = join(supplier.change(&held, &shop, Uuid::from_u128(8)), supplier.change(&held, &old, Uuid::from_u128(9))).await;
            first.and(second)?;
            assert_eq!(read_routes(&held).await?.map(|routes| routes.len()), Some(2), "both changes stay");
            Ok(held)
        };
        converges(internet, routed, async |held| Ok(supplier.change(held, &next, Uuid::from_u128(10)).await.map(drop)?), read_routes).await
    })
}

#[test]
fn route_changes_preserve_unrelated_rules_and_match_the_most_specific_hostname() -> Outcome {
    const HOSTS: [&str; 6] = ["shop.example.com", "api.example.com", "v1.api.example.com", "*.example.com", "*.api.example.com", "*.v1.api.example.com"];
    let drawn = (vec((select(&HOSTS[..]), select(&["", "^/files"][..]), 8000_u16..8003), 0..6), btree_map(select(&HOSTS[..]), option::of(8000_u16..8003), 1..4));
    connected(tunnel_inventory(), |internet, runtime| {
        let routed = async |held: Vec<(&str, &str, u16)>, change: BTreeMap<&'static str, Option<u16>>| -> Outcome {
            internet.reset().await?;
            let (client, tunnels) = tunnel_client().await?;
            let supplier: &dyn Supplier<Tunnel> = &tunnels;
            let recorded = create_tunnel(&tunnels, OWNER).await?;
            let at = |method| client.request(method, ["accounts", ACCOUNT, "cfd_tunnel", &recorded.identity.id, "configurations"]);
            let stated = held.iter().map(|(host, path, port)| json!({ "hostname": host, "path": path, "service": origin(*port), "originRequest": { "connectTimeout": 10 } }));
            let last = if held.is_empty() { "http_status:404" } else { "http_status:503" };
            let before = stated.chain([json!({ "service": last })]).collect::<Vec<_>>();
            if !held.is_empty() {
                client.write::<Value>(at(Method::PUT)?.json(&json!({ "config": { "ingress": before, "warp-routing": { "enabled": true } } }))).await?;
            }

            supplier.change(&recorded, &route_changes(change.iter().map(|(&name, &port)| (name, port)))?, Uuid::from_u128(8)).await?;
            let written = client.read::<Value>(at(Method::GET)?).await?;
            let after = written.pointer("/config/ingress").and_then(Value::as_array).unwrap_or(&before);
            let observed = supplier.require(&recorded).await?.observed.routes.unwrap_or_default();
            for host in HOSTS {
                let visitor = host.replace('*', "new");
                let withdrawn = |rule: &&Value| matches_all_paths(rule) && rule["hostname"].as_str().and_then(|name| change.get(name)) == Some(&None);
                let existing = first_route(before.iter().filter(|rule| !withdrawn(rule)), &visitor);
                let added = change.iter().filter_map(|(name, port)| Some((*name, origin((*port)?)))).filter(|(name, _)| covers(name, &visitor));
                let narrowest = existing.into_iter().chain(added).max_by_key(|(name, _)| (name.starts_with(char::is_alphanumeric), name.len()));
                let reached = first_route(after, &visitor);
                assert_eq!(reached.as_ref().map(|(_, service)| service), narrowest.as_ref().map(|(_, service)| service), "{visitor} in {after:?}");
                assert_eq!(observed.get(host), reached.as_ref().filter(|(name, _)| *name == host).map(|(_, service)| service), "the route of {host} in {after:?}");
            }
            let unchanged =
                |rules: &[Value]| rules.iter().filter(|rule| !matches_all_paths(rule) || rule["hostname"].as_str().is_none_or(|name| !change.contains_key(name))).cloned().collect::<Vec<_>>();
            assert_eq!((unchanged(after), written.pointer("/config/warp-routing/enabled").and_then(Value::as_bool)), (unchanged(&before), (!held.is_empty()).then_some(true)));
            let had_options = |rule: &&Value| held.iter().any(|(host, path, _)| path.is_empty() && rule["hostname"] == *host);
            assert!(after.iter().filter(had_options).all(|rule| rule.pointer("/originRequest/connectTimeout") == Some(&json!(10))), "a route keeps its options: {after:?}");
            Ok(())
        };
        Ok(TestRunner::default().run(&drawn, |(rules, change)| runtime.block_on(routed(rules, change)).map_err(|error| TestCaseError::fail(error.to_string())))?)
    })
}

#[test]
fn credentials_are_obtained_before_routing_traffic() -> Outcome {
    online(TunnelApi { shelf: tunnel_inventory(), next_poll: AtomicUsize::new(0), polls: &[Poll::NoToken] }, async |internet| {
        let (_, tunnels) = tunnel_client().await?;
        let reference = create_tunnel(&tunnels, Uuid::new_v4()).await?;
        let routes = route_changes([("shop.example.com", Some(8000))])?;
        internet.written();
        let served = serve(&tunnels, &reference, &routes, Duration::from_mins(1), async |_| Ok::<_, ProviderError>(())).await;
        assert_eq!(served.err().and_then(|error| error.status()), Some(StatusCode::FORBIDDEN));
        assert_eq!(internet.written(), 0, "a connector with no credentials cannot serve the route");
        Ok(())
    })
}

#[rstest]
#[case::every_connector_runs_it(&[Poll::Disconnected, Poll::StaleReplica, Poll::Current], None)]
#[case::polling_recovers_after_a_read_failure(&[Poll::StaleReplica, Poll::ReadFailure, Poll::Current], None)]
#[case::another_writer_kept_our_route(&[Poll::Extended, Poll::Current], None)]
#[case::another_writer_replaced_it(&[Poll::Replaced, Poll::Current], Some(Refusal::State("")))]
#[case::a_pending_reconnect_is_not_serving(&[Poll::Reconnecting, Poll::Deleted], Some(Refusal::Absent))]
#[case::deleted_meanwhile(&[Poll::StaleReplica, Poll::Deleted, Poll::Current], Some(Refusal::Absent))]
#[case::one_never_follows(&[Poll::StaleReplica], Some(Refusal::State("")))]
#[case::another_process_wrote_in_between(&[Poll::ConcurrentWrite], Some(Refusal::State("")))]
fn serving_waits_for_every_connected_replica(#[case] polls: &'static [Poll], #[case] expected: Option<Refusal>) -> Outcome {
    online(TunnelApi { shelf: tunnel_inventory(), next_poll: AtomicUsize::new(0), polls }, async |_| {
        let (_, tunnels) = tunnel_client().await?;
        let held = create_tunnel(&tunnels, Uuid::new_v4()).await?;
        let routes = route_changes([("shop.example.com", Some(8000))])?;
        let served = serve(&tunnels, &held, &routes, Duration::from_mins(1), async |_| Ok::<_, ProviderError>(())).await;
        let refusal = match served {
            Ok(_) => {
                let supplier: &dyn Supplier<Tunnel> = &tunnels;
                let actual = supplier.require(&held).await?.observed.routes.unwrap_or_default();
                assert_eq!(actual.get("shop.example.com"), Some(&origin(8000)), "{polls:?}");
                if matches!(polls, [Poll::Extended, ..]) {
                    assert_eq!(actual.get("api.example.com"), Some(&origin(8001)), "the later route belongs to another writer");
                }
                None
            }
            Err(error) => Some(error.refusal().ok_or(error)?),
        };
        assert_eq!(refusal.as_ref().map(discriminant), expected.as_ref().map(discriminant), "{polls:?} returned {refusal:?}");
        Ok(())
    })
}

// --- [CERTIFICATES]

#[test]
fn an_uploaded_certificate_covers_a_deep_hostname() -> Outcome {
    online(Certificates { status: StatusCode::OK, hosts: &["*.example.com"], uploaded: &["*.SHOP.EXAMPLE.COM"] }, async |_| {
        Ok(check_certificate(&Client::connect("token")?, ("shop", "example.com"), "v1.shop.example.com").await?)
    })
}

#[rstest]
#[case::the_zone("example.com", StatusCode::FORBIDDEN, &[], None)]
#[case::one_label_below("shop.example.com", StatusCode::FORBIDDEN, &[], None)]
#[case::every_name_one_label_below("*.example.com", StatusCode::FORBIDDEN, &[], None)]
#[case::deeper_under_its_own_name("v1.shop.example.com", StatusCode::OK, &["example.com", "v1.shop.example.com"], None)]
#[case::deeper_under_a_wildcard("v1.shop.example.com", StatusCode::OK, &["example.com", "*.shop.example.com"], None)]
#[case::every_deeper_name("*.shop.example.com", StatusCode::OK, &["*.shop.example.com"], None)]
#[case::a_wildcard_covers_one_label("v2.v1.shop.example.com", StatusCode::OK, &["*.shop.example.com"], Some(StatusCode::OK))]
#[case::a_name_is_no_wildcard("*.shop.example.com", StatusCode::OK, &["*.example.com"], Some(StatusCode::OK))]
#[case::a_name_that_ends_alike("v1.shopexample.com", StatusCode::OK, &["*.example.com", "example.com"], Some(StatusCode::OK))]
#[case::no_certificate("v1.shop.example.com", StatusCode::OK, &[], Some(StatusCode::OK))]
#[case::certificates_the_token_may_not_read("v1.shop.example.com", StatusCode::FORBIDDEN, &[], Some(StatusCode::FORBIDDEN))]
fn certificates_cover_exact_names_and_one_label_under_a_wildcard(
    #[case] host: &str,
    #[case] status: StatusCode,
    #[case] hosts: &'static [&'static str],
    #[case] expected: Option<StatusCode>,
) -> Outcome {
    online(Certificates { status, hosts, uploaded: &[] }, async |_| {
        let refused = match check_certificate(&Client::connect("token")?, ("shop", "example.com"), host).await {
            Ok(()) => None,
            Err(ProviderError::Refused { refusal: Refusal::Unsupported(_), .. }) => Some(StatusCode::OK),
            Err(ProviderError::Unread { source, .. }) => Some(source.status().ok_or("the failed read holds no status")?),
            Err(error) => return Err(error.into()),
        };
        assert_eq!(refused, expected, "{host} beside {hosts:?}, read with {status}");
        Ok(())
    })
}

// --- [CACHE_RULES]

#[derive(Debug)]
struct StandardZone(Shelf);

#[async_trait]
impl Cloud for StandardZone {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let rule = parse::<Value>(request.body()).unwrap_or_default();
        let parameters = rule.pointer("/rules/0/action_parameters").or_else(|| rule.get("action_parameters"));
        match parameters.and_then(|parameters| parameters.get("origin_cache_control")) {
            Some(_) => reply(StatusCode::FORBIDDEN, ""),
            None => self.0.answer(request).await,
        }
    }
}

#[test]
fn a_standard_zone_can_follow_origin_cache_headers() -> Outcome {
    online(StandardZone(Shelf::cloudflare(|_| {})), async |_| {
        let rules = CacheRules::new(Client::connect("token")?, "shop".to_owned());
        Ok(rules.respect_origin("api.example.com", OWNER).await?)
    })
}

#[test]
fn restoring_a_cache_rule_preserves_its_description_and_other_rules() -> Outcome {
    let shelf = Shelf::cloudflare(|objects| {
        let rule = json!({ "id": "other", "ref": "other", "expression": "http.host eq \"api.example.com\"", "action": "set_cache_settings", "action_parameters": { "cache": false }, "enabled": true });
        objects.stock("rulesets", "zones/shop/rulesets/held", &json!({ "id": "held", "rules": [rule] }));
    });
    online(shelf, async |internet| {
        let client = Client::connect("token")?;
        let rules = CacheRules::new(client.clone(), "shop".to_owned());
        let at = |method, path: &[&str]| client.request(method, ["zones", "shop", "rulesets", "held"].into_iter().chain(path.iter().copied()));
        let read_rules = async || -> Outcome<Vec<Value>> { Ok(client.read::<Value>(at(Method::GET, &[])?).await?.get("rules").and_then(Value::as_array).cloned().unwrap_or_default()) };
        let edited = async || -> Outcome {
            rules.respect_origin("api.example.com", OWNER).await?;
            let rule = read_rules().await?.pop().ok_or("the rule is missing")?;
            let id = rule.get("id").and_then(Value::as_str).ok_or("missing rule ID")?;
            let disabled = json!({
                "ref": rule.get("ref"), "expression": rule.get("expression"), "action": rule.get("action"), "action_parameters": { "cache": false }, "enabled": false,
                "description": format!("keep owning-request={OWNER} until May")
            });
            client.write::<Value>(at(Method::PATCH, &["rules", id])?.json(&disabled)).await?;
            let later =
                json!({ "ref": "later", "expression": "true", "action": "set_cache_settings", "action_parameters": { "edge_ttl": { "mode": "override_origin", "default": 60 } }, "enabled": true });
            client.write::<Value>(at(Method::POST, &["rules"])?.json(&later)).await?;
            Ok(())
        };
        converges(internet, edited, async |()| Ok(rules.respect_origin("api.example.com", OWNER).await?), async |()| read_rules().await).await?;
        let rows = read_rules().await?;
        let (last, others) = rows.split_last().ok_or("the rule is missing")?;
        let settings = ["/enabled", "/action_parameters/edge_ttl/mode", "/description"].map(|field| last.pointer(field).cloned().unwrap_or_default());
        let expected = [json!(true), json!("bypass_by_default"), json!(format!("keep until May owning-request={OWNER}"))];
        assert_eq!((others.len(), settings), (2, expected), "it decides over a later rule and keeps a team's words: {rows:?}");

        internet.written();
        rules.withdraw("api.example.com", Uuid::from_u128(8)).await?;
        assert_eq!(internet.written(), 0, "another owner has no rule here");
        rules.withdraw("api.example.com", OWNER).await?;
        assert_eq!(read_rules().await?, others, "the rules of others stay");
        Ok(())
    })
}

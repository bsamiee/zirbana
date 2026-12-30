#![cfg(target_os = "linux")]
#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use core::cell::{Cell, RefCell};
use core::mem::discriminant;
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use base64::{Engine, prelude::BASE64_STANDARD};
use futures::future::join;
use proptest::collection::{btree_map, vec};
use proptest::test_runner::{TestCaseError, TestRunner};
use proptest::{option, sample::select};
use reqwest::{Method, StatusCode};
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{Identity, ObjectReference, Owner, Provider, ProviderError, Refusal, Supplier, http::parse};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, bought, connected, converges, keeps_the_contract, online, reply};
use zirbana_edge::{CacheRules, Routes, RunParameters, Tunnel, Tunnels, check_certificate};

// --- [FIXTURES] ------------------------------------------------------------------------

const ACCOUNT: &str = "00000000000000000000000000000004";
const OWNER: Uuid = Uuid::from_u128(7);
const LOCAL: Uuid = Uuid::from_u128(9);
const STARTED: Uuid = Uuid::from_u128(11);
const DEAD: Uuid = Uuid::from_u128(12);
const UNROUTED: &str = "http_status:404";

#[derive(Debug, Clone, Copy)]
enum Look {
    Silent,
    Gone,
    Unconnected,
    Behind,
    Disconnected,
    Restarted,
    Joined,
    Extended,
    Replaced,
    Republished,
    Deleted,
}

#[derive(Debug)]
struct TunnelApi {
    shelf: Shelf,
    connections: Arc<Mutex<BTreeMap<Uuid, usize>>>,
    secret: Mutex<Value>,
}

impl TunnelApi {
    fn new(connections: impl IntoIterator<Item = (Uuid, usize)>) -> (Self, Arc<Mutex<BTreeMap<Uuid, usize>>>) {
        let connections = Arc::new(Mutex::new(connections.into_iter().collect()));
        (Self { shelf: tunnel_inventory(), connections: Arc::clone(&connections), secret: Mutex::default() }, connections)
    }
}

#[async_trait]
impl Cloud for TunnelApi {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let done = |result: Value| reply(StatusCode::OK, json!({ "success": true, "errors": [], "result": result }).to_string());
        let failed = |status, code: u32| reply(status, json!({ "success": false, "errors": [{ "code": code, "message": "" }], "result": null }).to_string());
        let describe = |id: Uuid, count: usize| json!({ "id": id, "config_version": null, "conns": vec![json!({ "colo_name": "lax07", "origin_ip": "198.51.100.7" }); count] });
        let (path, query) = (request.uri().path().to_owned(), request.uri().query().unwrap_or_default().to_owned());
        let connector = query.strip_prefix("client_id=").or_else(|| path.rsplit_once("/connectors/").map(|(_, id)| id)).and_then(|id| id.parse::<Uuid>().ok());
        match (request.method().as_str(), connector) {
            ("GET", Some(id)) => match self.connections.lock().get(&id) {
                Some(count) => done(describe(id, *count)),
                None => failed(StatusCode::NOT_FOUND, 1_071),
            },
            ("GET", None) if path.ends_with("/connections") => done(self.connections.lock().iter().filter(|(_, count)| **count > 0).map(|(id, count)| describe(*id, *count)).collect()),
            ("GET", None) if path.ends_with("/token") => done(json!(BASE64_STANDARD.encode(json!({ "a": ACCOUNT, "s": *self.secret.lock() }).to_string()))),
            ("PATCH", None) => {
                let secret = parse::<Value>(request.body()).unwrap_or_default().get_mut("tunnel_secret").map_or_default(Value::take);
                let is_long_enough = secret.as_str().and_then(|secret| BASE64_STANDARD.decode(secret).ok()).is_some_and(|secret| secret.len() >= 32);
                if !is_long_enough {
                    return failed(StatusCode::BAD_REQUEST, 1_003);
                }
                *self.secret.lock() = secret;
                done(json!({}))
            }
            ("DELETE", Some(id)) => {
                self.connections.lock().insert(id, 0);
                done(Value::Null)
            }
            _ => self.shelf.answer(request).await,
        }
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

#[derive(Debug)]
struct Contested {
    shelf: Shelf,
    other: Option<(&'static str, u16)>,
}

#[async_trait]
impl Cloud for Contested {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        if request.method() == Method::PUT {
            let config = |(host, port): (&str, u16)| Bytes::from(json!({ "config": { "ingress": [{ "hostname": host, "service": origin(port) }, { "service": UNROUTED }] } }).to_string());
            let between = Request::builder().method(Method::PUT).uri(request.uri().clone()).body(self.other.map_or_else(|| request.body().clone(), config));
            self.shelf.answer(between.unwrap_or_default()).await;
        }
        self.shelf.answer(request).await
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

#[derive(Debug, Clone, Copy)]
enum Listed {
    Denied,
    Certificates(&'static [(&'static str, &'static str)]),
}

#[derive(Debug)]
struct Certificates {
    packs: Listed,
    uploaded: Listed,
}

#[async_trait]
impl Cloud for Certificates {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let listed = match request.uri().path() {
            path if path.ends_with("/zones/shop/ssl/certificate_packs") => self.packs,
            path if path.ends_with("/zones/shop/custom_certificates") => self.uploaded,
            _ => return reply(StatusCode::NOT_FOUND, ""),
        };
        match listed {
            Listed::Denied => reply(StatusCode::FORBIDDEN, ""),
            Listed::Certificates(certificates) => {
                let rows = certificates.iter().map(|(host, status)| json!({ "hosts": [host], "status": status })).collect::<Vec<_>>();
                reply(StatusCode::OK, json!({ "success": true, "result": rows }).to_string())
            }
        }
    }
}

#[derive(Debug)]
struct Rulesets(Shelf);

#[async_trait]
impl Cloud for Rulesets {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (head, body) = request.into_parts();
        let mut sent = parse::<Value>(&body).unwrap_or_default();
        for rule in sent.pointer_mut("/rules").and_then(Value::as_array_mut).into_iter().flatten() {
            rule["id"] = json!("first");
        }
        self.0.answer(Request::from_parts(head, sent.to_string().into())).await
    }

    async fn reset(&self) -> Outcome { self.0.reset().await }
}

fn tunnel_inventory() -> Shelf {
    Shelf::cloudflare(|objects| {
        objects.stock("cfd_tunnel", &format!("accounts/{ACCOUNT}/cfd_tunnel/other"), &json!({ "id": "other" }));
        objects.stock("cfd_tunnel", &format!("accounts/{ACCOUNT}/cfd_tunnel/local"), &json!({ "id": "local", "name": Owner::name("tunnel", LOCAL), "config_src": "local" }));
    })
}

async fn tunnel_client() -> Result<(Client, Tunnels), ProviderError> {
    let client = Client::connect("token")?;
    Ok((client.clone(), Tunnels::open(Account { client, id: Some(ACCOUNT.to_owned()) }).await?))
}

async fn create_tunnel(tunnels: &Tunnels, owner: Uuid) -> Outcome<ObjectReference> { Ok(ObjectReference::new::<Tunnel>(bought::<Tunnel>(tunnels, (), owner).await?.identity, Some(owner))) }

fn origin(port: u16) -> String { format!("http://10.0.0.7:{port}") }

fn routes<Host: AsRef<str>>(changes: impl IntoIterator<Item = (Host, Option<u16>)>) -> Outcome<Routes> {
    let changes = changes.into_iter().map(|(host, port)| Ok((host, port.map(|port| origin(port).parse()).transpose()?))).collect::<Result<Vec<_>, url::ParseError>>()?;
    Ok(Routes::new(changes)?)
}

fn hostname(rule: &Value) -> &str { rule["hostname"].as_str().unwrap_or("*") }

fn covers(name: &str, visitor: &str) -> bool { name == visitor || name.strip_prefix('*').is_some_and(|suffix| visitor.ends_with(suffix)) }

fn matches_all_paths(rule: &Value) -> bool { rule["path"].as_str().is_none_or(str::is_empty) }

fn first_route<'rules>(rules: impl IntoIterator<Item = &'rules Value>, visitor: &str) -> Option<(&'rules str, String)> {
    let rule = rules.into_iter().find(|rule| matches_all_paths(rule) && covers(hostname(rule), visitor))?;
    Some((hostname(rule), rule["service"].as_str()?.to_owned()))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ROUTES]

#[test]
fn concurrent_tunnel_changes_preserve_both_routes() -> Outcome {
    online(tunnel_inventory(), async |internet| {
        let (client, tunnels) = tunnel_client().await?;
        let supplier: &dyn Supplier<Tunnel> = &tunnels;
        let opened_again = Tunnels::open(Account { client, id: Some(ACCOUNT.to_owned()) }).await?;
        let other: &dyn Supplier<Tunnel> = &opened_again;
        keeps_the_contract::<Tunnel, _>(internet, &tunnels, async || Ok(()), |()| ()).await?;
        let (shop, old) = (routes([("shop.example.com", Some(8000))])?, routes([("old.example.com", Some(8001))])?);
        let next = routes([("api.example.com", Some(8002)), ("old.example.com", None)])?;
        let read_routes = async |held: &ObjectReference| -> Outcome<Option<BTreeMap<String, String>>> { Ok(supplier.require(held).await?.observed.routes) };
        let routed = async || -> Outcome<ObjectReference> {
            let held = create_tunnel(&tunnels, OWNER).await?;
            let (first, second) = join(supplier.change(&held, &shop, Uuid::from_u128(8)), other.change(&held, &old, Uuid::from_u128(9))).await;
            first.and(second)?;
            let expected = BTreeMap::from([("old.example.com".to_owned(), origin(8001)), ("shop.example.com".to_owned(), origin(8000))]);
            assert_eq!(read_routes(&held).await?, Some(expected), "both changes stay");
            Ok(held)
        };
        converges(internet, routed, async |held| Ok(supplier.change(held, &next, Uuid::from_u128(10)).await.map(drop)?), read_routes).await
    })
}

#[rstest]
#[case::another_route(Some(("api.example.com", 8001)), true)]
#[case::the_same_route(None, false)]
fn a_change_of_another_program_is_replaced_and_reported(#[case] other: Option<(&'static str, u16)>, #[case] is_lost: bool) -> Outcome {
    online(Contested { shelf: tunnel_inventory(), other }, async |_| {
        let (_, tunnels) = tunnel_client().await?;
        let supplier: &dyn Supplier<Tunnel> = &tunnels;
        let held = create_tunnel(&tunnels, OWNER).await?;
        let error = supplier.change(&held, &routes([("shop.example.com", Some(8000))])?, OWNER).await.err();
        let current = supplier.require(&held).await?.observed.routes;
        let reported = error.as_ref().map(|error| (error.refusal().as_ref().map(discriminant), error.is_rejected()));
        let expected = is_lost.then(|| (Some(discriminant(&Refusal::State(""))), false));
        assert_eq!((reported, current), (expected, Some(BTreeMap::from([("shop.example.com".to_owned(), origin(8000))]))), "{error:?}");
        Ok(())
    })
}

#[test]
fn a_locally_configured_tunnel_keeps_its_routes() -> Outcome {
    online(tunnel_inventory(), async |internet| {
        let (_, tunnels) = tunnel_client().await?;
        let supplier: &dyn Supplier<Tunnel> = &tunnels;
        let held = ObjectReference::new::<Tunnel>(Identity { id: "local".to_owned(), immutable: "local".to_owned() }, Some(LOCAL));
        let refusal = supplier.change(&held, &routes([("shop.example.com", Some(8000))])?, OWNER).await.err().and_then(|error| error.refusal());
        assert_eq!((refusal.as_ref().map(discriminant), internet.written()), (Some(discriminant(&Refusal::State(""))), 0), "{refusal:?}");
        Ok(())
    })
}

#[test]
fn route_changes_preserve_unrelated_rules_and_match_the_most_specific_hostname() -> Outcome {
    const HOSTS: &[&str] = &["shop.example.com", "api.example.com", "v1.api.example.com", "*.example.com", "*.api.example.com", "*.v1.api.example.com", "*"];
    let named = select(HOSTS.split_last().map_or(HOSTS, |(_, named)| named));
    let drawn = (vec((named, select(&["", "^/files"][..]), 8000_u16..8003), 0..6), btree_map(select(HOSTS), option::of(8000_u16..8003), 1..4));
    connected(tunnel_inventory(), |internet, runtime| {
        let routed = async |held: Vec<(&str, &str, u16)>, change: BTreeMap<&'static str, Option<u16>>| -> Outcome {
            internet.reset().await?;
            let (client, tunnels) = tunnel_client().await?;
            let supplier: &dyn Supplier<Tunnel> = &tunnels;
            let recorded = create_tunnel(&tunnels, OWNER).await?;
            let at = |method| client.request(method, ["accounts", ACCOUNT, "cfd_tunnel", &recorded.identity.id, "configurations"]);
            let stated = held.iter().map(|(host, path, port)| json!({ "hostname": host, "path": path, "service": origin(*port), "originRequest": { "connectTimeout": 10 } }));
            let last = if held.is_empty() { UNROUTED } else { "http_status:503" };
            let before = stated.chain([json!({ "service": last })]).collect::<Vec<_>>();
            if !held.is_empty() {
                client.write::<Value>(at(Method::PUT)?.json(&json!({ "config": { "ingress": before, "warp-routing": { "enabled": true } } }))).await?;
            }

            let spelled = change.iter().map(|(name, port)| (if *name == "*" { "*".to_owned() } else { format!("{}.", name.to_uppercase()) }, *port));
            supplier.change(&recorded, &routes(spelled)?, Uuid::from_u128(8)).await?;
            let written = client.read::<Value>(at(Method::GET)?).await?;
            let after = written.pointer("/config/ingress").and_then(Value::as_array).unwrap_or(&before);
            let Tunnel { routes, path_routes, .. } = supplier.require(&recorded).await?.observed;
            let observed = routes.unwrap_or_default();
            let is_hidden = |at: usize, rule: &Value| after.iter().take(at).any(|earlier| matches_all_paths(earlier) && covers(hostname(earlier), hostname(rule)));
            let narrowed = after.iter().enumerate().filter(|(at, rule)| !matches_all_paths(rule) && !is_hidden(*at, rule));
            let narrowed = narrowed.map(|(_, rule)| json!({ "hostname": hostname(rule), "path": rule["path"], "origin": rule["service"] })).collect::<Vec<_>>();
            assert_eq!(serde_json::to_value(path_routes)?, Value::from(narrowed), "rules for a part of a hostname in {after:?}");
            for &host in HOSTS {
                let visitor = host.replace('*', "new");
                let withdrawn = |rule: &&Value| matches_all_paths(rule) && change.get(hostname(rule)) == Some(&None);
                let existing = first_route(before.iter().filter(|rule| !withdrawn(rule)), &visitor);
                let added = change.iter().filter_map(|(name, port)| Some((*name, origin((*port)?)))).filter(|(name, _)| covers(name, &visitor));
                let narrowest = existing.into_iter().chain(added).max_by_key(|(name, _)| (name.starts_with(char::is_alphanumeric), name.len()));
                let reached = first_route(after, &visitor);
                assert_eq!(reached.as_ref().map(|(_, service)| service.as_str()), Some(narrowest.as_ref().map_or(UNROUTED, |(_, service)| service.as_str())), "{visitor} in {after:?}");
                let is_stated = after.iter().any(|rule| matches_all_paths(rule) && hostname(rule) == host && (host != "*" || rule["service"] != UNROUTED));
                let answering = reached.filter(|_| is_stated).map(|(_, service)| service);
                assert_eq!(observed.get(host), answering.as_ref(), "the origin of {host} in {after:?}");
            }
            let unchanged = |rules: &[Value]| rules.iter().filter(|rule| !matches_all_paths(rule) || !change.contains_key(hostname(rule))).cloned().collect::<Vec<_>>();
            assert_eq!((unchanged(after), written.pointer("/config/warp-routing/enabled").and_then(Value::as_bool)), (unchanged(&before), (!held.is_empty()).then_some(true)));
            let had_options = |rule: &&Value| held.iter().any(|(host, path, _)| path.is_empty() && rule["hostname"] == *host);
            assert!(after.iter().filter(had_options).all(|rule| rule.pointer("/originRequest/connectTimeout") == Some(&json!(10))), "a route keeps its options: {after:?}");
            Ok(())
        };
        Ok(TestRunner::default().run(&drawn, |(rules, change)| runtime.block_on(routed(rules, change)).map_err(|error| TestCaseError::fail(error.to_string())))?)
    })
}

#[rstest]
#[case::one_name_in_two_spellings(&[("API.example.com", Some("http://10.0.0.7:8000")), ("api.example.com.", None)], true)]
#[case::an_origin_with_a_path(&[("api.example.com", Some("http://10.0.0.7:8000/api"))], true)]
#[case::an_address(&[("192.0.2.1", None)], true)]
#[case::a_wildcard_inside(&[("v1.*.example.com", None)], true)]
#[case::no_name(&[("", None)], true)]
#[case::sockets_and_every_other_name(&[("api.example.com", Some("unix:/run/api.sock")), ("*", Some("unix+tls:/run/shop.sock"))], false)]
fn routes_take_one_change_per_hostname_and_origins_without_a_path(#[case] changes: &[(&str, Option<&str>)], #[case] is_refused: bool) -> Outcome {
    let changes = changes.iter().map(|(host, origin)| Ok((host, origin.map(str::parse::<Url>).transpose()?))).collect::<Result<Vec<_>, url::ParseError>>()?;
    let refusal = Routes::new(changes).err().and_then(|error| error.refusal());
    assert_eq!(refusal.as_ref().map(discriminant), is_refused.then(|| discriminant(&Refusal::Invalid(""))), "{refusal:?}");
    Ok(())
}

// --- [CONNECTORS]

#[rstest]
#[case::each_condition_in_turn(&[Look::Silent, Look::Unconnected, Look::Behind, Look::Disconnected, Look::Joined], None)]
#[case::it_restarts_between_two_answers(&[Look::Restarted, Look::Joined], None)]
#[case::another_writer_kept_the_route(&[Look::Extended], None)]
#[case::another_writer_replaced_it(&[Look::Replaced, Look::Republished], Some(Refusal::State("")))]
#[case::deleted_meanwhile(&[Look::Behind, Look::Deleted, Look::Joined], Some(Refusal::Absent))]
#[case::its_container_is_gone(&[Look::Silent, Look::Gone, Look::Joined], Some(Refusal::Replaced))]
#[case::it_never_follows(&[Look::Behind], Some(Refusal::State("")))]
#[case::disconnected_for_good(&[Look::Disconnected], Some(Refusal::State("")))]
fn a_connector_joins_with_the_current_routes_whatever_others_run(#[case] looks: &'static [Look], #[case] expected: Option<Refusal>) -> Outcome {
    let (api, connections) = TunnelApi::new([(DEAD, 4)]);
    online(api, async |_| {
        let (_, tunnels) = tunnel_client().await?;
        let supplier: &dyn Supplier<Tunnel> = &tunnels;
        let held = create_tunnel(&tunnels, OWNER).await?;
        let (shop, moved, other) = (routes([("shop.example.com", Some(8000))])?, routes([("shop.example.com", Some(8001))])?, routes([("api.example.com", Some(8001))])?);
        supplier.settle(&held, &shop, OWNER, Duration::from_mins(1)).await?;
        let (remaining, current, former) = (RefCell::new(looks.iter().copied()), Cell::new(Look::Silent), Cell::new(""));
        let enact = async |look: Look| -> Result<(), ProviderError> {
            connections.lock().insert(STARTED, if matches!(look, Look::Disconnected) { 0 } else { 4 });
            match look {
                Look::Extended => supplier.change(&held, &other, OWNER).await.map(drop),
                Look::Replaced => supplier.change(&held, &moved, OWNER).await.map(drop),
                Look::Republished => supplier.change(&held, &shop, OWNER).await.map(drop),
                Look::Deleted => supplier.remove(&held, OWNER).await.map(drop),
                _ => Ok(()),
            }
        };
        let ask = async |path: &'static str| -> Result<Option<Vec<u8>>, ProviderError> {
            let is_answered = former.replace(path) == "/config";
            if path == "/ready" && !is_answered {
                let next = remaining.borrow_mut().next().unwrap_or_else(|| current.get());
                current.set(next);
                enact(next).await?;
            }
            let answer = match (path, current.get()) {
                (_, Look::Silent) => return Ok(None),
                (_, Look::Gone) => return Err(Provider::Cloudflare.refuse("the container", Refusal::Replaced)),
                ("/ready", Look::Unconnected) => json!({ "status": 503, "readyConnections": 0, "connectorId": STARTED }),
                ("/ready", Look::Restarted) if !is_answered => json!({ "status": 200, "readyConnections": 4, "connectorId": DEAD }),
                ("/ready", _) => json!({ "status": 200, "readyConnections": 4, "connectorId": STARTED }),
                (_, look) => {
                    let version = supplier.recorded(&held).await?.and_then(|tunnel| tunnel.revision?.parse::<i64>().ok()).unwrap_or_default();
                    json!({ "version": version - i64::from(matches!(look, Look::Behind)), "config": {} })
                }
            };
            Ok(Some(answer.to_string().into_bytes()))
        };
        let (joined, refusal) = match tunnels.confirm(&held, &shop, ask, Duration::from_mins(5)).await {
            Ok(connector) => (Some(connector), None),
            Err(error) => (None, Some(error.refusal().ok_or(error)?)),
        };
        assert_eq!((joined, refusal.as_ref().map(discriminant)), (expected.is_none().then_some(STARTED), expected.as_ref().map(discriminant)), "{looks:?} ended with {refusal:?}");
        Ok(())
    })
}

#[test]
fn a_lost_connector_leaves_alone() -> Outcome {
    online(TunnelApi::new([(STARTED, 4), (DEAD, 4)]).0, async |internet| {
        let (_, tunnels) = tunnel_client().await?;
        let held = create_tunnel(&tunnels, OWNER).await?;
        internet.written();
        let foreign = tunnels.disconnect(&ObjectReference { owner: Some(LOCAL), ..held.clone() }, DEAD).await.err().and_then(|error| error.refusal());
        assert_eq!((foreign, internet.written()), (Some(Refusal::Foreign), 0), "the tunnel of another owner");
        for _ in 0..2 {
            tunnels.disconnect(&held, DEAD).await?;
        }
        let left = tunnels.replicas(&held).await?.into_iter().map(|replica| (replica.id, replica.connections)).collect::<Vec<_>>();
        assert_eq!(left, [(STARTED, 4)], "the other connector stays");

        (&tunnels as &dyn Supplier<Tunnel>).remove(&held, OWNER).await?;
        internet.written();
        tunnels.disconnect(&held, STARTED).await?;
        assert_eq!(internet.written(), 0, "a deleted tunnel has no connector");
        Ok(())
    })
}

#[test]
fn a_new_token_replaces_the_one_a_former_host_still_has() -> Outcome {
    online(TunnelApi::new([]).0, async |internet| {
        let (_, tunnels) = tunnel_client().await?;
        let held = create_tunnel(&tunnels, OWNER).await?;
        let token = async || -> Result<Option<String>, ProviderError> {
            Ok(tunnels.connector(&held, RunParameters { .. }).await?.environment.get("TUNNEL_TOKEN").map(|token| token.expose_secret().to_owned()))
        };
        internet.written();
        let foreign = tunnels.rotate_token(&ObjectReference { owner: Some(LOCAL), ..held.clone() }).await.err().and_then(|error| error.refusal());
        assert_eq!((foreign, internet.written()), (Some(Refusal::Foreign), 0), "the tunnel of another owner");
        let former = token().await?;
        tunnels.rotate_token(&held).await?;
        let present = token().await?;
        assert!(former.is_some() && present.is_some() && former != present, "{former:?} still opens the tunnel");
        Ok(())
    })
}

// --- [CERTIFICATES]

#[rstest]
#[case::the_zone("example.com.", Listed::Denied, Listed::Denied, None)]
#[case::every_name_one_label_below("*.Example.com", Listed::Denied, Listed::Denied, None)]
#[case::a_pack_before_unreadable_uploads("v1.shop.example.com", Listed::Certificates(&[("*.shop.example.com", "active")]), Listed::Denied, None)]
#[case::an_upload("v1.shop.example.com", Listed::Certificates(&[]), Listed::Certificates(&[("*.SHOP.EXAMPLE.COM", "active")]), None)]
#[case::one_label_too_deep("v2.v1.shop.example.com", Listed::Certificates(&[("*.shop.example.com", "active")]), Listed::Certificates(&[]), Some(StatusCode::OK))]
#[case::a_pack_that_is_not_active_yet("v1.shop.example.com", Listed::Certificates(&[("v1.shop.example.com", "pending_validation")]), Listed::Certificates(&[]), Some(StatusCode::OK))]
#[case::uploads_the_token_may_not_read("v1.shop.example.com", Listed::Certificates(&[]), Listed::Denied, Some(StatusCode::FORBIDDEN))]
fn a_deep_hostname_needs_an_active_certificate(#[case] host: &str, #[case] packs: Listed, #[case] uploaded: Listed, #[case] expected: Option<StatusCode>) -> Outcome {
    online(Certificates { packs, uploaded }, async |_| {
        let refused = match check_certificate(&Client::connect("token")?, ("shop", "example.com"), host).await {
            Ok(()) => None,
            Err(ProviderError::Refused { refusal: Refusal::Unsupported(_), .. }) => Some(StatusCode::OK),
            Err(ProviderError::Unread { source, .. }) => Some(source.status().ok_or("the failed read holds no status")?),
            Err(error) => return Err(error.into()),
        };
        assert_eq!(refused, expected, "{host} beside {packs:?} and {uploaded:?}");
        Ok(())
    })
}

// --- [CACHE_RULES]

#[test]
fn the_first_cache_rule_of_a_zone_is_written_once() -> Outcome {
    online(Rulesets(Shelf::cloudflare(|_| {})), async |internet| {
        let client = Client::connect("token")?;
        let rules = CacheRules::new(client.clone(), "shop".to_owned());
        rules.withdraw("api.example.com", OWNER).await?;
        assert_eq!(internet.written(), 0, "a zone without rules has none to withdraw");
        let entrypoint = ["zones", "shop", "rulesets", "phases", "http_request_cache_settings", "entrypoint"];
        converges(internet, async || Ok(()), async |()| Ok(rules.respect_origin("api.example.com", OWNER).await?), async |()| Ok(client.read::<Value>(client.request(Method::GET, entrypoint)?).await?))
            .await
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
        let settings = ["/enabled", "/action_parameters/edge_ttl/mode", "/description", "/action_parameters/origin_cache_control"].map(|field| last.pointer(field).cloned().unwrap_or_default());
        let expected = [json!(true), json!("bypass_by_default"), json!(format!("keep until May owning-request={OWNER}")), Value::Null];
        assert_eq!((others.len(), settings), (2, expected), "it decides over a later rule, keeps a team's words and asks for nothing a standard zone lacks: {rows:?}");

        internet.written();
        rules.withdraw("api.example.com", Uuid::from_u128(8)).await?;
        assert_eq!(internet.written(), 0, "another owner has no rule here");
        rules.withdraw("api.example.com", OWNER).await?;
        assert_eq!(read_rules().await?, others, "the rules of others stay");
        Ok(())
    })
}

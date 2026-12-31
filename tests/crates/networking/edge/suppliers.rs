#![cfg(target_os = "linux")]
#![feature(default_field_values)]

use core::cell::{Cell, RefCell};
use core::mem::discriminant;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::{io::ErrorKind, sync::Arc};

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
use zirbana_accounts::{Identity, ObjectReference, Owner, Provider, ProviderError, Refusal, Supplier};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Objects, Outcome, Shelf, bought, connected, converges, keeps_the_contract, online};
use zirbana_edge::{Route, Routes, RunParameters, Tunnel, Tunnels, Zone};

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

#[derive(Debug, Clone, Copy)]
enum Listed {
    Denied,
    Certificates(&'static [(&'static str, &'static str)]),
}

fn tunnel_inventory() -> Shelf {
    Shelf::cloudflare(|objects| {
        objects.stock("cfd_tunnel", &format!("accounts/{ACCOUNT}/cfd_tunnel/other"), &json!({ "id": "other" }));
        objects.stock("cfd_tunnel", &format!("accounts/{ACCOUNT}/cfd_tunnel/local"), &json!({ "id": "local", "name": Owner::name("tunnel", LOCAL), "config_src": "local" }));
    })
}

async fn opened(client: Client) -> Result<Tunnels, ProviderError> { Tunnels::open(Account { client, id: Some(ACCOUNT.to_owned()) }).await }

async fn create_tunnel(tunnels: &Tunnels) -> Outcome<ObjectReference> { Ok(ObjectReference::new::<Tunnel>(bought::<Tunnel>(tunnels, (), OWNER).await?.identity, Some(OWNER))) }

fn with_tunnel(cloud: impl Cloud + 'static, run: impl AsyncFnOnce(&Internet, &Tunnels, &ObjectReference) -> Outcome) -> Outcome {
    online(cloud, async |internet| {
        let tunnels = opened(Client::connect("token")?).await?;
        run(internet, &tunnels, &create_tunnel(&tunnels).await?).await
    })
}

fn connect(objects: &mut Objects, tunnel: &ObjectReference, connector: Uuid) {
    objects.stock("connections", &format!("accounts/{ACCOUNT}/cfd_tunnel/{}/connections/{connector}", tunnel.identity.id), &json!({ "id": connector }));
}

fn zone() -> Result<Zone, ProviderError> { Ok(Zone { client: Client::connect("token")?, id: "shop".to_owned(), apex: "example.com".to_owned() }) }

fn origin(port: u16) -> String { format!("http://10.0.0.7:{port}") }

fn published<const COUNT: usize>(routes: [(&str, u16); COUNT]) -> BTreeSet<Route> { routes.map(|(hostname, port)| Route { hostname: hostname.to_owned(), path: None, origin: origin(port) }).into() }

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
        let client = Client::connect("token")?;
        let (tunnels, opened_again) = (opened(client.clone()).await?, opened(client).await?);
        let (supplier, other): (&dyn Supplier<Tunnel>, &dyn Supplier<Tunnel>) = (&tunnels, &opened_again);
        keeps_the_contract::<Tunnel, _>(internet, &tunnels, async || Ok(()), |()| ()).await?;
        let (shop, old) = (routes([("shop.example.com", Some(8000))])?, routes([("old.example.com", Some(8001))])?);
        let next = routes([("api.example.com", Some(8002)), ("old.example.com", None)])?;
        let read_routes = async |held: &ObjectReference| -> Outcome<Option<BTreeSet<Route>>> { Ok(supplier.require(held).await?.observed.routes) };
        let routed = async || -> Outcome<ObjectReference> {
            let held = create_tunnel(&tunnels).await?;
            let (first, second) = join(supplier.change(&held, &shop, Uuid::from_u128(8)), other.change(&held, &old, Uuid::from_u128(9))).await;
            first.and(second)?;
            assert_eq!(read_routes(&held).await?, Some(published([("old.example.com", 8001), ("shop.example.com", 8000)])), "both changes stay");
            Ok(held)
        };
        converges(internet, routed, async |held| Ok(supplier.change(held, &next, Uuid::from_u128(10)).await.map(drop)?), read_routes).await
    })
}

#[rstest]
#[case::another_route(Some(("api.example.com", 8001)), true)]
#[case::the_same_route(None, false)]
fn a_change_of_another_program_is_replaced_and_reported(#[case] other: Option<(&'static str, u16)>, #[case] is_lost: bool) -> Outcome {
    let config = |(host, port): (&str, u16)| Bytes::from(json!({ "config": { "ingress": [{ "hostname": host, "service": origin(port) }, { "service": UNROUTED }] } }).to_string());
    let contested = tunnel_inventory().preceded(usize::MAX, move |request| (request.method() == Method::PUT).then(|| request.clone().map(|body| other.map_or(body, config))));
    with_tunnel(contested, async |_, tunnels, held| {
        let supplier: &dyn Supplier<Tunnel> = tunnels;
        let error = supplier.change(held, &routes([("shop.example.com", Some(8000))])?, OWNER).await.err();
        let current = supplier.require(held).await?.observed.routes;
        let reported = error.as_ref().map(|error| (error.refusal().as_ref().map(discriminant), error.is_rejected()));
        let expected = is_lost.then(|| (Some(discriminant(&Refusal::State(""))), false));
        assert_eq!((reported, current), (expected, Some(published([("shop.example.com", 8000)]))), "{error:?}");
        Ok(())
    })
}

#[test]
fn a_locally_configured_tunnel_keeps_its_routes() -> Outcome {
    online(tunnel_inventory(), async |internet| {
        let supplier: &dyn Supplier<Tunnel> = &opened(Client::connect("token")?).await?;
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
            let client = Client::connect("token")?;
            let tunnels = opened(client.clone()).await?;
            let (supplier, recorded): (&dyn Supplier<Tunnel>, _) = (&tunnels, create_tunnel(&tunnels).await?);
            let place = ["accounts", ACCOUNT, "cfd_tunnel", &recorded.identity.id, "configurations"];
            let stated = held.iter().map(|(host, path, port)| json!({ "hostname": host, "path": path, "service": origin(*port), "originRequest": { "connectTimeout": 10 } }));
            let last = if held.is_empty() { UNROUTED } else { "http_status:503" };
            let before = stated.chain([json!({ "service": last })]).collect::<Vec<_>>();
            if !held.is_empty() {
                client.submit(Method::PUT, place, Some(&json!({ "config": { "ingress": before, "warp-routing": { "enabled": true } } }))).await?;
            }

            let spelled = change.iter().map(|(name, port)| (if *name == "*" { "*".to_owned() } else { format!("{}.", name.to_uppercase()) }, *port));
            supplier.change(&recorded, &routes(spelled)?, Uuid::from_u128(8)).await?;
            let written = client.get::<Value>(place, &[]).await?;
            let after = written.pointer("/config/ingress").and_then(Value::as_array).unwrap_or(&before);
            let observed = supplier.require(&recorded).await?.observed;
            let is_hidden = |at: usize, rule: &Value| after.iter().take(at).any(|earlier| matches_all_paths(earlier) && covers(hostname(earlier), hostname(rule)));
            let narrowed = after.iter().enumerate().filter(|(at, rule)| !matches_all_paths(rule) && !is_hidden(*at, rule));
            let text = |rule: &Value, field: &str| rule[field].as_str().unwrap_or_default().to_owned();
            let narrowed = narrowed.map(|(_, rule)| Route { hostname: hostname(rule).to_owned(), path: Some(text(rule, "path")), origin: text(rule, "service") });
            let partial = observed.routes.iter().flatten().filter(|route| route.path.is_some()).cloned().collect::<BTreeSet<_>>();
            assert_eq!(partial, narrowed.collect::<BTreeSet<_>>(), "rules for a part of a hostname in {after:?}");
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
                assert_eq!(observed.origin(host), answering.as_deref(), "the origin of {host} in {after:?}");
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
    let shelf = Arc::new(tunnel_inventory());
    with_tunnel(Arc::clone(&shelf), async |_, tunnels, held| {
        let supplier: &dyn Supplier<Tunnel> = tunnels;
        let (shop, moved, other) = (routes([("shop.example.com", Some(8000))])?, routes([("shop.example.com", Some(8001))])?, routes([("api.example.com", Some(8001))])?);
        shelf.change(|objects| connect(objects, held, DEAD));
        supplier.settle(held, &shop, OWNER, Duration::from_mins(1)).await?;
        let (remaining, current, former) = (RefCell::new(looks.iter().copied()), Cell::new(Look::Silent), Cell::new(""));
        let enact = async |look: Look| -> Result<(), ProviderError> {
            shelf.change(|objects| connect(objects, held, STARTED));
            match look {
                Look::Disconnected => tunnels.disconnect(held, STARTED).await,
                Look::Extended => supplier.change(held, &other, OWNER).await.map(drop),
                Look::Replaced => supplier.change(held, &moved, OWNER).await.map(drop),
                Look::Republished => supplier.change(held, &shop, OWNER).await.map(drop),
                Look::Deleted => supplier.remove(held, OWNER).await.map(drop),
                Look::Silent | Look::Gone | Look::Unconnected | Look::Behind | Look::Restarted | Look::Joined => Ok(()),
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
                    let version = supplier.recorded(held).await?.and_then(|tunnel| tunnel.revision?.parse::<i64>().ok()).unwrap_or_default();
                    json!({ "version": version - i64::from(matches!(look, Look::Behind)), "config": {} })
                }
            };
            Ok(Some(answer.to_string().into_bytes()))
        };
        let (joined, refusal) = match tunnels.confirm(held, &shop, ask, Duration::from_mins(5)).await {
            Ok(connector) => (Some(connector), None),
            Err(error) => (None, Some(error.refusal().ok_or(error)?)),
        };
        assert_eq!((joined, refusal.as_ref().map(discriminant)), (expected.is_none().then_some(STARTED), expected.as_ref().map(discriminant)), "{looks:?} ended with {refusal:?}");
        Ok(())
    })
}

#[test]
fn a_lost_connector_leaves_alone() -> Outcome {
    let shelf = Arc::new(tunnel_inventory());
    with_tunnel(Arc::clone(&shelf), async |internet, tunnels, held| {
        shelf.change(|objects| [STARTED, DEAD].into_iter().for_each(|connector| connect(objects, held, connector)));
        internet.written();
        let foreign = tunnels.disconnect(&ObjectReference { owner: Some(LOCAL), ..held.clone() }, DEAD).await.err().and_then(|error| error.refusal());
        assert_eq!((foreign, internet.written()), (Some(Refusal::Foreign), 0), "the tunnel of another owner");
        for _ in 0..2 {
            tunnels.disconnect(held, DEAD).await?;
        }
        assert_eq!(tunnels.replicas(held).await?.into_iter().map(|replica| replica.id).collect::<Vec<_>>(), [STARTED], "the other connector stays");

        (tunnels as &dyn Supplier<Tunnel>).remove(held, OWNER).await?;
        internet.written();
        tunnels.disconnect(held, STARTED).await?;
        assert_eq!(internet.written(), 0, "a deleted tunnel has no connector");
        Ok(())
    })
}

#[test]
fn a_new_token_replaces_the_one_a_former_host_still_has() -> Outcome {
    with_tunnel(tunnel_inventory(), async |internet, tunnels, held| {
        let token = async || -> Result<Option<String>, ProviderError> {
            Ok(tunnels.connector(held, RunParameters { .. }).await?.environment.get("TUNNEL_TOKEN").map(|token| token.expose_secret().to_owned()))
        };
        internet.written();
        let foreign = tunnels.rotate_token(&ObjectReference { owner: Some(LOCAL), ..held.clone() }).await.err().and_then(|error| error.refusal());
        assert_eq!((foreign, internet.written()), (Some(Refusal::Foreign), 0), "the tunnel of another owner");
        let former = token().await?;
        tunnels.rotate_token(held).await?;
        let present = token().await?;
        assert!(former.is_some() && present.is_some() && former != present, "{former:?} still opens the tunnel");
        Ok(())
    })
}

// --- [CERTIFICATES]

#[rstest]
#[case::the_zone("example.com.", Listed::Denied, Listed::Denied, Ok(()))]
#[case::every_name_one_label_below("*.Example.com", Listed::Denied, Listed::Denied, Ok(()))]
#[case::a_pack_before_unreadable_uploads("v1.shop.example.com", Listed::Certificates(&[("*.shop.example.com", "active")]), Listed::Denied, Ok(()))]
#[case::an_upload("v1.shop.example.com", Listed::Certificates(&[]), Listed::Certificates(&[("*.SHOP.EXAMPLE.COM", "active")]), Ok(()))]
#[case::one_label_too_deep("v2.v1.shop.example.com", Listed::Certificates(&[("*.shop.example.com", "active")]), Listed::Certificates(&[]), Err(ErrorKind::Unsupported))]
#[case::a_pack_that_is_not_active_yet("v1.shop.example.com", Listed::Certificates(&[("v1.shop.example.com", "pending_validation")]), Listed::Certificates(&[]), Err(ErrorKind::Unsupported))]
#[case::uploads_the_token_may_not_read("v1.shop.example.com", Listed::Certificates(&[]), Listed::Denied, Err(ErrorKind::PermissionDenied))]
fn a_deep_hostname_needs_an_active_certificate(#[case] host: &str, #[case] packs: Listed, #[case] uploaded: Listed, #[case] expected: Result<(), ErrorKind>) -> Outcome {
    let shelf = Shelf::cloudflare(move |objects| {
        for (kind, place, listed) in [("certificate_packs", "zones/shop/ssl/certificate_packs", packs), ("custom_certificates", "zones/shop/custom_certificates", uploaded)] {
            match listed {
                Listed::Denied => objects.hide(place, StatusCode::FORBIDDEN),
                Listed::Certificates(certificates) =>
                    for (name, status) in certificates {
                        objects.stock(kind, &format!("{place}/{name}"), &json!({ "hosts": [name], "status": status }));
                    },
            }
        }
    });
    online(shelf, async |_| {
        let checked = zone()?.check_certificate(host).await;
        assert_eq!(checked.as_ref().copied().map_err(ProviderError::kind), expected, "{checked:?}");
        Ok(())
    })
}

// --- [CACHE_RULES]

#[test]
fn the_first_cache_rule_of_a_zone_is_written_once() -> Outcome {
    online(Shelf::cloudflare(|_| ()), async |internet| {
        let zone = zone()?;
        zone.withdraw("api.example.com", OWNER).await?;
        assert_eq!(internet.written(), 0, "a zone without rules has none to withdraw");
        let entrypoint = ["zones", "shop", "rulesets", "phases", "http_request_cache_settings", "entrypoint"];
        converges(internet, async || Ok(()), async |()| Ok(zone.respect_origin("api.example.com", OWNER).await?), async |()| Ok(zone.client.get::<Value>(entrypoint, &[]).await?)).await
    })
}

#[test]
fn restoring_a_cache_rule_preserves_its_description_and_other_rules() -> Outcome {
    let shelf = Shelf::cloudflare(|objects| {
        let rule = json!({ "id": "other", "ref": "other", "expression": "http.host eq \"api.example.com\"", "action": "set_cache_settings", "action_parameters": { "cache": false }, "enabled": true });
        objects.stock("rulesets", "zones/shop/rulesets/held", &json!({ "id": "held", "rules": [rule] }));
    });
    online(shelf, async |internet| {
        let zone = zone()?;
        let held = ["zones", "shop", "rulesets", "held"];
        let read_rules = async || -> Outcome<Vec<Value>> { Ok(zone.client.get::<Value>(held, &[]).await?.get("rules").and_then(Value::as_array).cloned().unwrap_or_default()) };
        let edited = async || -> Outcome {
            zone.respect_origin("api.example.com", OWNER).await?;
            let rule = read_rules().await?.pop().ok_or("the rule is missing")?;
            let id = rule.get("id").and_then(Value::as_str).ok_or("missing rule ID")?;
            let disabled = json!({
                "ref": rule.get("ref"), "expression": rule.get("expression"), "action": rule.get("action"), "action_parameters": { "cache": false }, "enabled": false,
                "description": format!("keep owning-request={OWNER} until May")
            });
            zone.client.submit(Method::PATCH, held.into_iter().chain(["rules", id]), Some(&disabled)).await?;
            let later =
                json!({ "ref": "later", "expression": "true", "action": "set_cache_settings", "action_parameters": { "edge_ttl": { "mode": "override_origin", "default": 60 } }, "enabled": true });
            zone.client.submit(Method::POST, held.into_iter().chain(["rules"]), Some(&later)).await?;
            Ok(())
        };
        converges(internet, edited, async |()| Ok(zone.respect_origin("api.example.com", OWNER).await?), async |()| read_rules().await).await?;
        let rows = read_rules().await?;
        let (last, others) = rows.split_last().ok_or("the rule is missing")?;
        let settings = ["/enabled", "/action_parameters/edge_ttl/mode", "/description", "/action_parameters/origin_cache_control"].map(|field| last.pointer(field).cloned().unwrap_or_default());
        let expected = [json!(true), json!("bypass_by_default"), json!(format!("keep until May owning-request={OWNER}")), Value::Null];
        assert_eq!((others.len(), settings), (2, expected), "it decides over a later rule, keeps a team's words and asks for nothing a standard zone lacks: {rows:?}");

        internet.written();
        zone.withdraw("api.example.com", Uuid::from_u128(8)).await?;
        assert_eq!(internet.written(), 0, "another owner has no rule here");
        zone.withdraw("api.example.com", OWNER).await?;
        assert_eq!(read_rules().await?, others, "the rules of others stay");
        Ok(())
    })
}

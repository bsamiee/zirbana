#![cfg(target_os = "linux")]
#![feature(default_field_values)]

use core::cell::Cell;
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
use zirbana_accounts::cloudflare::Account;
use zirbana_accounts::{Identity, ObjectReference, Owner, ProviderError, Refusal, Supplier};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Objects, Outcome, Shelf, bought, connected, converges, keeps_the_contract, online};
use zirbana_edge::{Route, Routes, RunParameters, Tunnel, Tunnels, Zone};

// --- [VALUES] --------------------------------------------------------------------------

const ACCOUNT: &str = "00000000000000000000000000000004";

const OWNER: Uuid = Uuid::from_u128(7);
const LOCAL: Uuid = Uuid::from_u128(9);
const STARTED: Uuid = Uuid::from_u128(11);
const DEAD: Uuid = Uuid::from_u128(12);

const UNROUTED: &str = "http_status:404";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Connector {
    is_silent: bool = false,
    former: Uuid = STARTED,
    connections: u8 = 4,
    versions_behind: i64 = 0,
    is_counted: bool = true,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn read(rules: &[Value]) -> Vec<Route> {
    let text = |rule: &Value, field: &str| rule[field].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
    rules.iter().map(|rule| Route { hostname: text(rule, "hostname").unwrap_or_else(|| "*".to_owned()), path: text(rule, "path"), origin: text(rule, "service").unwrap_or_default() }).collect()
}

fn covers(name: &str, visitor: &str) -> bool { name == visitor || name.strip_prefix('*').is_some_and(|suffix| visitor.ends_with(suffix)) }
fn reached<'rules>(rules: impl IntoIterator<Item = &'rules Route>, visitor: &str) -> Option<&'rules Route> { rules.into_iter().find(|rule| rule.path.is_none() && covers(&rule.hostname, visitor)) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn account() -> Result<Account, ProviderError> { Ok(Account { id: Some(ACCOUNT.to_owned()), ..Account::connect("token")? }) }
fn zone() -> Result<Zone, ProviderError> { Ok(Zone { account: account()?, id: "shop".to_owned(), apex: "example.com".to_owned() }) }

// --- [TUNNELS]

fn tunnel_inventory() -> Shelf {
    Shelf::cloudflare(|objects| {
        objects.stock(&format!("accounts/{ACCOUNT}/cfd_tunnel/other"), &json!({ "id": "other" }));
        objects.stock(&format!("accounts/{ACCOUNT}/cfd_tunnel/local"), &json!({ "id": "local", "name": Owner::name("tunnel", LOCAL), "config_src": "local" }));
    })
}

async fn create_tunnel(tunnels: &Tunnels) -> Outcome<ObjectReference> { Ok(ObjectReference::new::<Tunnel>(bought::<Tunnel>(tunnels, (), OWNER).await?.identity, Some(OWNER))) }

fn with_tunnel(cloud: impl Cloud + 'static, run: impl AsyncFnOnce(&Internet, &Tunnels, &ObjectReference) -> Outcome) -> Outcome {
    online(cloud, async |internet| {
        let tunnels = Tunnels::open(account()?).await?;
        run(internet, &tunnels, &create_tunnel(&tunnels).await?).await
    })
}

// --- [ROUTES]

fn origin(port: u16) -> String { format!("http://10.0.0.7:{port}") }
fn route(hostname: &str, port: u16) -> Route { Route { hostname: hostname.to_owned(), path: None, origin: origin(port) } }

fn routes<Host: AsRef<str>>(changes: impl IntoIterator<Item = (Host, Option<u16>)>) -> Outcome<Routes> {
    let changes = changes.into_iter().map(|(host, port)| Ok((host, port.map(|port| origin(port).parse()).transpose()?))).collect::<Result<Vec<_>, url::ParseError>>()?;
    Ok(Routes::new(changes)?)
}

// --- [CONNECTORS]

fn connect(objects: &mut Objects, tunnel: &ObjectReference, connector: Uuid, is_counted: bool) {
    let place = format!("accounts/{ACCOUNT}/cfd_tunnel/{}/connections/{connector}", tunnel.identity.id);
    objects.stock(&place, &if is_counted { json!({ "id": connector }) } else { json!({ "id": connector, "conns": [] }) });
}

async fn confirmed(shelf: &Shelf, tunnels: &Tunnels, held: &ObjectReference, routes: &Routes, connector: impl Fn(usize) -> Connector) -> Result<Uuid, ProviderError> {
    let (looks, asked) = (Cell::new(0), Cell::new(""));
    let ask = async |path: &'static str| -> Result<Option<Vec<u8>>, ProviderError> {
        let is_first = asked.replace(path) != "/config" && path == "/ready";
        looks.update(|count| count + usize::from(is_first));
        let Connector { is_silent, former, connections, versions_behind, is_counted } = connector(looks.get());
        shelf.change(|objects| connect(objects, held, STARTED, is_counted));
        let answer = match path {
            _ if is_silent => return Ok(None),
            "/config" => {
                let version = (tunnels as &dyn Supplier<Tunnel>).recorded(held).await?.and_then(|tunnel| tunnel.revision?.parse::<i64>().ok()).unwrap_or_default();
                json!({ "version": version - versions_behind, "config": {} })
            }
            _ => json!({ "status": 200, "readyConnections": connections, "connectorId": if is_first { former } else { STARTED } }),
        };
        Ok(Some(answer.to_string().into_bytes()))
    };
    tunnels.confirm(held, routes, ask, Duration::from_mins(5)).await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TUNNELS]

#[test]
fn concurrent_tunnel_changes_preserve_both_routes() -> Outcome {
    online(tunnel_inventory(), async |internet| {
        let account = account()?;
        let (tunnels, opened_again) = (Tunnels::open(account.clone()).await?, Tunnels::open(account).await?);
        let (supplier, other): (&dyn Supplier<Tunnel>, &dyn Supplier<Tunnel>) = (&tunnels, &opened_again);
        keeps_the_contract::<Tunnel, _>(internet, &tunnels, async || Ok(()), |()| ()).await?;
        let (shop, old) = (routes([("shop.example.com", Some(8000))])?, routes([("old.example.com", Some(8001))])?);
        let next = routes([("api.example.com", Some(8002)), ("old.example.com", None)])?;
        let read_routes = async |held: &ObjectReference| -> Outcome<Option<BTreeSet<Route>>> { Ok(supplier.require(held).await?.observed.routes) };
        let routed = async || -> Outcome<ObjectReference> {
            let held = create_tunnel(&tunnels).await?;
            let (first, second) = join(supplier.change(&held, &shop, Uuid::from_u128(8)), other.change(&held, &old, Uuid::from_u128(9))).await;
            first.and(second)?;
            assert_eq!(read_routes(&held).await?, Some([route("old.example.com", 8001), route("shop.example.com", 8000)].into()), "both changes stay");
            Ok(held)
        };
        converges(internet, routed, async |held| Ok(supplier.change(held, &next, Uuid::from_u128(10)).await.map(drop)?), read_routes).await
    })
}

#[test]
fn a_change_of_another_program_is_replaced_and_reported() -> Outcome {
    let rival = json!({ "config": { "ingress": [{ "hostname": "api.example.com", "service": origin(8001) }, { "service": UNROUTED }] } }).to_string();
    let contested = tunnel_inventory().preceded(usize::MAX, move |request| (request.method() == Method::PUT).then(|| request.clone().map(|_| Bytes::from(rival.clone()))));
    with_tunnel(contested, async |_, tunnels, held| {
        let supplier: &dyn Supplier<Tunnel> = tunnels;
        let error = supplier.change(held, &routes([("shop.example.com", Some(8000))])?, OWNER).await.err().ok_or("the lost change is not reported")?;
        assert_eq!((error.refusal().as_ref().map(discriminant), error.is_rejected()), (Some(discriminant(&Refusal::State(""))), false), "{error:?}");
        assert_eq!(supplier.require(held).await?.observed.routes, Some([route("shop.example.com", 8000)].into()));
        Ok(())
    })
}

#[test]
fn a_tunnel_of_another_owner_and_one_configured_where_it_runs_get_no_request() -> Outcome {
    with_tunnel(tunnel_inventory(), async |internet, tunnels, held| {
        let foreign = ObjectReference { owner: Some(LOCAL), ..held.clone() };
        let local = ObjectReference::new::<Tunnel>(Identity { id: "local".to_owned(), immutable: "local".to_owned() }, Some(LOCAL));
        internet.written();
        let changed = (tunnels as &dyn Supplier<Tunnel>).change(&local, &routes([("shop.example.com", Some(8000))])?, OWNER).await.map(drop);
        let refused = [tunnels.disconnect(&foreign, DEAD).await, tunnels.rotate_token(&foreign).await, changed].map(|answer| answer.err().and_then(|error| error.refusal()).as_ref().map(discriminant));
        assert_eq!((refused, internet.written()), ([Refusal::Foreign, Refusal::Foreign, Refusal::State("")].map(|refusal| Some(discriminant(&refusal))), 0));
        Ok(())
    })
}

#[test]
fn a_lost_host_leaves_a_tunnel_without_its_connector_and_with_a_former_token() -> Outcome {
    let shelf = Arc::new(tunnel_inventory());
    with_tunnel(Arc::clone(&shelf), async |internet, tunnels, held| {
        let token = async || tunnels.connector(held, RunParameters { .. }).await.map(|connector| connector.environment.get("TUNNEL_TOKEN").map(|token| token.expose_secret().to_owned()));
        shelf.change(|objects| [STARTED, DEAD].into_iter().for_each(|connector| connect(objects, held, connector, true)));
        for _ in 0..2 {
            tunnels.disconnect(held, DEAD).await?;
        }
        assert_eq!(tunnels.replicas(held).await?.into_iter().map(|replica| replica.id).collect::<Vec<_>>(), [STARTED], "the other connector stays");
        let former = token().await?.ok_or("a connector has a token")?;
        tunnels.rotate_token(held).await?;
        assert!(token().await?.is_some_and(|present| present != former), "{former} still opens the tunnel");

        (tunnels as &dyn Supplier<Tunnel>).remove(held, OWNER).await?;
        internet.written();
        tunnels.disconnect(held, STARTED).await?;
        assert_eq!(internet.written(), 0, "a deleted tunnel has no connector");
        Ok(())
    })
}

// --- [ROUTES]

#[rstest]
#[case::one_name_in_two_spellings(&[("API.example.com", Some("http://10.0.0.7:8000")), ("api.example.com.", None)], true)]
#[case::an_origin_with_a_path(&[("api.example.com", Some("http://10.0.0.7:8000/api"))], true)]
#[case::sockets_and_every_other_name(&[("api.example.com", Some("unix:/run/api.sock")), ("*", Some("unix+tls:/run/shop.sock"))], false)]
fn routes_take_one_change_per_hostname_and_origins_without_a_path(#[case] changes: &[(&str, Option<&str>)], #[case] is_refused: bool) -> Outcome {
    let changes = changes.iter().map(|(host, origin)| Ok((host, origin.map(str::parse::<Url>).transpose()?))).collect::<Result<Vec<_>, url::ParseError>>()?;
    let refusal = Routes::new(changes).err().and_then(|error| error.refusal());
    assert_eq!(refusal.as_ref().map(discriminant), is_refused.then(|| discriminant(&Refusal::Invalid(""))), "{refusal:?}");
    Ok(())
}

#[test]
fn route_changes_preserve_unrelated_rules_and_match_the_most_specific_hostname() -> Outcome {
    const HOSTS: &[&str] = &["shop.example.com", "api.example.com", "v1.api.example.com", "*.example.com", "*.api.example.com", "*.v1.api.example.com", "*"];
    let named = select(HOSTS.split_last().map_or(HOSTS, |(_, named)| named));
    let drawn = (vec((named, select(&["", "^/files"][..]), 8000_u16..8003), 0..6), btree_map(select(HOSTS), option::of(8000_u16..8003), 1..4));
    connected(tunnel_inventory(), |internet, runtime| {
        let routed = async |held: Vec<(&str, &str, u16)>, change: BTreeMap<&'static str, Option<u16>>| -> Outcome {
            internet.reset().await?;
            let account = account()?;
            let (tunnels, client) = (Tunnels::open(account.clone()).await?, account.client);
            let (supplier, recorded): (&dyn Supplier<Tunnel>, _) = (&tunnels, create_tunnel(&tunnels).await?);
            let place = ["accounts", ACCOUNT, "cfd_tunnel", &recorded.identity.id, "configurations"];
            let stated = held.iter().map(|(host, path, port)| json!({ "hostname": host, "path": path, "service": origin(*port), "originRequest": { "connectTimeout": 10 } }));
            let before = stated.chain([json!({ "service": if held.is_empty() { UNROUTED } else { "http_status:503" } })]).collect::<Vec<_>>();
            if !held.is_empty() {
                client.submit(Method::PUT, place, Some(&json!({ "config": { "ingress": before, "warp-routing": { "enabled": true } } }))).await?;
            }

            let spelled = change.iter().map(|(name, port)| (if *name == "*" { "*".to_owned() } else { format!("{}.", name.to_uppercase()) }, *port));
            supplier.change(&recorded, &routes(spelled)?, Uuid::from_u128(8)).await?;
            let written = client.get::<Value>(place, &[]).await?;
            let after = written.pointer("/config/ingress").and_then(Value::as_array).unwrap_or(&before);
            let observed = supplier.require(&recorded).await?.observed;
            let (former, current) = (read(&before), read(after));
            let left = former.iter().filter(|rule| rule.path.is_some() || change.get(&*rule.hostname) != Some(&None)).collect::<Vec<_>>();
            let added = change.iter().filter_map(|(name, port)| Some(route(name, (*port)?))).collect::<Vec<_>>();
            for &host in HOSTS {
                let visitor = host.replace('*', "new");
                let candidates = reached(left.iter().copied(), &visitor).into_iter().chain(added.iter().filter(|rule| covers(&rule.hostname, &visitor)));
                let narrowest = candidates.max_by_key(|rule| (!rule.hostname.starts_with('*'), rule.hostname.len()));
                let answering = reached(&current, &visitor);
                assert_eq!(answering.map(|rule| &*rule.origin), Some(narrowest.map_or(UNROUTED, |rule| &*rule.origin)), "{visitor} in {after:?}");
                let is_stated = current.iter().any(|rule| rule.path.is_none() && rule.hostname == host && (host != "*" || rule.origin != UNROUTED));
                assert_eq!(observed.origin(host), answering.filter(|_| is_stated).map(|rule| &*rule.origin), "the origin of {host} in {after:?}");
            }
            let partial = current.iter().enumerate().filter(|(at, rule)| rule.path.is_some() && reached(&current[..*at], &rule.hostname).is_none()).map(|(_, rule)| rule);
            assert_eq!(observed.routes.iter().flatten().filter(|rule| rule.path.is_some()).collect::<BTreeSet<_>>(), partial.collect::<BTreeSet<_>>(), "rules for a part of a hostname in {after:?}");
            let unchanged =
                |rules: &[Value]| rules.iter().zip(read(rules)).filter(|(_, rule)| rule.path.is_some() || !change.contains_key(&*rule.hostname)).map(|(rule, _)| rule.clone()).collect::<Vec<_>>();
            assert_eq!((unchanged(after), written.pointer("/config/warp-routing/enabled").and_then(Value::as_bool)), (unchanged(&before), (!held.is_empty()).then_some(true)));
            let had_options = |rule: &&Value| held.iter().any(|(host, path, _)| path.is_empty() && rule["hostname"] == *host);
            assert!(after.iter().filter(had_options).all(|rule| rule.pointer("/originRequest/connectTimeout") == Some(&json!(10))), "a route keeps its options: {after:?}");
            Ok(())
        };
        Ok(TestRunner::default().run(&drawn, |(rules, change)| runtime.block_on(routed(rules, change)).map_err(|error| TestCaseError::fail(error.to_string())))?)
    })
}

// --- [CONNECTORS]

#[rstest]
#[case::is_silent(Connector { is_silent: true, .. })]
#[case::restarts_between_two_answers(Connector { former: DEAD, .. })]
#[case::has_no_connection(Connector { connections: 0, .. })]
#[case::runs_former_routes(Connector { versions_behind: 1, .. })]
#[case::does_not_count_at_cloudflare(Connector { is_counted: false, .. })]
fn a_connector_joins_beside_a_dead_one_once_it_no_longer(#[case] unready: Connector) -> Outcome {
    let shelf = Arc::new(tunnel_inventory());
    with_tunnel(Arc::clone(&shelf), async |_, tunnels, held| {
        let shop = routes([("shop.example.com", Some(8000))])?;
        shelf.change(|objects| connect(objects, held, DEAD, true));
        (tunnels as &dyn Supplier<Tunnel>).settle(held, &shop, OWNER, Duration::from_mins(1)).await?;
        let refused = confirmed(&shelf, tunnels, held, &shop, |_| unready).await.map_err(|error| error.refusal().as_ref().map(discriminant));
        assert_eq!(refused, Err(Some(discriminant(&Refusal::State("")))), "{unready:?} for good");
        assert_eq!(confirmed(&shelf, tunnels, held, &shop, |look| if look == 1 { unready } else { Connector { .. } }).await?, STARTED, "{unready:?} once");
        Ok(())
    })
}

#[test]
fn a_connector_joins_beside_routes_of_others_and_is_refused_at_once_without_its_own_or_its_tunnel() -> Outcome {
    let shelf = Arc::new(tunnel_inventory());
    with_tunnel(Arc::clone(&shelf), async |_, tunnels, held| {
        let (supplier, shop, looks): (&dyn Supplier<Tunnel>, _, _) = (tunnels, routes([("shop.example.com", Some(8000))])?, Cell::new(0));
        let confirm = async || {
            let answered = confirmed(&shelf, tunnels, held, &shop, |look| {
                looks.set(look);
                Connector { .. }
            });
            (answered.await.map_err(|error| error.refusal().as_ref().map(discriminant)), looks.get())
        };
        supplier.settle(held, &shop, OWNER, Duration::from_mins(1)).await?;
        supplier.change(held, &routes([("api.example.com", Some(8001))])?, OWNER).await?;
        assert_eq!(confirm().await, (Ok(STARTED), 1));
        supplier.change(held, &routes([("shop.example.com", Some(8001))])?, OWNER).await?;
        assert_eq!(confirm().await, (Err(Some(discriminant(&Refusal::State("")))), 1), "another writer replaced the route, and nobody waits for it");
        supplier.remove(held, OWNER).await?;
        assert_eq!(confirm().await, (Err(Some(discriminant(&Refusal::Absent))), 1));
        Ok(())
    })
}

// --- [CERTIFICATES]

#[rstest]
#[case::the_zone("example.com.", None, None, Ok(()))]
#[case::every_name_one_label_below("*.Example.com", None, None, Ok(()))]
#[case::a_pack_before_unreadable_uploads("v1.shop.example.com", Some(("*.shop.example.com", "active")), None, Ok(()))]
#[case::an_upload("v1.shop.example.com", Some(("other.example.com", "active")), Some(("*.SHOP.EXAMPLE.COM", "active")), Ok(()))]
#[case::a_pack_that_is_not_active_yet("v1.shop.example.com", Some(("v1.shop.example.com", "pending_validation")), Some(("other.example.com", "active")), Err(ErrorKind::Unsupported))]
#[case::uploads_the_token_may_not_read("v1.shop.example.com", Some(("other.example.com", "active")), None, Err(ErrorKind::PermissionDenied))]
fn a_deep_hostname_needs_an_active_certificate(
    #[case] host: &str,
    #[case] pack: Option<(&'static str, &'static str)>,
    #[case] upload: Option<(&'static str, &'static str)>,
    #[case] expected: Result<(), ErrorKind>,
) -> Outcome {
    let shelf = Shelf::cloudflare(move |objects| {
        for (place, readable) in [("zones/shop/ssl/certificate_packs", pack), ("zones/shop/custom_certificates", upload)] {
            match readable {
                None => objects.hide(place, StatusCode::FORBIDDEN),
                Some((name, status)) => objects.stock(&format!("{place}/{name}"), &json!({ "hosts": [name], "status": status })),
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
        converges(internet, async || Ok(()), async |()| Ok(zone.respect_origin("api.example.com", OWNER).await?), async |()| Ok(zone.account.client.get::<Value>(entrypoint, &[]).await?)).await
    })
}

#[test]
fn restoring_a_cache_rule_preserves_its_description_and_other_rules() -> Outcome {
    let shelf = Shelf::cloudflare(|objects| {
        let rule = json!({ "id": "other", "ref": "other", "expression": "http.host eq \"api.example.com\"", "action": "set_cache_settings", "action_parameters": { "cache": false }, "enabled": true });
        objects.stock("zones/shop/rulesets/held", &json!({ "id": "held", "rules": [rule] }));
    });
    online(shelf, async |internet| {
        let zone = zone()?;
        let held = ["zones", "shop", "rulesets", "held"];
        let read_rules = async || -> Outcome<Vec<Value>> { Ok(zone.account.client.get::<Value>(held, &[]).await?.get("rules").and_then(Value::as_array).cloned().unwrap_or_default()) };
        let edited = async || -> Outcome {
            zone.respect_origin("api.example.com", OWNER).await?;
            let rule = read_rules().await?.pop().ok_or("the rule is missing")?;
            let id = rule.get("id").and_then(Value::as_str).ok_or("missing rule ID")?;
            let disabled = json!({
                "ref": rule.get("ref"), "expression": rule.get("expression"), "action": rule.get("action"), "action_parameters": { "cache": false }, "enabled": false,
                "description": format!("keep owning-request={OWNER} until May")
            });
            zone.account.client.submit(Method::PATCH, held.into_iter().chain(["rules", id]), Some(&disabled)).await?;
            let later =
                json!({ "ref": "later", "expression": "true", "action": "set_cache_settings", "action_parameters": { "edge_ttl": { "mode": "override_origin", "default": 60 } }, "enabled": true });
            zone.account.client.submit(Method::POST, held.into_iter().chain(["rules"]), Some(&later)).await?;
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

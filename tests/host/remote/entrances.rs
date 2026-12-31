use core::assert_matches;
use core::future::{pending, ready};
use core::net::{IpAddr, Ipv4Addr};
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt};
use http::StatusCode;
use jiff::Timestamp;
use reqwest::{Certificate, Client, Response, tls::TlsInfo};
use rstest::rstest;
use rustix::process::Signal;
use sysexits::ExitCode;
use tokio::time::timeout;
use zirbana::literal;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Ingress;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::cloudflare::{Tunnel, tunnel, zone};
use zirbana_declarations::{App, Backend, Challenge, Entrance, Environment, MachineConnection, Process, Ready, Route, Visibility, app, entrance, environment, image, ingress, place, route};
use zirbana_deployment::host::progress::{Phase, Progress, RunEvent};
use zirbana_deployment::requests::machines::{ClosedEntrance, MachineReport, MachineStatus};
use zirbana_deployment::state::availability::Availability;
use zirbana_deployment::state::work::routes::WithdrawalCause;
use zirbana_docker::containers::events::Action;
use zirbana_docker_tests::{Call, Network, Outage, events_during};
use zirbana_faults::{Fault, Pause};
use zirbana_provisioning::graph::Interruption;
use zirbana_service_manager::supervision::Stop;

use super::paths::mesh;
use crate::support::deployment::{APPLY, Deployment};
use crate::support::fixtures::{eventually, settles, undisturbed};
use crate::support::machines::{Machine, private_url};
use crate::support::names::{BESIDE, Destination, HOST, Names, TTL, TUNNEL, Visitors, account, in_zone};
use crate::support::programs::{httpd, kill_on_stop, site, site_container};
use crate::support::suppliers::Incus;
use crate::support::{BUSYBOX, Invocation, Running, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const UNATTENDED: Duration = Duration::from_mins(4);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn interrupted<const MACHINES: usize>(shop: &Deployment<MACHINES>, names: &Names, destination: impl Into<Destination>) -> Outcome {
    let (lag, mut applying) = (names.lag()?, shop.engine(APPLY).start()?);
    applying.until(names.until_led_to(destination)).await?;
    applying.signal_worker(Signal::INT)?;
    let ended = applying.ended(<Stop>::GRACE / 2).await?;
    lag.end()?;
    assert_eq!(ExitCode::try_from(ended.status), Ok(ExitCode::TempFail), "the name servers still give the former answer: {ended:?}");
    Ok(())
}

async fn waiting<const MACHINES: usize>(shop: &Deployment<MACHINES>, former: &Machine) -> Outcome<Running> {
    let closing = format!("machine:{}/ingress/release", former.name()).parse::<Address>()?;
    let mut applying = shop.engine(APPLY).start()?;
    let waits = |notice: Progress| matches!(notice, Progress::RunEvent { event: RunEvent { address, phase: Phase::Waiting { needs, .. }, .. }, .. } if address == closing && needs.is_empty());
    applying.hears(|notice| waits(notice).then_some(())).await?;
    Ok(applying)
}

async fn left<const MACHINES: usize>(shop: &Deployment<MACHINES>, visitors: &Visitors<'_, MACHINES>, former: &Machine) -> Outcome {
    let killing = async {
        let applying = waiting(shop, former).await?;
        applying.signal_worker(Signal::KILL)?;
        applying.ended(WITHIN).await.map(drop)
    };
    visitors.during(killing).await?;
    visitors.expire_answers().await?;
    visitors.during(shop.converge()).await
}

async fn certificate(entrance: &Machine, root: &Certificate) -> Outcome<String> {
    let visitor = Client::builder().no_proxy().tls_certs_only([root.clone()]).tls_info(true).resolve(HOST, (entrance.address(), Ingress::HTTPS_PORT).into()).timeout(Duration::from_secs(5)).build()?;
    let answer = visitor.get(format!("https://{HOST}/")).send().await.and_then(Response::error_for_status).map_err(|error| format!("a visitor gets nothing from {}: {error:?}", entrance.name()))?;
    let leaf = answer.extensions().get::<TlsInfo>().and_then(TlsInfo::peer_certificate).map(|leaf| BASE64_STANDARD.encode(leaf)).ok_or("the visitor saw no certificate")?;
    let page = answer.text().await?;
    (page == "page").ok_or_else(|| format!("a visitor gets {page:?} from {}", entrance.name()))?;
    Ok(format!("-----BEGIN CERTIFICATE-----\n{leaf}\n-----END CERTIFICATE-----\n"))
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

fn public<const MACHINES: usize>(shop: &Deployment<MACHINES>, entrances: impl IntoIterator<Item = Entrance>) -> Environment {
    shop.production().networks(shop.office()).zone(zone(HOST)).ingress(ingress(entrances).ttl(TTL))
}

fn published<const MACHINES: usize>(shop: &Deployment<MACHINES>, page: &App, entrances: &[Entrance], edges: [Option<Tunnel>; 2]) -> Backend {
    let [apex, beside] = edges.map(|edge| edge.into_iter().fold(route(page), Route::edge));
    let production = public(shop, entrances.iter().cloned()).routes([apex, beside.subdomain("beside")]).place(place(page).on(shop.machines.last()));
    shop.backend().apps(page).environments(production)
}

fn inside(page: &App) -> Route { route(page).visibility(Visibility::Private) }

fn responding(name: &str, stalled: StatusCode, [first, rest]: [&str; 2]) -> App {
    const LISTEN: &str = r#"rm -f /tmp/stalled && exec nc -lk -p 8080 -e sh -c "$1""#;
    let respond = format!(
        r#"read -r method path _ || exit
        [ "$method" = GET ] || {{ [ -p /tmp/stalled ] && exec cat /tmp/stalled; exit; }}
        while read -r line && [ ${{#line}} -gt 1 ]; do :; done
        headers() {{ printf 'HTTP/1.1 %s\r\nContent-Length: 8\r\nConnection: close\r\n\r\n' "$1"; }}
        [ -p /tmp/stalled ] && {{ headers '{stalled}'; exec cat /tmp/stalled; }}
        headers '{}'; printf '{first}'
        [ "$path" = /download ] && touch /tmp/begun && until [ -e /tmp/finish ]; do sleep 0.1; done
        printf '{rest}'"#,
        StatusCode::OK
    );
    let keep = kill_on_stop().ready(Ready::tcp(8080).within("10s")).drain("1m");
    app(name, image(BUSYBOX)).processes("web", Process::new().entry(["sh", "-c", LISTEN, "serve", &respond]).port(8080).keep(keep))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [NAMES]

#[test]
fn an_app_with_a_public_name_that_no_visitor_could_use_is_not_released() -> Outcome {
    in_zone(Deployment::on("refused", ["web"]), async |shop, names| {
        let ([web], page) = (&shop.machines, site("site", "page"));
        let (tunnelled, reachable) = (route(&page).edge(tunnel()), ingress(web.entrance()));
        let refusals = [
            ("no certificate of the zone covers it", "v1.api.example.test".to_owned(), reachable.clone().ttl(TTL), tunnelled.clone().subdomain("v1.api")),
            ("no public address leads to its machine", BESIDE.to_owned(), ingress(web).ttl(TTL), tunnelled),
            ("the zone serves no lifetime that short", format!("{}s", TTL - 1), reachable.ttl(TTL - 1), route(&page)),
        ];
        for (case, subject, ingress, apex) in refusals {
            let production = shop.production().zone(zone(HOST)).ingress(ingress).routes([apex, route(&page).subdomain("beside")]);
            shop.declare(&shop.backend().apps(&page).environments(production))?;
            let planned = shop.review().await?.failures;
            let report = names.connecting(shop, shop.apply()).await?;
            for failures in [planned, report.failures()] {
                assert_matches!(failures.as_slice(), [failure] if failure.contains(&subject), "{subject}: {case}");
            }
            assert_eq!((names.led(), report.outcome.released), (BTreeMap::new(), BTreeSet::new()), "{case}");
        }
        Ok(())
    })
}

#[test]
fn a_name_answers_at_every_moment_it_moves_between_its_address_and_a_tunnel_also_when_the_move_fails() -> Outcome {
    in_zone(Deployment::on("tunnel", ["web"]), async |shop, names| {
        let ([web], visitors) = (&shop.machines, Visitors::new(shop, names, "page")?);
        let lead = |word: &str, edge: Option<Tunnel>| {
            let page = site_container("page", word);
            let routes = [edge.into_iter().fold(route(&page), Route::edge), route(&page).subdomain("beside")];
            shop.backend().environments(public(shop, [web.entrance()]).containers(page).routes(routes))
        };
        shop.deploy(&lead("page", None)).await?;

        shop.declare(&lead("page", Some(tunnel())))?;
        visitors.during(names.connecting(shop, interrupted(shop, names, Destination::Cloudflare))).await?;
        let superseding = visitors.during(async {
            let applying = waiting(shop, web).await?;
            assert_ne!(shop.unlock().await?, Vec::<String>::new(), "nobody held the environment");
            applying.ended(WITHIN).await
        });
        let superseded = superseding.await?;
        assert_eq!(ExitCode::try_from(superseded.status), Ok(ExitCode::TempFail), "an apply that lost its claim while it waited closes no entrance: {superseded:?}");
        visitors.during(shop.converge()).await?;
        assert_matches!(web.visit(HOST).await, Err(error) if error.status() == Some(StatusCode::NOT_FOUND), "the former address stays open");
        let (proxy, before) = (web.copy("ingress").await?, web.components().await?);
        let posing = format!("wget -qO- --header 'Host: {HOST}' --header 'X-Forwarded-For: 203.0.113.9' http://{proxy:.12}:8082/ 2>&1 || :");
        let posed = web.inside("container:page", &posing).await?;
        assert!(posed.contains("404 Not Found"), "a program that states the headers of the tunnel gets {posed:?}");

        let point = Fault::LostReply.at(0);
        let interception = web.intercept(&point, move |call| matches!(call, Call::Upload { container, .. } if *container == proxy))?;
        shop.declare(&lead("candidate", None))?;
        let report = visitors.during(shop.apply()).await?;
        drop(interception);
        assert_eq!((point.is_reached(), report.failures().is_empty(), web.components().await?), (true, false, before), "a move off the tunnel whose switch failed: {report:?}");

        shop.declare(&lead("page", None))?;
        left(shop, &visitors, web).await?;
        assert_eq!(web.newest(TUNNEL).await?, None, "a connector still runs although no name leads through its tunnel");
        assert_eq!(shop.review().await?.interruptions(), BTreeMap::new(), "changes after the last apply");
        Ok(())
    })
}

#[test]
fn a_private_name_leads_inside_with_a_certificate_to_check_and_public_ports_beside_it_stay_open_until_their_last_version_has_left() -> Outcome {
    const OUTSIDE: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);
    in_zone(Deployment::on("inside", ["web"]), async |shop, names| {
        let ([web], page, root) = (&shop.machines, site("site", "page"), names.start_authority().await?);
        let certified = ingress(entrance(web, OUTSIDE.to_string())).ttl(TTL).certificates(account().challenge(Challenge::dns()));
        let lead = |apps: &[&App], routes: &[Route]| {
            let placed = apps.iter().map(|app| place(*app).on(web).replicas(2));
            shop.backend().apps(apps.iter().copied()).environments(shop.production().networks(shop.office()).zone(zone(HOST)).ingress(&certified).routes(routes).place(placed))
        };
        let visitor = Client::builder().no_proxy().pool_max_idle_per_host(0).tls_certs_only([root]).timeout(WITHIN);
        let visitor = [HOST, BESIDE].into_iter().fold(visitor, |visitor, host| visitor.resolve(host, (web.address(), Ingress::HTTPS_PORT).into())).build()?;
        let visit = async |url: String| visitor.get(url).send().await?.error_for_status()?.text().await;

        shop.deploy(&lead(&[&page], &[inside(&page)])).await?;
        assert_eq!(names.leads(HOST), Destination::of([web]), "where DNS leads a private name");
        assert_eq!([visit(private_url(HOST, "/")).await?, visit(format!("http://{HOST}:8081/")).await?], ["page"; 2]);
        assert_eq!(shop.review().await?.interruptions(), BTreeMap::new(), "changes after the last apply");

        shop.engine(&["rotate", "production", "ingress/certificate", "--apply"]).text().await?;
        shop.deploy(&lead(&[&page], &[inside(&page), route(&page), route(&page).subdomain("beside")])).await?;
        assert_eq!(names.leads(HOST), BTreeSet::from([IpAddr::from(OUTSIDE).into()]), "where DNS leads a name with a public route");
        assert_eq!(visit(private_url(HOST, "/")).await?, "page", "the private route beside the public one");
        assert_eq!(visit(format!("https://{BESIDE}/")).await?, "page", "a name whose certificate the account ordered with the key of its rotation");

        let (crowded, other) = (app("site", image(BUSYBOX)).processes("web", httpd("next").port(8080).memory("1024TiB")), site("other", "other"));
        shop.declare(&lead(&[&crowded, &other], &[route(&crowded), inside(&other).path("/other")]))?;
        let report = shop.apply().await?;
        assert_eq!(visit(format!("https://{HOST}/")).await?, "page", "an app that finds no place takes the public ports from its version that runs: {report:?}");
        assert_eq!((report.failures().is_empty(), &report.outcome.released), (false, &BTreeSet::from([literal!(Name, "other")])), "{report:?}");
        let failing = app("site", image(BUSYBOX)).processes("web", httpd("next").port(8080).keep(kill_on_stop().ready(Ready::tcp(9).within("2s"))));
        shop.declare(&lead(&[&failing], &[inside(&failing)]))?;
        let report = shop.apply().await?;
        assert_eq!((report.failures().is_empty(), visit(format!("https://{HOST}/")).await?.as_str()), (false, "page"), "{report:?}");
        let next = site("site", "next");
        shop.deploy(&lead(&[&next], &[inside(&next)])).await?;
        assert_eq!(visit(private_url(HOST, "/")).await?, "next");
        assert_matches!(visit(format!("https://{HOST}/")).await, Err(error) if error.is_connect(), "the entrance still listens for visitors that nobody answers");
        Ok(())
    })
}

// --- [SEVERAL_ENTRANCES]

#[test]
fn a_name_answers_at_every_moment_entrances_join_leave_and_move_and_a_change_goes_on_from_where_it_stopped() -> Outcome {
    in_zone(Deployment::on("shared", ["web", "edge"]), async |shop, names| {
        let ([web, edge], page, visitors) = (&shop.machines, site("site", "page"), Visitors::new(shop, names, "page")?);
        let reserved = shop.network.subnet().hosts().nth(199).ok_or("the network has no spare address")?;
        web.exec(&["ip", "address", "add", &format!("{reserved}/24"), "dev", "eth0"])?;
        let lead = |entrances: &[Entrance]| published(shop, &page, entrances, [None, None]);
        shop.deploy(&lead(&[edge.entrance()])).await?;

        shop.declare(&lead(&[web.entrance(), edge.entrance()]))?;
        visitors.during(interrupted(shop, names, web)).await?;
        assert_eq!([web.visit(HOST).await?, edge.visit(HOST).await?], ["page"; 2], "a name leads to an entrance that does not serve it");
        let elsewhere = entrance(web, [web.address(), reserved].map(|address| address.to_string()));
        for (next, former) in [(edge.entrance(), web), (elsewhere, edge)] {
            shop.declare(&lead(&[next]))?;
            left(shop, &visitors, former).await?;
            assert_matches!(former.visit(HOST).await, Err(error) if error.is_connect(), "the former entrance still listens");
        }
        Ok(())
    })
}

#[rstest]
#[case::at_its_addresses("drained", None)]
#[case::behind_a_tunnel("disconnected", Some(tunnel()))]
fn a_drained_entrance_finishes_a_download_leaves_its_names_and_comes_back_without_a_failed_visit(#[case] purpose: &str, #[case] edge_of_host: Option<Tunnel>) -> Outcome {
    in_zone(Deployment::on(purpose, ["web", "edge"]), async |shop, names| {
        let ([web, edge], page, visitors) = (&shop.machines, responding("site", StatusCode::OK, ["half", "full"]), Visitors::new(shop, names, "halffull")?);
        names.connecting(shop, shop.deploy(&published(shop, &page, &[web.entrance(), edge.entrance()], [edge_of_host, None]))).await?;
        let (reached, process) = (|| [HOST, BESIDE].map(|host| names.entrances(host)), page.select("web").address());
        let [everywhere, elsewhere] = [Destination::of([web, edge]), Destination::of([edge])].map(|entrances| [entrances.clone(), entrances]);
        assert_eq!(reached(), everywhere);
        let change = async |command: &str| visitors.during(names.connecting(shop, shop.engine(&["machine", command, "production", "machine:web"]).text())).await;

        let mut download = pin!(visitors.download(web));
        tokio::select! {
            biased;
            begun = eventually(async || edge.inside(&process, "test -e /tmp/begun").await) => drop(begun?),
            ended = &mut download => return Err(format!("the download ended before the drain: {ended:?}").into()),
        }
        let finishing = async {
            settles(async || Ok(reached()), elsewhere.clone(), "the entrances that visitors are led to during a drain").await?;
            edge.inside(&process, "touch /tmp/finish").await?;
            download.await
        };
        let (drained, whole) = tokio::join!(change("drain"), finishing);
        let (drained, whole) = (drained?, whole?);
        assert_eq!((whole.as_str(), reached()), ("halffull", elsewhere), "the drain cut a download, or left a name behind: {drained}");
        let returned = change("return").await?;
        assert_eq!(reached(), everywhere, "{returned}");
        assert_eq!([web.visit(BESIDE).await?, edge.visit(BESIDE).await?], ["halffull"; 2], "a name leads to an entrance that does not serve it");
        assert_eq!(shop.review().await?.interruptions(), BTreeMap::new(), "changes after the machine returned");
        Ok(())
    })
}

#[test]
fn a_controller_leads_past_an_entrance_without_its_proxy_or_without_power_and_renews_the_certificate_that_both_serve_after_that() -> Outcome {
    in_zone(async { Deployment::on("unattended", ["web", "edge"]).await?.with_shared_state().await }, async |shop, names| {
        let ([web, edge], page, root) = (&shop.machines, site("site", "page"), names.start_authority().await?);
        let lead = |entrances: &[Entrance]| {
            let certified = ingress(entrances.iter().cloned()).ttl(TTL).certificates(account());
            let production = environment("production").machines([web, edge].map(Machine::impatient)).networks(shop.office()).zone(zone(HOST)).ingress(certified);
            shop.backend().apps(&page).environments(production.routes([route(&page), inside(&page)]).place(place(&page).on(edge)))
        };
        shop.declare(&lead(&[web.entrance()]))?;
        interrupted(shop, names, web).await?;
        assert_eq!(web.served(HOST).await?, "page", "a private route beside a public one waits until DNS leads there and the only entrance has ordered the certificate");
        shop.deploy(&lead(&[web.entrance(), edge.entrance()])).await?;
        let issued = certificate(edge, &root).await?;
        assert_eq!(certificate(web, &root).await?, issued, "each entrance has a certificate of its own");
        names.guide(edge)?;
        shop.install_controller(edge).await?;

        let both = Destination::of([web, edge]);
        let leads_to = async |entrances: &BTreeSet<Destination>| shop.until(UNATTENDED, async || Ok(names.leads(HOST)), |led| led == entrances).await;
        let visit = async || -> Outcome {
            let led = names.leads(HOST);
            let served = join_all([web, edge].into_iter().filter(|entrance| led.contains(&Destination::from(*entrance))).map(async |entrance| certificate(entrance, &root).await)).await;
            Ok(served.iter().any(Result::is_ok).ok_or_else(|| format!("a visitor who tries every address of {HOST} gets {served:?}"))?)
        };
        let losing = async {
            let start = Pause::before(0);
            let repair = web.intercept(&start.point, Call::is_start)?;
            web.docker.api().stop_container(&web.copy("ingress").await?, None).await?;
            leads_to(&Destination::of([edge])).await?;
            let MachineReport { machines, .. } = shop.answer(&["machine", "status", "production"]).await?;
            assert_matches!(
                machines.get(&"machine:web".parse::<Id<{ Kind::Machine }>>()?),
                Some(MachineStatus { availability: Availability::Active, entrance: Some(ClosedEntrance { cause: WithdrawalCause::Unserving { .. }, .. }), .. }),
                "a machine that answers and whose proxy does not run"
            );
            let repaired = timeout(UNATTENDED, start.during(pending::<!>())).await;
            repaired.map_err(|elapsed| format!("nobody starts the proxy again: {elapsed}"))??.resume();
            leads_to(&both).await?;
            assert_eq!(certificate(web, &root).await?, issued, "the name leads to an entrance that does not serve it");
            drop(repair);

            let outage = web.interrupt(Outage::PowerLoss).await?;
            names.suggest_renewal(&issued).await?;
            let renewed = shop.until(UNATTENDED, async || certificate(edge, &root).await, |served| *served != issued).await?;
            assert!(!web.system.is_running()?, "the certificate was renewed while both entrances had power");
            outage.end().await?;
            let served = async || Ok((names.leads(HOST), certificate(web, &root).await.ok(), certificate(edge, &root).await.ok()));
            settles(served, (both.clone(), Some(renewed.clone()), Some(renewed)), "where the name leads, and what both entrances serve").await
        };
        undisturbed(visit, losing).await.map_err(|error| format!("{error}\n{}", shop.controller_journals()).into())
    })
}

#[test]
fn a_tunnel_leads_past_an_entrance_drained_in_the_middle_of_a_move_and_past_a_lost_one_that_still_runs() -> Outcome {
    in_zone(Deployment::on("silent", ["web", "edge"]), async |shop, names| {
        let ([web, edge], page, visitors) = (&shop.machines, site("site", "page"), Visitors::new(shop, names, "page")?);
        let lead = |edges: [Option<Tunnel>; 2]| published(shop, &page, &[web.entrance(), edge.entrance()], edges);
        let bring_back = || names.connecting(shop, eventually(async || shop.engine(&["machine", "return", "production", "machine:web"]).text().await));
        shop.deploy(&lead([None, None])).await?;
        shop.declare(&lead([Some(tunnel()), None]))?;
        let (plan, moved) = (shop.review().await?, format!("route:{HOST}").parse::<Address>()?);
        let announced = plan.interruptions();
        assert_eq!((announced.contains_key(&moved), announced.values().max()), (true, Some(&Interruption::None)), "{announced:?}");
        visitors.during(names.connecting(shop, interrupted(shop, names, Destination::Cloudflare))).await?;
        let drained = visitors.during(shop.engine(&["machine", "drain", "production", "machine:web"]).text()).await?;
        assert_eq!([HOST, BESIDE].map(|host| names.leads(host)), [[Destination::Cloudflare].into(), Destination::of([edge])], "{drained}");

        visitors.during(bring_back()).await?;
        visitors.during(names.connecting(shop, shop.deploy(&lead([Some(tunnel()), Some(tunnel())])))).await?;
        let connector = async |entrance: &Machine| -> Outcome<Option<String>> {
            let newest = entrance.newest(TUNNEL).await?;
            if let Some(connector) = &newest {
                let restarts = entrance.docker.container(connector).await?.map(|held| held.restarts);
                assert_eq!(restarts, Some(0), "the connector at {} ended and started again by itself", entrance.name());
            }
            Ok(newest)
        };
        let connectors = async || Outcome::Ok([connector(web).await?, connector(edge).await?]);
        let [lost, renewed] = connectors().await?;
        assert_eq!(names.connected(), Destination::of([web, edge]));

        let outage = web.interrupt(Outage::Partition(vec![shop.network.gateway().into()])).await?;
        let fenced = visitors.during(names.connecting(shop, shop.engine(&["machine", "fence", "production", "machine:web", "--off"]).within(WITHIN))).await?;
        let [left, current] = connectors().await?;
        assert_eq!((names.connected(), &left), (Destination::of([edge]), &lost), "the connector that nobody could stop leads nowhere: {fenced:?}");
        assert!(current.is_some() && current != renewed, "the other connector keeps the token that the lost one holds: {fenced:?}");

        outage.end().await?;
        visitors.during(bring_back()).await?;
        let [returned, kept] = connectors().await?;
        assert_eq!((names.connected(), kept), (Destination::of([web, edge]), current), "a return leaves the other connector alone");
        assert!(returned.is_some() && returned != left, "a machine that returned connects with the former token");
        assert_eq!(shop.review().await?.interruptions(), BTreeMap::new(), "changes after the machine returned");
        Ok(())
    })
}

// --- [NEW_SERVERS]

#[test]
fn the_only_entrance_answers_at_the_address_of_its_new_server_without_an_apply() -> Outcome {
    in_zone(async { Deployment::over(Network::public()?, "replaced", ["edge"]).await }, async |shop, names| {
        let (incus, page) = (Incus::serve(shop).await?, site("site", "page"));
        let (web, boxed) = (incus.ordered("web", Incus::IMAGE), site_container("box", "box"));
        let production = shop.production().machines(&web).containers(&boxed).zone(zone(HOST)).ingress(ingress(&web).ttl(TTL));
        let production = production.routes([route(&page), route(&boxed).subdomain("beside")]).place([place(&page).on(&web), place(&boxed).on(&web)]);
        shop.deploy(&shop.backend().apps(&page).environments(production)).await?;
        let pages = async |server: &Machine| Outcome::Ok([server.visit(HOST).await?, server.visit(BESIDE).await?]);
        let former = shop.machine(incus.server("web")?)?;
        assert_eq!(pages(&former).await?, ["page", "box"]);

        incus.lose("web").await?;
        let replaced = shop.engine(&["machine", "replace", "production", "machine:web", "--apply"]).text().await?;
        let server = shop.machine(incus.server("web")?)?;
        assert_ne!(server.address(), former.address(), "the new server has the address of the former one");
        assert_eq!(names.led(), [HOST, BESIDE].map(|host| (host.to_owned(), Destination::of([&server]))).into(), "{replaced}");
        assert_eq!(pages(&server).await?, ["page", "box"], "{replaced}");
        assert_eq!(shop.review().await?.interruptions(), BTreeMap::new(), "changes after the machine was replaced");
        Ok(())
    })
}

#[test]
fn a_drained_entrance_that_starts_with_another_address_never_leads_a_name_to_its_former_one() -> Outcome {
    in_zone(async { Deployment::over(Network::public()?, "readdressed", ["edge"]).await }, async |shop, names| {
        let ([edge], incus, page) = (&shop.machines, Incus::serve(shop).await?, site("site", "page"));
        let web = incus.ordered("web", Incus::IMAGE).connection(MachineConnection::new().user("deploy").private(false));
        let production = shop.production().machines(&web).mesh(mesh()).zone(zone(HOST)).ingress(ingress((&web, edge)).ttl(TTL));
        let production = production.routes([route(&page), route(&page).subdomain("beside")]).place(place(&page).on(edge));
        shop.deploy(&shop.backend().apps(&page).environments(production)).await?;
        let (former, visitors) = (shop.machine(incus.server("web")?)?, Visitors::new(shop, names, "page")?);

        visitors.during(shop.engine(&["machine", "drain", "production", "machine:web", "--off"]).text()).await?;
        incus.readdress("web").await?;
        let mut returning = shop.engine(&["machine", "return", "production", "machine:web"]);
        let returned = tokio::select! {
            biased;
            () = names.until_led_to(&former) => Err("a name leads to an address that can belong to somebody else".into()),
            returned = visitors.during(returning.text()) => returned,
        }?;
        let server = shop.machine(incus.server("web")?)?;
        assert_eq!(names.leads(HOST), Destination::of([&server, edge]), "{returned}");
        assert_eq!([server.visit(HOST).await?, edge.visit(HOST).await?], ["page"; 2]);
        Ok(())
    })
}

// --- [VERSIONS]

#[tokio::test]
async fn every_entrance_serves_the_next_version_or_all_keep_the_former_one_and_only_entrances_reach_a_copy() -> Outcome {
    let shop = Deployment::on("entrances", ["web", "edge"]).await?;
    let [web, edge] = &shop.machines;
    let lead = |word: &str, entrances: &[&Machine]| {
        let page = site("site", word);
        let production = shop.with_entrance(edge).ingress(ingress(entrances.iter().copied())).routes(inside(&page)).place(place(&page).on(edge));
        shop.backend().apps(page).environments(production)
    };
    let pages = async || Outcome::Ok([web.served("example.org").await?, edge.served("example.org").await?]);
    let copy = async || {
        let running = edge.copy("app:site/process:web").await?;
        let endpoint = edge.exec(&["docker", "port", &running, "8080/tcp"])?.lines().next().map(str::to_owned).ok_or("the copy has no port on its machine")?;
        Outcome::Ok((running, web.reaches(endpoint)))
    };
    shop.deploy(&lead("original", &[edge])).await?;
    let (running, is_reached) = copy().await?;
    assert!(!is_reached, "a machine that leads nobody there reaches the copy");

    shop.deploy(&lead("original", &[edge, web])).await?;
    assert_eq!(pages().await?, ["original"; 2], "one of the entrances does not lead to the copy on the other machine");
    assert_eq!(copy().await?, (running, true), "the copy was replaced for an entrance that joins");

    let point = Fault::LostReply.at(0);
    let interception = web.intercept(&point, Call::is_upload)?;
    shop.declare(&lead("candidate", &[edge, web]))?;
    let report = shop.apply().await?;
    assert_eq!((point.is_reached(), report.failures().is_empty(), pages().await?), (true, false, ["original", "original"].map(str::to_owned)), "{report:?}");
    drop(interception);
    shop.converge().await?;
    assert_eq!(pages().await?, ["candidate"; 2]);

    let (running, _) = copy().await?;
    shop.deploy(&lead("candidate", &[edge])).await?;
    assert_eq!((edge.served("example.org").await?.as_str(), copy().await?), ("candidate", (running, false)), "an entrance that left still reaches the copy, or took it along");
    assert_matches!(web.served("example.org").await, Err(error) if error.is_connect(), "the former entrance still listens");
    Ok(())
}

// --- [COPIES]

#[tokio::test]
async fn visitors_never_meet_a_copy_that_answers_in_part_or_stalls_and_an_address_that_changes_hands_or_goes_cuts_nobody_off() -> Outcome {
    let shop = Deployment::start("partial").await?;
    let [web] = &shop.machines;
    let [page, cut] = [["comp", "lete"], ["cut", ""]].map(|halves| responding("site", StatusCode::OK, halves));
    let api = responding("api", StatusCode::NOT_FOUND, ["answ", "ered"]);
    let lead = |page: &App, production: Environment| shop.backend().apps([page, &api]).environments(production);
    let both = |page: &App| lead(page, shop.with_entrance(web).routes([inside(page), inside(&api).subdomain("api")]));
    let pages = async || Outcome::Ok([web.served("example.org").await?, web.served("api.example.org").await?]);
    shop.deploy(&both(&page)).await?;
    let mut copies = web.components().await?;
    assert_eq!(pages().await?, ["complete", "answered"]);

    shop.declare(&both(&cut))?;
    let refused = shop.apply().await?;
    assert_eq!((refused.failures().is_empty(), web.components().await?, pages().await?), (false, copies.clone(), ["complete", "answered"].map(str::to_owned)), "{refused:?}");

    let stalled = copies.iter().filter(|(address, _)| matches!(address.root(), Segment::App(_))).map(|(_, id)| id.clone()).collect::<BTreeSet<_>>();
    web.supervises(stalled.len())?;
    let since = Timestamp::now();
    for id in &stalled {
        web.run(id, &["mkfifo", "/tmp/stalled"]).await?;
    }
    let restarts = web.docker.events(since).try_filter_map(|event| ready(Ok((event.action == Action::Started && stalled.contains(&event.id)).then_some(event.id))));
    let restarted = timeout(Duration::from_mins(1), restarts.take(stalled.len()).try_collect::<BTreeSet<_>>()).await;
    let restarted = restarted.map_err(|elapsed| format!("the stalled copies {stalled:?} went on: {elapsed}\n{}", shop.journals("*")))??;
    assert_eq!(restarted, stalled);
    assert_eq!((eventually(pages).await?, web.components().await?), (["complete", "answered"].map(str::to_owned), copies.clone()));

    for (owner, answer) in [(&api, "answered"), (&page, "complete")] {
        shop.deploy(&lead(&page, shop.with_entrance(web).routes(inside(owner)))).await?;
        assert_eq!(web.served("example.org").await?, answer, "the hostname of an app that took it from another");
    }

    // --- [LAST_ROUTE]

    let visitor = web.browser("example.org").timeout(WITHIN).build()?;
    let mut download = visitor.get(private_url("example.org", "/download")).send().await?.error_for_status()?;
    let begun = download.chunk().await?.unwrap_or_default();
    shop.declare(&shop.backend().apps(&page).environments(shop.production().networks(shop.office())))?;
    let finishing = async {
        let closed = async || match web.served("example.org").await {
            Err(error) if error.is_connect() => Ok(()),
            answer => Err(format!("the entrance still takes requests: {answer:?}").into()),
        };
        eventually(closed).await?;
        web.inside(page.select("web").address(), "touch /tmp/finish").await?;
        Outcome::Ok(download.bytes().await?)
    };
    let (converged, rest) = tokio::join!(events_during(&web.docker, shop.converge()), finishing);
    let (converged, events) = converged?;
    converged?;
    let rest = rest.map_err(|error| format!("{error}, after {events:#?}"))?;
    assert_eq!([begun, rest].concat(), b"complete", "the proxy left before its last answer ended: {events:#?}");
    let own = page.address().parse::<Address>()?;
    copies.retain(|address, _| own.contains(address));
    assert_eq!(web.components().await?, copies, "the entrance is still there, or the copy was replaced: {events:#?}");
    Ok(())
}

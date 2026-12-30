use core::assert_matches;
use core::future::pending;
use core::net::Ipv4Addr;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::process::Output;

use bollard::models::ExecConfig;
use bollard::query_parameters::EventsOptions;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt};
use http::{Method, StatusCode};
use jiff::Timestamp;
use rstest::rstest;
use rustix::process::Signal;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, Command};
use tokio::runtime::Runtime;
use tokio::time::{sleep, timeout};
use zirbana::daemon::HostDuty;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana::route::Ingress;
use zirbana_accounts_tests::{Outcome, Shelf};
use zirbana_deployment::host::progress::{Phase, Progress, RunEvent};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::state::work;
use zirbana_docker_tests::{Network, Outage};
use zirbana_faults::{Fault, Pause};
use zirbana_provisioning::graph::Interruption;
use zirbana_service_manager::supervision::Stop;
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::holder;

use crate::support::checkout::with;
use crate::support::deployment::{APPLY, Deployment, Plan, WITHIN, answering, app, eventually, internet, undisturbed};
use crate::support::machines::{Machine, private_url, starts_a_container, writes_the_routes};
use crate::support::names::{AUTHORITY, Names, TTL, Visitors, connecting, is_proxied, text};
use crate::support::suppliers::Incus;
use crate::support::{BUSYBOX, Report, signal_worker};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const HOST: &str = "example.test";
const BESIDE: &str = "beside.example.test";
const ROUTE: &str = "route:example.test";
pub(super) const SERVE: &str = "app:web/process:serve";
const COPY: &str = "app:web/process:serve/replica:1";

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Site<'case, const MACHINES: usize> {
    shop: &'case Deployment<MACHINES>,
    pub(super) names: &'case Names,
}

impl<const MACHINES: usize> Site<'_, MACHINES> {
    fn engine(&self, arguments: &[&str]) -> Outcome<Command> { self.names.entered(self.shop.engine(arguments).envs(internet())) }

    async fn output(&self, arguments: &[&str]) -> Outcome<Output> { Ok(timeout(WITHIN, self.engine(arguments)?.output()).await??) }

    async fn apply(&self) -> Outcome<Report> { self.shop.applied(&mut self.engine(APPLY)?, WITHIN).await }

    pub(super) async fn converge(&self) -> Outcome { self.apply().await?.whole() }

    async fn plan(&self) -> Outcome<Plan> {
        let output = self.output(&["plan", "--json", "production"]).await?;
        read(&output.stdout).map_err(|error| format!("{error}: {output:?}").into())
    }

    fn start(&self) -> Outcome<Applying> {
        let mut command = self.engine(APPLY)?.spawn()?;
        let progress = BufReader::new(command.stderr.take().ok_or("the apply reports no progress")?).lines();
        Ok(Applying { command, progress })
    }
}

struct Applying {
    command: Child,
    progress: Lines<BufReader<ChildStderr>>,
}

impl Applying {
    async fn until(mut self, event: impl Future<Output = ()>) -> Outcome<Self> {
        tokio::select! {
            biased;
            reached = timeout(WITHIN, event) => Ok(reached.map(|()| self)?),
            _ = drained(&mut self.progress) => Err(format!("the apply ended first: {:?}", self.command.wait_with_output().await?).into()),
        }
    }

    async fn waiting(mut self) -> Outcome<Self> {
        let entrance = "machine:web/ingress/release".parse::<Address>()?;
        let waits = |line: &str| {
            let progress = read::<Progress>(line.as_bytes());
            matches!(progress, Ok(Progress::RunEvent { event: RunEvent { address, phase: Phase::Waiting { needs, .. }, .. }, .. }) if address == entrance && needs.is_empty())
        };
        loop {
            match timeout(WITHIN, self.progress.next_line()).await?? {
                Some(line) if waits(&line) => break Ok(self),
                Some(_) => (),
                None => break Err(format!("the apply ended before it waited for resolvers: {:?}", self.command.wait_with_output().await?).into()),
            }
        }
    }

    async fn interrupted(self) -> Outcome<Output> {
        signal_worker(&self.command, Signal::INT)?;
        self.ended(<Stop>::GRACE / 2).await
    }

    async fn killed(self) -> Outcome {
        signal_worker(&self.command, Signal::KILL)?;
        self.ended(WITHIN).await.map(drop)
    }

    async fn ended(self, within: Duration) -> Outcome<Output> {
        let Self { command, mut progress } = self;
        let ending = async { tokio::join!(command.wait_with_output(), drained(&mut progress)) };
        let (output, _) = timeout(within, ending).await.map_err(|_| format!("the apply still runs after {within:?}"))?;
        Ok(output?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn drained(progress: &mut Lines<BufReader<ChildStderr>>) -> io::Result<()> {
    while progress.next_line().await?.is_some() {}
    Ok(())
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [DEFINITIONS]

pub(super) fn page() -> Value { json!([app("web", &json!({}), &json!({ "serve": answering("page") }))]) }

pub(super) fn entered(machines: [&Machine; 2]) -> Value {
    let entrances = machines.map(|machine| json!({ "machine": format!("machine:{}", machine.name()), "addresses": [machine.address()] }));
    json!({ "entrances": entrances, "ttl": TTL.as_secs() })
}

fn entrance(machine: &Machine, addresses: &[Ipv4Addr]) -> Value { json!({ "entrances": { "machine": format!("machine:{}", machine.name()), "addresses": addresses }, "ttl": TTL.as_secs() }) }

pub(super) fn public(target: &str, ingress: &Value, edge: &Value) -> Value {
    json!({
        "zone": { "cloudflare.zone": { "id": format!("zone:{HOST}") } },
        "ingress": ingress,
        "routes": [with(json!({ "target": target }), edge), { "target": target, "subdomain": "beside" }]
    })
}

fn downloadable() -> Value {
    let answer = r#"read -r _ path _ || exit
        while read -r line && [ ${#line} -gt 1 ]; do :; done
        printf 'HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nhalf'
        [ "$path" = /download ] && touch /tmp/begun && until [ -e /tmp/finish ]; do sleep 0.1; done
        printf full"#;
    let listen = r#"exec nc -lk -p 8080 -e sh -c "$1""#;
    let keep = json!({ "ready": { "tcp": 8080, "within": "10s" }, "drain": "1m", "stop": { "signal": "KILL", "within": "1s" } });
    json!([app("web", &json!({}), &json!({ "serve": { "port": 8080, "entry": ["sh", "-c", listen, "serve", answer], "keep": keep } }))])
}

fn responding(stalled: StatusCode, body: &str) -> Value {
    let respond = format!(
        r#"read -r method path _ || exit
        [ "$method" = GET ] || {{ [ -p /tmp/stalled ] && exec cat /tmp/stalled; exit; }}
        while read -r line && [ ${{#line}} -gt 1 ]; do :; done
        headers() {{ printf 'HTTP/1.1 %s\r\nContent-Length: 8\r\nConnection: close\r\n\r\n' "$1"; }}
        [ -p /tmp/stalled ] && {{ headers '{stalled}'; exec cat /tmp/stalled; }}
        headers '{}'; printf {body}"#,
        StatusCode::OK
    );
    let listen = r#"rm -f /tmp/stalled && exec nc -lk -p 8080 -e sh -c "$1""#;
    json!({ "port": 8080, "entry": ["sh", "-c", listen, "serve", respond], "keep": { "ready": { "tcp": 8080, "within": "10s" }, "stop": { "signal": "KILL", "within": "1s" } } })
}

// --- [SITES]

fn with_site<const MACHINES: usize>(purpose: &str, machines: [&str; MACHINES], run: impl AsyncFnOnce(Site<'_, MACHINES>) -> Outcome) -> Outcome {
    with_site_on(Network::create()?, purpose, machines, run)
}

fn with_site_on<const MACHINES: usize>(network: Network, purpose: &str, machines: [&str; MACHINES], run: impl AsyncFnOnce(Site<'_, MACHINES>) -> Outcome) -> Outcome {
    let systems = Runtime::new()?;
    let shop = systems.block_on(Deployment::over(network, purpose, machines))?;
    with_names(&shop, run)
}

pub(super) fn with_names<const MACHINES: usize>(shop: &Deployment<MACHINES>, run: impl AsyncFnOnce(Site<'_, MACHINES>) -> Outcome) -> Outcome {
    let account = Shelf::cloudflare(|objects| {
        objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": HOST, "name_servers": ["ns.test"], "plan": { "legacy_id": "enterprise" } }));
        objects.stock("certificate_packs", "zones/shop/ssl/certificate_packs", &json!([{ "hosts": [HOST, "*.example.test"], "status": "active" }]));
        objects.stock("custom_certificates", "zones/shop/custom_certificates", &json!([]));
    });
    let names = Names::new(HOST, account)?;
    shop.supplied(names.clone(), "CLOUDFLARE_API_TOKEN", async || {
        names.start(&shop.network).await?;
        run(Site { shop, names: &names }).await
    })
}

async fn expire_answers<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Outcome {
    let claim = shop.store().open(&literal!(Name, "production"), Scope::everything(), &holder("resolvers")).await?;
    let expiring = claim.update(|state| {
        let publications = state.operations.values_mut().filter_map(|record| match &mut record.outputs_mut()?.values {
            work::Outputs::Route(records) => Some(&mut records.publication),
            _ => None,
        });
        publications.flat_map(|publication| &mut publication.cached).for_each(|answer| answer.until = Timestamp::now());
        Ok::<_, StateFailure>(())
    });
    let expired = expiring.await;
    claim.release().await?;
    Ok(expired?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ENTRANCES]

#[test]
fn an_app_with_a_public_name_that_no_visitor_could_use_is_not_released() -> Outcome {
    with_site("refused", ["web"], async |site| {
        let [web] = &site.shop.machines;
        let (tunnel, addresses) = (json!({ "edge": { "cloudflare.tunnel": {} } }), [web.address()]);
        let refusals = [
            ("no certificate of the zone covers it", "v1.api.example.test".to_owned(), entrance(web, &addresses), with(tunnel.clone(), &json!({ "subdomain": "v1.api" }))),
            ("no public address leads to its machine", BESIDE.to_owned(), json!({ "entrances": "machine:web", "ttl": TTL.as_secs() }), tunnel),
            ("the zone serves no lifetime that short", format!("{}s", TTL.as_secs() - 1), with(entrance(web, &addresses), &json!({ "ttl": TTL.as_secs() - 1 })), json!({})),
        ];
        for (case, subject, ingress, edge) in refusals {
            site.shop.define(&page(), &public(SERVE, &ingress, &edge))?;
            let plan = site.plan().await?;
            assert_matches!(plan.failures.as_slice(), [failure] if failure.contains(&subject), "{subject}: {case}");
            let report = connecting(site.names, web, site.apply()).await?;
            assert_matches!(report.failures.as_slice(), [failure] if failure.contains(&subject), "{subject}: {case}: {report:?}");
            let records = site.names.records().await;
            let led = records.iter().map(|record| text(record, "name")).filter(|name| [HOST, BESIDE].contains(name)).collect::<Vec<_>>();
            assert_eq!((led, report.released), (Vec::new(), BTreeSet::new()), "{case}");
        }
        Ok(())
    })
}

#[test]
fn a_name_answers_at_every_moment_it_moves_between_its_address_and_a_tunnel() -> Outcome {
    with_site("tunnel", ["web"], async |site| {
        let Site { shop, names } = site;
        let ([web], route) = (&shop.machines, ROUTE.parse::<Address>()?);
        let (direct, tunnel) = (json!({}), json!({ "edge": { "cloudflare.tunnel": {} } }));
        let publish = |edge: &Value| shop.define(&page(), &public(SERVE, &entrance(web, &[web.address()]), edge));
        let visitors = Visitors::new(names, [web], [HOST, BESIDE], "page")?;
        publish(&direct)?;
        site.converge().await?;

        publish(&tunnel)?;
        let announced = site.plan().await?;
        let interruptions = announced.interruptions();
        assert!(interruptions.contains_key(&route), "{interruptions:?}");
        assert_eq!(interruptions.values().max(), Some(&Interruption::None), "{interruptions:?}");
        let lag = names.lag()?;
        let changing = visitors.during(connecting(names, web, async {
            let applying = site.start()?.until(names.publishes(|record| text(record, "name") == HOST && is_proxied(record))).await?;
            applying.interrupted().await
        }));
        let interrupted = changing.await?;
        assert_eq!(ExitCode::try_from(interrupted.status), Ok(ExitCode::TempFail), "the name servers still give the former answer: {interrupted:?}");
        lag.end()?;

        let superseding = visitors.during(async {
            let applying = site.start()?.waiting().await?;
            let unlocked = shop.answer::<Value>(&["state", "unlock", "production"]).await?;
            assert_matches!(unlocked.pointer("/removed").and_then(Value::as_array).map(Vec::as_slice), Some([_, ..]), "{unlocked}");
            applying.ended(WITHIN).await
        });
        let superseded = superseding.await?;
        assert_eq!(ExitCode::try_from(superseded.status), Ok(ExitCode::TempFail), "an apply that lost its claim while it waited closes no entrance: {superseded:?}");
        visitors.during(site.converge()).await?;
        visitors.arrive().await?;
        assert_matches!(web.visit(80, HOST).await, Err(error) if error.status() == Some(StatusCode::NOT_FOUND), "the former address stays open");
        let components = web.components().await?;
        let [app, proxy] = [COPY, "ingress"].map(|component| component.parse::<Address>().ok().and_then(|address| components.get(&address)));
        let (app, proxy) = app.zip(proxy).ok_or_else(|| format!("the page or its entrance does not run: {components:?}"))?;
        let (named, origin) = (format!("Host: {HOST}"), format!("http://{}:8082/", proxy.get(..12).unwrap_or(proxy)));
        let posing = ["wget", "-qO-", "--header", &named, "--header", "X-Forwarded-For: 203.0.113.9", &origin].map(str::to_owned).into();
        let answer = web.docker.output(app, ExecConfig { cmd: Some(posing), ..ExecConfig::default() }).await;
        assert_eq!(answer.ok(), None, "an app gets the page as if it were the tunnel");

        publish(&direct)?;
        visitors.during(async { site.start()?.waiting().await?.killed().await }).await?;
        visitors.arrive().await?;
        expire_answers(shop).await?;
        visitors.forget();
        visitors.during(site.converge()).await?;
        visitors.arrive().await?;
        assert_eq!(visitors.visit_through_tunnel(HOST).await.ok(), None, "the former tunnel still leads to the page");
        assert_eq!(site.plan().await?.interruptions(), BTreeMap::new(), "changes after the last apply");
        let components = web.components().await?;
        assert!(!components.keys().any(|component| component.segments().contains(&Segment::Tunnel)), "a connector still runs although no name leads through its tunnel: {components:?}");
        Ok(())
    })
}

#[test]
fn a_private_name_leads_inside_with_a_certificate_to_check_and_answers_there_beside_a_public_route() -> Outcome {
    const OUTSIDE: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);
    with_site("inside", ["web"], async |site| {
        let Site { shop, names } = site;
        let [web] = &shop.machines;
        let root = names.start_authority(&shop.network).await?;
        let account = json!({ "email": "ops@example.test", "authority": { "directory": format!("https://{AUTHORITY}/dir") }, "profile": "default", "challenge": "dns" });
        let ingress = with(entrance(web, &[OUTSIDE]), &json!({ "certificates": account }));
        let define = |visibilities: &[&str]| {
            let routes = visibilities.iter().map(|visibility| json!({ "target": SERVE, "visibility": visibility })).collect::<Value>();
            shop.define(&page(), &with(public(SERVE, &ingress, &json!({})), &json!({ "networks": shop.networks(), "routes": routes })))
        };
        let addresses = async || {
            let records = names.records().await;
            records.iter().filter(|record| [text(record, "name"), text(record, "type")] == [HOST, "A"]).map(|record| text(record, "content").to_owned()).collect::<Vec<_>>()
        };
        let visitor = reqwest::Client::builder().no_proxy().tls_certs_only([root]).resolve(HOST, (web.address(), Ingress::PRIVATE_HTTPS_PORT).into()).timeout(WITHIN).build()?;
        let visit = async |url: String| visitor.get(url).send().await?.error_for_status()?.text().await;

        define(&["private"])?;
        site.converge().await?;
        assert_eq!(addresses().await, [web.address().to_string()], "where DNS leads a private name");
        assert_eq!([visit(private_url(HOST, "/")).await?, visit(format!("http://{HOST}:8081/")).await?], ["page"; 2]);
        assert_eq!(site.plan().await?.interruptions(), BTreeMap::new(), "changes after the last apply");

        define(&["private", "public"])?;
        site.converge().await?;
        assert_eq!(addresses().await, [OUTSIDE.to_string()], "where DNS leads a name with a public route");
        assert_eq!(visit(private_url(HOST, "/")).await?, "page", "the private route beside the public one");
        Ok(())
    })
}

#[test]
fn a_name_answers_at_every_moment_its_entrance_moves_to_another_machine() -> Outcome {
    with_site("moving", ["web", "edge"], async |site| {
        let Site { shop, names } = site;
        let [web, edge] = &shop.machines;
        let reserved = shop.network.subnet().hosts().nth(199).ok_or("the network has no spare address")?;
        edge.exec(&["ip", "address", "add", &format!("{reserved}/24"), "dev", "eth0"])?;
        let private = json!({ "networks": shop.networks(), "place": [{ "workload": SERVE, "on": "machine:web", "replicas": 1 }] });
        let enter = |at: &Machine, addresses: &[Ipv4Addr]| shop.define(&page(), &with(public(SERVE, &entrance(at, addresses), &json!({})), &private));
        enter(web, &[web.address()])?;
        site.converge().await?;

        let visitors = Visitors::new(names, [web], [HOST, BESIDE], "page")?;
        visitors.arrive().await?;
        enter(edge, &[edge.address(), reserved])?;
        visitors.during(async { site.start()?.waiting().await?.killed().await }).await?;
        visitors.arrive().await?;
        expire_answers(shop).await?;
        visitors.forget();
        visitors.during(site.converge()).await?;
        visitors.arrive().await?;
        assert_matches!(web.visit(80, HOST).await, Err(error) if error.is_connect(), "the former entrance still listens");
        Ok(())
    })
}

#[test]
fn a_name_leads_to_every_entrance_and_an_interrupted_change_goes_on_without_the_one_that_left() -> Outcome {
    with_site("shared", ["web", "edge"], async |site| {
        let Site { shop, names } = site;
        let [web, edge] = &shop.machines;
        let private = json!({ "networks": shop.networks(), "place": [{ "workload": SERVE, "on": "machine:edge", "replicas": 1 }] });
        let enter = |machines: &[&Machine]| {
            let entrances = machines.iter().map(|machine| json!({ "machine": format!("machine:{}", machine.name()), "addresses": [machine.address()] })).collect::<Vec<_>>();
            shop.define(&page(), &with(public(SERVE, &json!({ "entrances": entrances, "ttl": TTL.as_secs() }), &json!({})), &private))
        };
        let leads_to = |record: &Value, machine: &Machine| text(record, "name") == HOST && text(record, "content").parse() == Ok(machine.address());
        enter(&[edge])?;
        site.converge().await?;
        let visitors = Visitors::new(names, [edge], [HOST, BESIDE], "page")?;
        visitors.arrive().await?;

        enter(&[web, edge])?;
        let lag = names.lag()?;
        let interrupted = visitors.during(async { site.start()?.until(names.publishes(|record| leads_to(record, web))).await?.interrupted().await }).await?;
        assert_eq!(ExitCode::try_from(interrupted.status), Ok(ExitCode::TempFail), "the name servers still give the former answer: {interrupted:?}");
        lag.end()?;
        assert_eq!([web.visit(80, HOST).await?, edge.visit(80, HOST).await?], ["page"; 2], "a name leads to an entrance that does not serve it");

        enter(&[edge])?;
        visitors.during(async { site.start()?.waiting().await?.killed().await }).await?;
        let records = names.records().await;
        assert_eq!([web, edge].map(|machine| records.iter().any(|record| leads_to(record, machine))), [false, true], "{records:?}");
        assert_eq!(web.visit(80, HOST).await?, "page", "resolvers can still give the address of the entrance that left");
        expire_answers(shop).await?;
        visitors.forget();
        visitors.during(site.converge()).await?;
        visitors.arrive().await?;
        assert_matches!(web.visit(80, HOST).await, Err(error) if error.is_connect(), "the former entrance still listens");
        Ok(())
    })
}

#[rstest]
#[case::at_its_addresses("drained", json!({}))]
#[case::behind_a_tunnel("disconnected", json!({ "edge": { "cloudflare.tunnel": {} } }))]
fn a_drained_entrance_finishes_a_download_leaves_its_names_and_comes_back_without_a_failed_visit(#[case] purpose: &str, #[case] edge_of_host: Value) -> Outcome {
    with_site(purpose, ["web", "edge"], async |site| {
        let Site { shop, names } = site;
        let ([web, edge], tunnel) = (&shop.machines, format!("zone:{HOST}/tunnel").parse::<Address>()?);
        let private = json!({ "networks": shop.networks(), "place": [{ "workload": SERVE, "on": "machine:edge", "replicas": 1 }] });
        shop.define(&downloadable(), &with(public(SERVE, &entered([web, edge]), &edge_of_host), &private))?;
        connecting(names, web, connecting(names, edge, site.converge())).await?;

        let visitors = Visitors::new(names, [web, edge], [HOST, BESIDE], "halffull")?;
        visitors.arrive().await?;
        let leading = async || -> Outcome<_> {
            let records = names.records().await;
            let named = [web, edge].map(|machine| records.iter().any(|record| text(record, "name") == BESIDE && text(record, "content").parse() == Ok(machine.address())));
            Ok((named, [web.components().await?.contains_key(&tunnel), edge.components().await?.contains_key(&tunnel)]))
        };
        let (named, connected) = leading().await?;
        assert_eq!((named, connected), ([true; 2], [edge_of_host.get("edge").is_some(); 2]));
        let change = async |command: &str| visitors.during(connecting(names, web, site.output(&["machine", command, "production", "machine:web", "--json"]))).await;
        let changed = async |command: &str, is_led: bool, ended: Output| -> Outcome {
            let expected = ([is_led, true], [is_led && connected[0], connected[1]]);
            assert_eq!((ExitCode::try_from(ended.status), leading().await?), (Ok(ExitCode::Ok), expected), "{command}: {ended:?}");
            Ok(())
        };

        let copies = edge.components().await?;
        let copy = copies.get(&COPY.parse::<Address>()?).ok_or("no copy serves the download")?;
        let mut download = pin!(visitors.download(HOST, web));
        tokio::select! {
            biased;
            begun = eventually(async || edge.run(copy, &["test", "-e", "/tmp/begun"]).await) => drop(begun?),
            ended = &mut download => return Err(format!("the download ended before the drain: {ended:?}").into()),
        }
        let finishing = async {
            let left = async || {
                let ([is_named, _], _) = leading().await?;
                let is_led = is_named || names.connected().iter().any(|name| name == web.name());
                Ok((!is_led).ok_or("visitors are still led to the drained entrance")?)
            };
            eventually(left).await?;
            edge.run(copy, &["touch", "/tmp/finish"]).await?;
            download.await
        };
        let (drained, whole) = tokio::join!(change("drain"), finishing);
        let (drained, whole) = (drained?, whole?);
        assert_eq!(whole, "halffull", "the drain cut a download: {drained:?}");
        changed("drain", false, drained).await?;
        changed("return", true, change("return").await?).await?;
        assert_eq!([web.visit(80, BESIDE).await?, edge.visit(80, BESIDE).await?], ["halffull"; 2], "a name leads to an entrance that does not serve it");
        assert_eq!(site.plan().await?.interruptions(), BTreeMap::new(), "changes after the machine returned");
        Ok(())
    })
}

#[test]
fn an_entrance_whose_proxy_stops_leaves_its_name_and_comes_back_once_it_runs_without_an_apply() -> Outcome {
    const UNATTENDED: Duration = Duration::from_mins(4);
    let systems = Runtime::new()?;
    let shop = systems.block_on(async { Deployment::on("unserving", ["web", "edge"]).await?.with_shared_state().await })?;
    with_names(&shop, async |site| {
        let ([web, edge], names) = (&shop.machines, site.names);
        let private = json!({ "networks": shop.networks(), "place": [{ "workload": SERVE, "on": "machine:edge", "replicas": 1 }] });
        shop.define(&page(), &with(public(SERVE, &entered([web, edge]), &json!({})), &private))?;
        site.converge().await?;
        names.guide(edge)?;
        shop.install_controller(edge).await?;

        let led = async || {
            let records = names.records().await;
            records.iter().filter(|record| text(record, "name") == HOST).filter_map(|record| text(record, "content").parse::<Ipv4Addr>().ok()).collect::<BTreeSet<_>>()
        };
        let leads_to = async |entrances: &[&Machine]| -> Outcome {
            let expected = entrances.iter().map(|entrance| entrance.address()).collect::<BTreeSet<_>>();
            let reaching = async {
                while led().await != expected {
                    sleep(Duration::from_millis(250)).await;
                }
            };
            Ok(timeout(UNATTENDED, reaching).await.map_err(|elapsed| format!("{HOST} does not lead to {expected:?} alone: {elapsed}"))?)
        };
        let visit = async || -> Outcome {
            let addresses = led().await;
            let entrances = [web, edge].into_iter().filter(|entrance| addresses.contains(&entrance.address()));
            let pages = join_all(entrances.map(async |entrance| entrance.visit(80, HOST).await)).await;
            Ok(pages.iter().flatten().any(|page| page == "page").ok_or_else(|| format!("a visitor who tries every address of {HOST} gets {pages:?}"))?)
        };
        let stopping = async {
            let proxy = web.components().await?.remove(&Address::from(Segment::Ingress)).ok_or("no proxy runs on web")?;
            let start = Pause::before(0);
            let _repair = web.intercept(&start.point, starts_a_container)?;
            web.docker.api().stop_container(&proxy, None).await?;
            leads_to(&[edge]).await?;
            let status: Value = shop.answer(&["machine", "status", "production"]).await?;
            let told = ["/machines/machine:web/state", "/machines/machine:web/entrance/cause/kind"].map(|field| status.pointer(field).and_then(Value::as_str));
            assert_eq!(told, [Some("active"), Some("unserving")], "a machine that answers and whose proxy does not run: {status}");

            let repaired = timeout(UNATTENDED, start.during(pending::<!>())).await;
            repaired.map_err(|elapsed| format!("nobody starts the proxy again: {elapsed}"))??.resume();
            leads_to(&[web, edge]).await?;
            Ok(web.visit(80, HOST).await?)
        };
        let returned = undisturbed(visit, stopping).await.map_err(|error| format!("{error}\n{}", shop.controller_journals()))?;
        assert_eq!(returned, "page", "the name leads to an entrance that does not serve it");
        Ok(())
    })
}

#[test]
fn an_entrance_leaves_service_while_a_name_moves_from_its_address_to_a_tunnel() -> Outcome {
    with_site("underway", ["web", "edge"], async |site| {
        let Site { shop, names } = site;
        let [web, edge] = &shop.machines;
        let private = json!({ "networks": shop.networks(), "place": [{ "workload": SERVE, "on": "machine:edge", "replicas": 1 }] });
        let publish = |edge_of_host: &Value| shop.define(&page(), &with(public(SERVE, &entered([web, edge]), edge_of_host), &private));
        publish(&json!({}))?;
        site.converge().await?;
        let visitors = Visitors::new(names, [web, edge], [HOST, BESIDE], "page")?;
        visitors.arrive().await?;

        publish(&json!({ "edge": { "cloudflare.tunnel": {} } }))?;
        let lag = names.lag()?;
        let moving = async { site.start()?.until(names.publishes(|record| text(record, "name") == HOST && is_proxied(record))).await?.interrupted().await };
        let interrupted = visitors.during(connecting(names, web, connecting(names, edge, moving))).await?;
        assert_eq!(ExitCode::try_from(interrupted.status), Ok(ExitCode::TempFail), "the name servers still give the former answer: {interrupted:?}");
        lag.end()?;

        let drained = visitors.during(site.output(&["machine", "drain", "production", "machine:web", "--json"])).await?;
        let records = names.records().await;
        let led = records.iter().filter(|record| !is_proxied(record)).map(|record| (text(record, "name"), text(record, "content"))).collect::<BTreeSet<_>>();
        assert_eq!((ExitCode::try_from(drained.status), led), (Ok(ExitCode::Ok), BTreeSet::from([(BESIDE, edge.address().to_string().as_str())])), "{drained:?}");
        visitors.arrive().await?;
        Ok(())
    })
}

#[test]
fn a_tunnel_leads_past_a_lost_machine_that_still_runs_until_it_returns() -> Outcome {
    with_site("silent", ["web", "edge"], async |site| {
        let Site { shop, names } = site;
        let ([web, edge], tunnel) = (&shop.machines, format!("zone:{HOST}/tunnel").parse::<Address>()?);
        let through = |route: Value| with(route, &json!({ "target": SERVE, "edge": { "cloudflare.tunnel": {} } }));
        let environment = json!({
            "networks": shop.networks(),
            "place": [{ "workload": SERVE, "on": "machine:edge", "replicas": 1 }],
            "routes": [through(json!({})), through(json!({ "subdomain": "beside" }))]
        });
        shop.define(&page(), &with(public(SERVE, &entered([web, edge]), &json!({})), &environment))?;
        connecting(names, web, connecting(names, edge, site.converge())).await?;
        let visitors = Visitors::new(names, [web, edge], [HOST, BESIDE], "page")?;
        visitors.arrive().await?;
        let connectors = async || -> Outcome<_> { Ok([web.components().await?.remove(&tunnel), edge.components().await?.remove(&tunnel)]) };
        let [lost, renewed] = connectors().await?;
        assert_eq!(names.connected(), ["edge", "web"]);

        let outage = web.interrupt(Outage::Partition(vec![shop.network.gateway().into()])).await?;
        let fencing = connecting(names, edge, site.output(&["machine", "fence", "production", "machine:web", "--off", "--json"]));
        let fenced = visitors.during(fencing).await?;
        let [left, current] = connectors().await?;
        assert_eq!((names.connected(), &left), (vec!["edge".to_owned()], &lost), "the connector that nobody could stop leads nowhere: {fenced:?}");
        assert!(current.is_some() && current != renewed, "the other connector keeps the token that the lost one holds: {fenced:?}");

        outage.end().await?;
        let returning = eventually(async || {
            let returned = site.output(&["machine", "return", "production", "machine:web", "--json"]).await?;
            Ok((ExitCode::try_from(returned.status) == Ok(ExitCode::Ok)).ok_or_else(|| format!("{returned:?}"))?)
        });
        visitors.during(connecting(names, web, returning)).await?;
        let [returned, kept] = connectors().await?;
        assert_eq!((names.connected(), kept), (vec!["edge".to_owned(), "web".to_owned()], current), "a return leaves the other connector alone");
        assert!(returned.is_some() && returned != left, "a machine that returned connects with the former token");
        assert_eq!(site.plan().await?.interruptions(), BTreeMap::new(), "changes after the machine returned");
        Ok(())
    })
}

#[test]
fn the_only_entrance_answers_at_the_address_of_its_new_server_without_an_apply() -> Outcome {
    const BOX: &str = "container:box";
    with_site_on(Network::public()?, "replaced", ["edge"], async |site| {
        let Site { shop, names } = site;
        let ([edge], incus) = (&shop.machines, Incus::serve(shop).await?);
        let serve = answering("box");
        let boxed = json!({ "id": BOX, "image": BUSYBOX, "command": serve.get("entry"), "port": serve.get("port"), "keep": serve.get("keep") });
        let environment = json!({
            "machines": [edge.declaration(), incus.order("web")],
            "containers": [boxed],
            "routes": [{ "target": SERVE }, { "target": BOX, "subdomain": "beside" }],
            "place": [{ "workload": SERVE, "on": "machine:web", "replicas": 1 }, { "workload": BOX, "on": "machine:web" }]
        });
        shop.define(&page(), &with(public(SERVE, &json!({ "entrances": "machine:web", "ttl": TTL.as_secs() }), &json!({})), &environment))?;
        site.converge().await?;
        let pages = async |server: &Machine| -> Outcome<_> { Ok([server.visit(80, HOST).await?, server.visit(80, BESIDE).await?]) };
        let former = shop.machine(incus.server("web")?)?;
        assert_eq!(pages(&former).await?, ["page", "box"]);

        incus.lose("web").await?;
        let replaced = site.output(&["machine", "replace", "production", "machine:web", "--apply", "--json"]).await?;
        let server = shop.machine(incus.server("web")?)?;
        let records = names.records().await;
        let led = records.iter().map(|record| (text(record, "name"), text(record, "content"))).collect::<BTreeSet<_>>();
        let address = server.address().to_string();
        assert_ne!(server.address(), former.address(), "the new server has the address of the former one");
        assert_eq!((ExitCode::try_from(replaced.status), led), (Ok(ExitCode::Ok), BTreeSet::from([(HOST, address.as_str()), (BESIDE, address.as_str())])), "{replaced:?}");
        assert_eq!(pages(&server).await?, ["page", "box"], "{replaced:?}");
        assert_eq!(site.plan().await?.interruptions(), BTreeMap::new(), "changes after the machine was replaced");
        Ok(())
    })
}

#[test]
fn a_drained_entrance_that_starts_with_another_address_never_leads_a_name_to_its_former_one() -> Outcome {
    with_site_on(Network::public()?, "readdressed", ["edge"], async |site| {
        let Site { shop, names } = site;
        let ([edge], incus) = (&shop.machines, Incus::serve(shop).await?);
        let environment = json!({
            "machines": [edge.declaration(), incus.order("web")],
            "mesh": { "wireguard.network": { "range": "10.77.0.0/24" } },
            "place": [{ "workload": SERVE, "on": "machine:edge", "replicas": 1 }]
        });
        let ingress = json!({ "entrances": ["machine:web", "machine:edge"], "ttl": TTL.as_secs() });
        shop.define(&page(), &with(public(SERVE, &ingress, &json!({})), &environment))?;
        site.converge().await?;
        let former = shop.machine(incus.server("web")?)?;
        let visitors = Visitors::new(names, [edge], [HOST, BESIDE], "page")?;
        visitors.arrive().await?;

        let drained = visitors.during(site.output(&["machine", "drain", "production", "machine:web", "--off", "--json"])).await?;
        assert_eq!(ExitCode::try_from(drained.status), Ok(ExitCode::Ok), "{drained:?}");
        incus.readdress("web").await?;
        let returning = visitors.during(site.output(&["machine", "return", "production", "machine:web", "--json"]));
        let returned = tokio::select! {
            biased;
            () = names.publishes(|record| text(record, "content").parse() == Ok(former.address())) => Err("a name leads to an address that can belong to somebody else".into()),
            returned = returning => returned,
        }?;
        let server = shop.machine(incus.server("web")?)?;
        let records = names.records().await;
        let led = records.iter().filter(|record| text(record, "name") == HOST).filter_map(|record| text(record, "content").parse::<Ipv4Addr>().ok()).collect::<BTreeSet<_>>();
        assert_eq!((ExitCode::try_from(returned.status), led), (Ok(ExitCode::Ok), BTreeSet::from([server.address(), edge.address()])), "{returned:?}");
        assert_eq!([server.visit(80, HOST).await?, edge.visit(80, HOST).await?], ["page"; 2]);
        Ok(())
    })
}

#[test]
fn a_failed_move_off_a_tunnel_leaves_every_visitor_with_the_former_page() -> Outcome {
    with_site("returned", ["web"], async |site| {
        let Site { shop, names } = site;
        let ([web], container) = (&shop.machines, "container:page");
        let publish = |word: &str, edge: &Value| {
            let serve = answering(word);
            let page = json!({ "id": container, "image": BUSYBOX, "command": serve.get("entry"), "port": serve.get("port"), "keep": serve.get("keep") });
            shop.define(&json!([]), &with(public(container, &entrance(web, &[web.address()]), edge), &json!({ "containers": [page] })))
        };
        publish("original", &json!({ "edge": { "cloudflare.tunnel": {} } }))?;
        connecting(names, web, site.converge()).await?;
        let before = web.components().await?;
        let proxy = before.get(&"ingress".parse::<Address>()?).ok_or("no proxy serves the page")?;

        let (point, upload) = (Fault::LostReply.at(0), format!("/containers/{proxy}/archive"));
        let interception = web.intercept(&point, move |method, uri| *method == Method::PUT && uri.path().ends_with(&upload))?;
        publish("candidate", &json!({}))?;
        let visitors = Visitors::new(names, [web], [HOST, BESIDE], "original")?;
        let report = visitors.during(site.apply()).await?;
        assert!(point.is_reached(), "the proxy took its new routes in another way: {report:?}");
        assert_matches!(report.failures.as_slice(), [_, ..], "{report:?}");
        drop(interception);
        visitors.arrive().await?;
        assert_eq!(web.components().await?, before, "{report:?}");
        Ok(())
    })
}

#[tokio::test]
async fn every_entrance_serves_the_next_version_or_all_keep_the_former_one() -> Outcome {
    let shop = Deployment::on("entrances", ["web", "edge"]).await?;
    let [web, edge] = &shop.machines;
    let entrances = |entrances: Value| with(shop.routed(SERVE), &json!({ "ingress": { "entrances": entrances } }));
    let define = |word: &str, environment: &Value| shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering(word) }))]), environment);
    let pages = async || -> Outcome<_> { Ok([web.served("example.org").await?, edge.served("example.org").await?]) };
    let both = entrances(json!(["machine:web", "machine:edge"]));
    define("original", &both)?;
    shop.converge().await?;
    assert_eq!(pages().await?, ["original"; 2], "one of the entrances does not lead to the copies on the other machine");

    let point = Fault::LostReply.at(0);
    let interception = edge.intercept(&point, writes_the_routes)?;
    define("candidate", &both)?;
    let report = shop.apply().await?;
    assert!(point.is_reached(), "the second entrance took its new routes in another way: {report:?}");
    assert_matches!(report.failures.as_slice(), [_, ..], "{report:?}");
    assert_eq!(pages().await?, ["original"; 2], "{report:?}");
    drop(interception);
    shop.converge().await?;
    assert_eq!(pages().await?, ["candidate"; 2]);

    define("candidate", &entrances(json!("machine:web")))?;
    shop.converge().await?;
    assert_eq!(web.served("example.org").await?, "candidate");
    assert_matches!(edge.served("example.org").await, Err(error) if error.is_connect(), "the former entrance still listens");
    Ok(())
}

#[tokio::test]
async fn an_address_leads_to_the_app_that_took_it_from_another_after_one_apply() -> Outcome {
    let shop = Deployment::on("handover", ["web"]).await?;
    let [web] = &shop.machines;
    let apps = ["blog", "web"].map(|name| app(name, &json!({}), &json!({ "serve": answering(name) })));
    for owner in ["blog", "web", "blog"] {
        shop.define(&json!(apps), &shop.routed(&format!("app:{owner}/process:serve")))?;
        shop.converge().await?;
        assert_eq!(web.served("example.org").await?, owner);
    }
    Ok(())
}

#[test]
fn a_public_port_stays_open_until_the_last_version_that_answers_there_has_left() -> Outcome {
    with_site("closing", ["web"], async |site| {
        let shop = site.shop;
        let [web] = &shop.machines;
        let zone = json!({ "zone": { "cloudflare.zone": { "id": format!("zone:{HOST}") } }, "ingress": entrance(web, &[web.address()]) });
        let closed = with(shop.routed(SERVE), &zone);
        let open = with(closed.clone(), &json!({ "routes": [{ "target": SERVE, "visibility": "private" }, { "target": SERVE }] }));
        let define = |process: Value, environment: &Value| shop.define(&json!([app("web", &json!({}), &json!({ "serve": process }))]), environment);
        define(answering("former"), &open)?;
        site.converge().await?;
        assert_eq!(web.visit(80, HOST).await?, "former");

        let failing = json!({ "keep": { "ready": { "tcp": 9, "within": "2s" }, "stop": { "signal": "KILL", "within": "1s" } } });
        define(with(answering("next"), &failing), &closed)?;
        let report = site.apply().await?;
        assert_matches!(report.failures.as_slice(), [_, ..], "{report:?}");
        assert_eq!(web.visit(80, HOST).await?, "former", "{report:?}");

        define(answering("next"), &closed)?;
        site.converge().await?;
        assert_eq!(web.served(HOST).await?, "next");
        assert_matches!(web.visit(80, HOST).await, Err(error) if error.is_connect(), "the entrance still listens for visitors that nobody answers");
        Ok(())
    })
}

#[tokio::test]
async fn an_entrance_that_joins_reaches_a_copy_that_runs_on_and_one_that_left_no_longer_does() -> Outcome {
    let shop = Deployment::on("joining", ["web", "edge"]).await?;
    let [web, edge] = &shop.machines;
    let place = json!([{ "workload": SERVE, "on": "machine:edge", "replicas": 1 }]);
    let define = |entrances: Value| shop.define(&page(), &with(shop.routed(SERVE), &json!({ "ingress": { "entrances": entrances }, "place": place })));
    let process = SERVE.parse::<Address>()?;
    let copy = async || -> Outcome<_> { Ok(edge.components().await?.into_iter().find(|(component, _)| process.contains(component)).ok_or("no copy runs")?.1) };
    define(json!("machine:edge"))?;
    shop.converge().await?;
    let running = copy().await?;
    let endpoints = edge.exec(&["docker", "port", &running, "8080/tcp"])?;
    let endpoint = endpoints.lines().next().ok_or("the copy has no port on its machine")?;
    let is_reached = || web.exec(&["timeout", "5", "bash", "-c", r#"exec 3<>"/dev/tcp/${0%:*}/${0##*:}""#, endpoint]).is_ok();
    assert!(!is_reached(), "a machine that leads nobody there reaches the copy");

    define(json!(["machine:edge", "machine:web"]))?;
    shop.converge().await?;
    assert_eq!([web.served("example.org").await?, edge.served("example.org").await?], ["page"; 2]);
    assert_eq!((copy().await?, is_reached()), (running.clone(), true), "the copy was replaced for an entrance that joins");

    define(json!("machine:edge"))?;
    shop.converge().await?;
    assert_eq!((edge.served("example.org").await?.as_str(), copy().await?), ("page", running));
    assert!(!is_reached(), "an entrance that left still reaches the copy");
    Ok(())
}

#[tokio::test]
async fn a_download_ends_whole_while_the_last_route_and_its_entrance_go() -> Outcome {
    let shop = Deployment::start("download").await?;
    let [web] = &shop.machines;
    let apps = downloadable();
    shop.define(&apps, &with(shop.routed(SERVE), &json!({ "place": [] })))?;
    shop.converge().await?;
    let copies = web.components().await?;
    let copy = copies.get(&COPY.parse::<Address>()?).ok_or("no copy serves the download")?;
    let inspected = |copy: &str| -> io::Result<BTreeSet<String>> { Ok(web.exec(&["docker", "inspect", copy])?.lines().map(|line| line.trim().to_owned()).collect()) };
    let started = inspected(copy)?;

    let visitor = web.browser("example.org").timeout(WITHIN).build()?;
    let asked = visitor.get(private_url("example.org", "/download")).send().await?;
    let mut download = asked.error_for_status()?;
    let begun = download.chunk().await?.unwrap_or_default();
    shop.define(&apps, &json!({ "networks": shop.networks() }))?;
    let finishing = async {
        let closed = async || match web.served("example.org").await {
            Err(error) if error.is_connect() => Ok(()),
            answer => Err(format!("the entrance still takes requests: {answer:?}").into()),
        };
        eventually(closed).await?;
        web.run(copy, &["touch", "/tmp/finish"]).await?;
        Outcome::Ok(download.bytes().await?)
    };
    let (converged, rest) = tokio::join!(web.changes(shop.converge()), finishing);
    let ((), events) = converged?;
    let next = inspected(&web.copy(SERVE).await?)?;
    let rest = rest.map_err(|error| format!("{error}, after {events:#?}. Its container changed in {:#?}", &started ^ &next))?;
    assert_eq!([begun, rest].concat(), b"halffull", "the proxy left before its last answer ended: {events:#?}");
    assert_eq!(web.components().await?.keys().map(ToString::to_string).collect::<Vec<_>>(), [COPY], "the entrance is still there");
    Ok(())
}

// --- [BACKENDS]

#[tokio::test]
async fn visitors_never_meet_a_copy_that_answers_in_part_and_one_that_stalls_starts_again() -> Outcome {
    let shop = Deployment::start("partial").await?;
    let [web] = &shop.machines;
    let routes = json!([{ "target": SERVE, "visibility": "private" }, { "target": "app:api/process:serve", "subdomain": "api", "visibility": "private" }]);
    let environment = with(shop.routed(SERVE), &json!({ "routes": routes, "place": [] }));
    let define = |body: &str| {
        let [page, api] =
            [("web", StatusCode::OK, body), ("api", StatusCode::NOT_FOUND, "complete")].map(|(name, stalled, body)| app(name, &json!({}), &json!({ "serve": responding(stalled, body) })));
        shop.define(&json!([page, api]), &environment)
    };
    let pages = async || -> Outcome<_> { Ok([web.served("example.org").await?, web.served("api.example.org").await?]) };
    define("complete")?;
    shop.converge().await?;
    let (copies, serving) = (web.components().await?, pages().await?);

    define("cut")?;
    let refused = shop.apply().await?;
    assert_matches!(refused.failures.as_slice(), [_, ..], "{refused:?}");
    assert_eq!((web.components().await?, pages().await?), (copies.clone(), serving.clone()), "{refused:?}");

    let stalled = copies.iter().filter(|(address, _)| matches!(address.root(), Segment::App(_))).map(|(_, id)| id.clone()).collect::<BTreeSet<_>>();
    web.supervises(stalled.len())?;
    let begun = Timestamp::now().as_second().to_string();
    for id in &stalled {
        web.run(id, &["mkfifo", "/tmp/stalled"]).await?;
    }
    let filters = HashMap::from([("container".to_owned(), stalled.iter().cloned().collect()), ("event".to_owned(), vec!["start".to_owned()])]);
    let restarts = web.docker.api().events(Some(EventsOptions { since: Some(begun), until: None, filters: Some(filters) })).take(stalled.len());
    let restarted = timeout(Duration::from_mins(1), restarts.try_collect::<Vec<_>>()).await.map_err(|elapsed| {
        let unit = format!("{}{}.service", service_prefix(&shop.project), HostDuty::Supervisor);
        let journal = web.exec(&["journalctl", "--no-pager", "--lines=20", "--unit", &unit]).unwrap_or_else(|error| error.to_string());
        format!("the stalled copies {stalled:?} went on: {elapsed}\n{journal}")
    })??;
    assert_eq!(restarted.into_iter().filter_map(|event| event.actor?.id).collect::<BTreeSet<_>>(), stalled);
    assert_eq!((eventually(pages).await?, web.components().await?), (serving, copies));
    Ok(())
}

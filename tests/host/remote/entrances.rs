use core::assert_matches;
use core::error::Error;
use core::net::SocketAddr;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::process::{Output, Stdio};
use std::sync::Arc;

use bollard::models::ExecConfig;
use bollard::query_parameters::EventsOptions;
use futures::TryStreamExt;
use futures::future::join;
use http::{Method, StatusCode};
use jiff::Timestamp;
use rstest::rstest;
use rustix::process::Signal;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::time::{interval, sleep, timeout};
use zirbana::daemon::LIVENESS;
use zirbana::literal;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts_tests::{Outcome, Shelf};
use zirbana_deployment::changes::comparison::{Field, Reading};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::plan::drift;
use zirbana_docker::{Label, Project, networks};
use zirbana_faults::{Fault, Line};
use zirbana_service_manager::supervision::Stop;
use zirbana_state::{Holder, Scope, StateFailure};

use super::reach::{interruptions, supplied, texts};
use crate::support::machine::{Machine, WITHIN, answering, app, internet, with};
use crate::support::names::{Names, is_proxied, text};
use crate::support::{BUSYBOX, Report, signal_worker, unique};

// --- [VALUES] --------------------------------------------------------------------------

const TUNNELS: &str = "/client/v4/accounts/023e105f4ecef8ad9ca31a8372d0c353/cfd_tunnel";
const HOST: &str = "example.test";
const ROUTE: &str = "route:example.test";

// --- [TYPES] ---------------------------------------------------------------------------

struct Entrances<'run> {
    names: &'run Names,
    machine: &'run Machine,
}

impl Entrances<'_> {
    async fn leads_to_a_tunnel(&self) -> bool { self.names.records().await.iter().any(|record| text(record, "name") == HOST && is_proxied(record)) }

    async fn tunnelled(&self) -> Option<String> {
        let tunnel = self.names.held(TUNNELS).await.pointer("/0/id")?.as_str()?.to_owned();
        let held = self.names.held(&format!("{TUNNELS}/{tunnel}/configurations")).await;
        let rule = held.pointer("/config/ingress")?.as_array()?.iter().find(|rule| text(rule, "hostname") == HOST)?;
        rule.get("service")?.as_str().map(str::to_owned)
    }

    async fn serving(&self) -> [Option<String>; 2] {
        let through = async |service: &str| self.machine.visited(HOST, service).await.ok();
        let tunnelled = match self.tunnelled().await {
            Some(service) => through(&service).await,
            None => None,
        };
        [tunnelled, through(&format!("http://{}:80", self.machine.private)).await]
    }

    fn engine(&self, arguments: &[&str]) -> Result<Command, Box<dyn Error>> { self.names.entered(self.machine.engine(arguments).envs(internet())) }

    fn applying(&self) -> Result<Child, Box<dyn Error>> { Ok(self.engine(&["apply", "production"])?.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?) }

    async fn apply(&self) -> Outcome<Report> { Report::read(&timeout(WITHIN, self.engine(&["apply", "--json", "production"])?.output()).await??) }

    async fn answered(&self, arguments: &[&str]) -> Result<Value, Box<dyn Error>> {
        let Output { stdout, stderr, .. } = timeout(WITHIN, self.engine(arguments)?.output()).await??;
        Ok(zirbana::decoding::read(&stdout).map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&stderr)))?)
    }

    async fn planned(&self) -> Result<Value, Box<dyn Error>> { self.answered(&["plan", "--json", "production"]).await }

    async fn unlocked(&self) -> Result<(), Box<dyn Error>> {
        while self.answered(&["state", "unlock", "--json", "production"]).await?.pointer("/removed").and_then(Value::as_array).is_none_or(Vec::is_empty) {
            sleep(Duration::from_millis(250)).await;
        }
        Ok(())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn responding(port: u16, within: zirbana::quantities::Duration, response: &str) -> Value {
    let listen = format!(r#"rm -f /tmp/stalled && exec nc -lk -p {port} -e sh -c "$1""#);
    let request = r#"read -r method path _ && [ "$method" = GET ] && [ "$path" = / ] || exit
        while read -r line && [ ${#line} -gt 1 ]; do :; done
        headers() { printf 'HTTP/1.1 %s\r\nContent-Length: 8\r\nConnection: close\r\n\r\n' "$1"; }"#;
    json!({ "port": port, "entry": ["sh", "-c", listen, "serve", format!("{request}\n{response}")], "keep": { "ready": { "tcp": port, "within": within }, "stop": { "within": "1s" } } })
}

fn public_routes(target: &str, edge: &Value, ingress: &Value) -> Value {
    json!({
        "zone": { "cloudflare.zone": { "id": format!("zone:{HOST}") } },
        "ingress": with(json!({ "machine": "machine:web", "addresses": ["203.0.113.7"], "ttl": 30 }), ingress),
        "routes": [with(json!({ "target": target }), edge), { "target": target, "subdomain": "beside" }]
    })
}

fn define(machine: &Machine, edge: &Value, ingress: &Value) -> io::Result<()> {
    let process = "app:web/process:serve";
    let environment = with(machine.routed(process), &public_routes(process, edge, ingress));
    machine.define(&json!([app("web", &json!({}), &json!({ "serve": answering("page") }))]), &environment)
}

fn with_zone(purpose: &str, run: impl AsyncFnOnce(Entrances<'_>) -> Outcome) -> Outcome {
    let shelf = Shelf::cloudflare(|objects| {
        objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": HOST, "name_servers": ["ns.test"], "plan": { "legacy_id": "enterprise" } }));
        objects.stock("certificate_packs", "zones/shop/ssl/certificate_packs", &json!([{ "hosts": [HOST, "*.example.test"], "status": "active" }]));
        objects.stock("custom_certificates", "zones/shop/custom_certificates", &json!([]));
    });
    let names = Names::new(HOST, shelf)?;
    let cloud = names.clone();
    supplied(
        purpose,
        |_| cloud,
        "CLOUDFLARE_API_TOKEN",
        async |machine| {
            names.start(&machine.docker).await?;
            run(Entrances { names: &names, machine }).await
        },
    )
}

async fn expires(machine: &Machine) -> Result<Option<Timestamp>, Box<dyn Error>> {
    let state = machine.state().await?;
    let cached = state.record(&ROUTE.parse()?).and_then(|record| record.outputs()?.values.get("published")?.pointer("/publication/cached")?.as_array());
    let until = cached.into_iter().flatten().map(|held| text(held, "until").parse::<Timestamp>()).collect::<Result<Vec<_>, _>>()?;
    Ok(until.into_iter().max().filter(|last| *last > Timestamp::now()))
}

async fn expire(machine: &Machine, until: Timestamp) -> Result<(), Box<dyn Error>> {
    let [user, host, program, command] = ["1000", "laptop", "zirbana", "apply"].map(str::to_owned);
    let claim = machine.store().open(&literal!(Name, "production"), Scope::everything(), &Holder { user, host, program, command, started: Timestamp::now() }).await?;
    let route = ROUTE.parse::<Address>()?;
    let changing = claim.update(|state| {
        let outputs = state.records.get_mut(&route).and_then(|record| record.outputs_mut());
        let cached = outputs.and_then(|held| held.values.get_mut("published")?.pointer_mut("/publication/cached")?.as_array_mut());
        cached.into_iter().flatten().filter_map(Value::as_object_mut).for_each(|held| drop(held.insert("until".to_owned(), json!(until))));
        Ok::<_, StateFailure>(())
    });
    let changed = changing.await;
    claim.release().await?;
    Ok(changed?)
}

async fn switched(entrances: &Entrances<'_>, edge: &Value, is_tunnelled: bool) -> Result<(), Box<dyn Error>> {
    let page = || Some("page".to_owned());
    define(entrances.machine, edge, &Value::Null)?;
    let plan = entrances.planned().await?;
    let mut stopped = entrances.applying()?;
    let answered_anew = async {
        while entrances.leads_to_a_tunnel().await != is_tunnelled {
            sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(WITHIN, answered_anew).await?;
    signal_worker(&stopped, Signal::INT)?;
    timeout(WITHIN, stopped.wait()).await??;
    assert_eq!(entrances.serving().await, [page(), page()], "the apply stopped once the record had changed, and it leads to a tunnel: {is_tunnelled}");

    let mut cut = entrances.applying()?;
    for _ in 0..20 {
        assert_eq!(entrances.serving().await, [page(), page()], "resolvers hold both answers, and the record leads to a tunnel: {is_tunnelled}");
        sleep(Duration::from_millis(250)).await;
    }
    let announced = interruptions(&plan);
    assert!(announced.contains_key(ROUTE) && announced.values().all(|interruption| *interruption == "none"), "nobody noticed the change: {plan}");
    let recorded = async {
        while expires(entrances.machine).await?.is_none() {
            sleep(Duration::from_millis(250)).await;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(WITHIN, recorded).await??;
    signal_worker(&cut, Signal::KILL)?;
    cut.wait().await?;

    let until = Timestamp::now() + Duration::from_secs(20);
    expire(entrances.machine, until).await?;
    let mut superseded = entrances.applying()?;
    let visited = async {
        while Timestamp::now() + Duration::from_secs(2) < until {
            assert_eq!(entrances.serving().await, [page(), page()], "the next apply waits for the rest of the time");
            sleep(Duration::from_millis(250)).await;
        }
    };
    let unlocking = async {
        sleep(Duration::from_secs(10)).await;
        timeout(WITHIN, entrances.unlocked()).await?
    };
    let (unlocked, ()) = join(unlocking, visited).await;
    unlocked?;
    let ended = timeout(WITHIN, superseded.wait()).await??;
    assert_eq!((ended.success(), entrances.serving().await), (false, [page(), page()]), "an apply that lost its claim while it waited closes no entrance");
    entrances.apply().await?.whole()?;
    assert_eq!(entrances.serving().await, if is_tunnelled { [page(), None] } else { [None, page()] }, "the former entrance is closed");
    let settled = entrances.planned().await?;
    assert_eq!(interruptions(&settled), BTreeMap::new(), "nothing is left to change: {settled}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [BACKENDS]

#[tokio::test]
async fn a_truncated_success_response_keeps_the_previous_release_serving() -> Result<(), Box<dyn Error>> {
    const PARTIAL_FILE: u8 = 18;
    let machine = Machine::with_engine("truncated").await?;
    let environment = with(machine.routed("app:web/process:serve"), &json!({ "place": [] }));
    let deploy = |serve: Value| machine.define(&json!([app("web", &json!({}), &json!({ "serve": serve }))]), &environment);
    let page = unique("original");
    deploy(answering(&page))?;
    machine.converge().await?;
    let original = machine.running().await?;
    let port = 8080;
    deploy(responding(port, WITHIN.try_into()?, &format!(r#"headers "{}" && printf cut"#, StatusCode::OK)))?;
    let transfer = async {
        let helper = Project::helper(machine.project.namespace.clone());
        let label = format!("{}={helper}", helper.namespace.key(Label::Project));
        let filters = HashMap::from([("label".to_owned(), vec![label])]);
        let mut events = pin!(machine.docker.api().events(Some(EventsOptions { since: Some(Timestamp::now().as_second().to_string()), until: None, filters: Some(filters) })));
        let endpoint = format!(".{}:{port}/", machine.project.network().name);
        let mut probe = None;
        while let Some(event) = events.try_next().await? {
            let Some((action, mut fields)) = event.action.zip(event.actor.and_then(|actor| actor.attributes)) else { continue };
            let Some(id) = fields.remove("execID") else { continue };
            match action.as_str() {
                "exec_die" if probe.as_ref() == Some(&id) => return Ok::<_, Box<dyn Error>>(fields.get("exitCode").ok_or("Docker omitted the probe exit code")?.parse::<u8>()?),
                _ if action.ends_with(&endpoint) => probe = Some(id),
                _ => (),
            }
        }
        Err("Docker ended its events before the probe finished".into())
    };
    let (observed, applied) = tokio::join!(biased; timeout(WITHIN, transfer), machine.apply());
    let report = applied?;
    let code = observed.map_err(|error| format!("waiting for the candidate's ingress probe: {error}, {report:?}"))??;
    assert_eq!((code, report.status.map(ExitCode::try_from)), (PARTIAL_FILE, Some(Ok(ExitCode::DataErr))), "{report:?}");
    assert_matches!(report.failures.as_slice(), [_, ..] if report.released.is_empty(), "{report:?}");
    assert_eq!(machine.running().await?, original, "{report:?}");
    assert_eq!(machine.served("example.org").await?, page);
    Ok(())
}

#[rstest]
#[case::success(StatusCode::OK)]
#[case::fallback(StatusCode::NOT_FOUND)]
#[tokio::test]
async fn a_copy_that_stalls_after_accepted_headers_restarts_without_an_apply(#[case] status: StatusCode) -> Result<(), Box<dyn Error>> {
    let machine = Machine::with_engine("stalled").await?;
    let environment = with(machine.routed("app:web/process:serve"), &json!({ "place": [] }));
    let port = 8080;
    let response = format!(
        r#"[ -p /tmp/stalled ] && {{ headers "{status}"; exec cat /tmp/stalled; }}
        headers "{}"; printf complete"#,
        StatusCode::OK
    );
    let serve = responding(port, "10s".parse()?, &response);
    machine.define(&json!([app("web", &json!({}), &json!({ "serve": serve }))]), &environment)?;
    machine.converge().await?;
    let running = machine.running().await?;
    let id = running.get("app.web.serve.1").ok_or("the routed copy is missing")?;
    let page = machine.served("example.org").await?;
    let held = machine.docker.container(id).await?.ok_or("the routed copy disappeared")?;
    let ip = networks::addresses(&held, &machine.project.network().name).next().ok_or("the routed copy has no network address")?;
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?;
    let request = client.get(format!("http://{}/", SocketAddr::new(ip, port))).header(http::header::HOST, "example.org");
    let restart = async {
        let filters = HashMap::from([("container".to_owned(), vec![id.clone()]), ("event".to_owned(), vec!["restart".to_owned()])]);
        let mut events = pin!(machine.docker.api().events(Some(EventsOptions { since: Some(Timestamp::now().as_second().to_string()), until: None, filters: Some(filters) })));
        let event = timeout(Duration::from_secs(45), events.try_next()).await.map_err(|error| {
            let unit = format!("{}{LIVENESS}.service", service_prefix(&machine.project));
            let journal = machine.exec(&["journalctl", "--no-pager", "-n", "20", "-u", &unit]).unwrap_or_else(|failure| failure.to_string());
            format!("waiting for Docker to report a restart of {id} after a stalled {status} response: {error}\n{journal}")
        })??;
        event.ok_or("Docker closed its events before the restart")?;
        Ok::<_, Box<dyn Error>>(())
    };
    let stall = async {
        let cmd = ["mkfifo", "/tmp/stalled"].map(str::to_owned);
        machine.docker.output(id, ExecConfig { cmd: Some(cmd.into()), ..ExecConfig::default() }).await?;
        let stalled = request.send().await?;
        assert_eq!(stalled.status(), status);
        assert_matches!(stalled.bytes().await, Err(error) if error.is_timeout());
        Ok::<_, Box<dyn Error>>(())
    };
    let (observed, triggered) = tokio::join!(biased; restart, stall);
    triggered.and(observed)?;
    let serving = async {
        let mut visits = interval(Duration::from_secs(1));
        loop {
            visits.tick().await;
            if let Ok(answer) = machine.served("example.org").await {
                break answer;
            }
        }
    };
    let recovered = timeout(Duration::from_secs(20), serving).await.map_err(|error| format!("waiting for example.org through ingress after Docker restarted {id}: {error}"))?;
    assert_eq!((machine.running().await?, recovered), (running, page));
    Ok(())
}

// --- [ROLLBACK]

#[test]
fn a_failed_container_switch_keeps_the_previous_page_where_visitors_arrive_and_shows_no_candidate() -> Outcome {
    with_zone("listeners", async |entrances| {
        let machine = entrances.machine;
        let unit = literal!(Name, "page");
        let target = Address::from(Segment::Container(unit.clone()));
        let publish = |page: &str, edge: &Value| {
            let web = answering(page);
            let container = json!({ "id": target, "image": BUSYBOX, "command": web.get("entry"), "port": web.get("port"), "keep": web.get("keep") });
            let environment = with(json!({ "containers": [container] }), &public_routes(&target.to_string(), edge, &Value::Null));
            machine.define(&json!([]), &environment)
        };
        let original = unique("original");
        publish(&original, &json!({ "edge": { "cloudflare.tunnel": {} } }))?;
        entrances.apply().await?.whole()?;
        let page = Some(original.as_str());
        assert_eq!(entrances.serving().await.each_ref().map(Option::as_deref), [page, None]);
        let running = machine.running().await?;
        let previous = running.get::<str>(unit.as_ref()).ok_or("the serving container is missing")?;
        let proxy = running.get("ingress.proxy").ok_or("the serving proxy is missing")?;
        let upload = format!("/containers/{proxy}/archive");
        let line = Arc::new(Line::new(Fault::Unanswered, 0));
        machine.through(&line, move |method, uri| *method == Method::PUT && uri.path().ends_with(&upload))?;
        publish(&unique("candidate"), &Value::Null)?;
        let report = entrances.apply().await?;
        let ingress = target.child(Segment::Ingress);
        let blocked = report.withheld.get(ROUTE).ok_or_else(|| format!("DNS publication did not wait for the switch: {report:?}"))?;
        assert_matches!((line.met(), report.failures.as_slice()), (1.., [_]) if blocked.contains_key(&ingress.to_string()), "{report:?}");
        assert_eq!(machine.running().await?.get::<str>(unit.as_ref()), Some(previous), "{report:?}");
        let [tunnelled, direct] = entrances.serving().await;
        assert_eq!((tunnelled.as_deref(), direct.is_none_or(|shown| shown == original)), (page, true), "the records still lead to the tunnel: {report:?}");
        Ok(())
    })
}

// --- [DNS]

#[test]
fn a_direct_route_needs_a_ttl_the_zone_can_serve_before_the_first_apply() -> Outcome {
    with_zone("ttl", async |entrances| {
        let planned = async |ttl: u32| -> Outcome<_> {
            define(entrances.machine, &Value::Null, &json!({ "ttl": ttl }))?;
            let plan = entrances.planned().await?;
            let failures = plan.get("failures").and_then(Value::as_array).ok_or("the plan omitted failures")?;
            let blocked = plan.get("changes").ok_or("the plan omitted changes")?.is_null();
            Ok((failures.len(), blocked, interruptions(&plan).contains_key(ROUTE)))
        };
        let (minimum, maximum) = (30, 86_400);
        let refused = (1, true, false);
        let publishes = (0, false, true);
        assert_eq!([planned(minimum - 1).await?, planned(minimum).await?, planned(maximum).await?, planned(maximum + 1).await?], [refused, publishes, publishes, refused]);
        Ok(())
    })
}

#[test]
fn changing_one_address_lifetime_reports_only_the_affected_setting() -> Outcome {
    with_zone("lifetimes", async |entrances| {
        let addresses = ["203.0.113.7", "203.0.113.8"];
        let (initial, edited, desired) = (30, 60, 120);
        let publish = |ttl| define(entrances.machine, &Value::Null, &json!({ "addresses": addresses, "ttl": ttl }));
        publish(initial)?;
        entrances.apply().await?.whole()?;
        let records = entrances.names.records().await;
        let row = records.iter().find(|record| text(record, "name") == HOST && text(record, "content") == addresses[1]).ok_or("missing second address")?;
        let client = Client::connect("token")?;
        let batch = client.request(Method::POST, ["zones", "shop", "dns_records", "batch"])?;
        client.write::<Value>(batch.json(&json!({ "patches": [{ "id": row.get("id"), "ttl": edited }] }))).await?;
        publish(desired)?;
        let plan = entrances.planned().await?;
        let report = drift::Report::deserialize(plan.get("drift").ok_or("the plan omitted drift")?)?;
        let routes = report.differences.iter().filter(|difference| difference.address.kind() == Kind::Route);
        let changed = routes.flat_map(|route| route.fields.iter().filter(|field| field.is_drifted()).map(move |field| (&route.address, field)));
        let live = BTreeMap::from([(addresses[0], initial), (addresses[1], edited)]);
        let [declared, recorded, observed] = [json!(desired), json!(initial), json!(live)].map(Reading::Value);
        let expected = Field { name: format!("{HOST}. A.ttl"), declared, recorded, observed };
        assert_eq!(changed.collect::<Vec<_>>(), [(&ROUTE.parse::<Address>()?, &expected)], "{report}");
        Ok(())
    })
}

#[test]
fn a_covered_name_that_changes_its_entrance_is_served_at_both_until_the_former_answer_has_expired() -> Outcome {
    with_zone("entrances", async |entrances| {
        define(entrances.machine, &json!({ "subdomain": "v1.api", "edge": { "cloudflare.tunnel": {} } }), &Value::Null)?;
        let failures = texts(&entrances.planned().await?, "failures");
        let refusals = failures.iter().map(|failure| ["v1.api.example.test", "*.example.test"].map(|name| failure.contains(name))).collect::<Vec<_>>();
        assert_eq!(refusals, [[true; 2]], "a tunnel hostname that no certificate of its zone covers is refused: {failures:?}");
        define(entrances.machine, &Value::Null, &Value::Null)?;
        entrances.apply().await?.whole()?;
        assert_eq!(entrances.serving().await, [None, Some("page".to_owned())], "a direct route has one entrance");
        Box::pin(switched(&entrances, &json!({ "edge": { "cloudflare.tunnel": {} } }), true)).await?;
        Box::pin(switched(&entrances, &json!({}), false)).await
    })
}

#[test]
fn a_cancelled_apply_leaves_the_wait_for_its_records_to_the_next_one() -> Outcome {
    with_zone("spreading", async |entrances| {
        let Entrances { names, machine } = &entrances;
        define(machine, &Value::Null, &Value::Null)?;
        names.withhold();
        let mut applying = entrances.engine(&["apply", "production"])?.stdout(Stdio::null()).spawn()?;
        let mut reported = applying.stderr.take().ok_or("the apply has no error stream")?;
        let written = async {
            while names.records().await.iter().all(|record| text(record, "name") != HOST) {
                sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::select! {
            reached = timeout(WITHIN, written) => reached?,
            ended = applying.wait() => {
                let (status, mut reason) = (ended?, String::new());
                reported.read_to_string(&mut reason).await?;
                return Err(format!("the apply ended before it wrote its records, {status}: {reason}").into());
            }
        }
        signal_worker(&applying, Signal::INT)?;
        let ended = timeout(<Stop>::GRACE / 2, applying.wait()).await.map_err(|_| "the cancelled apply went on waiting for the name servers")??;
        assert!(!ended.success(), "the records of {HOST} are not served yet, and the apply ended with {ended}");
        names.spread().await?;
        entrances.apply().await?.whole()?;
        assert_eq!(entrances.serving().await, [None, Some("page".to_owned())], "the next apply goes on with the records that were written");
        Ok(())
    })
}

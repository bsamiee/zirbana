use core::error::Error;
use core::sync::atomic::{AtomicU32, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::process::{Output, Stdio};
use std::sync::Arc;

use futures::future::join;
use http::{Method, StatusCode};
use jiff::Timestamp;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, reply};
use zirbana_docker_tests::{Object, docker};
use zirbana_state::{Holder, Scope, StateFailure};

use super::reach::{interruptions, supplied};
use crate::support::machine::{Machine, WITHIN, answering, app, internet, with};
use crate::support::{Report, home, own, unique};

// --- [VALUES] --------------------------------------------------------------------------

const NAME_SERVER: &str = "registry.k8s.io/coredns/coredns:v1.15.0@sha256:0a9d8c8ddf34347eb59aad9a8784f0710de88d6d112726d11d271f9bc6daca26";

const ENTER: &str = r#"mount --bind "$0" /etc/resolv.conf && exec "$@""#;

const TOKEN: &str =
    "eyJhIjoiMDIzZTEwNWY0ZWNlZjhhZDljYTMxYTgzNzJkMGMzNTMiLCJ0IjoiZjcwZmY5ODUtYTRlZi00NjQzLWJiYmMtNGEwZWQ0ZmM4NDE1IiwicyI6Ik1EQXdNREF3TURBd01EQXdNREF3TURBd01EQXdNREF3TURBd01EQXdNREE9In0=";

const TUNNELS: &str = "/client/v4/accounts/023e105f4ecef8ad9ca31a8372d0c353/cfd_tunnel";
const RECORDS: &str = "/client/v4/zones/shop/dns_records";
const HOST: &str = "example.test";
const ROUTE: &str = "route:example.test";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Names {
    shelf: Arc<Shelf>,
    serial: Arc<AtomicU32>,
    folder: Arc<TempDir>,
}

#[async_trait::async_trait]
impl Cloud for Names {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (path, is_read) = (request.uri().path().to_owned(), *request.method() == Method::GET);
        let shown = |result: &Value| reply(StatusCode::OK, json!({ "success": true, "result": result }).to_string());
        match path.strip_suffix("/connections").filter(|_| is_read) {
            Some(tunnel) => {
                let held = self.held(&format!("{tunnel}/configurations")).await;
                shown(&json!([{ "id": "connector", "config_version": held.get("version"), "conns": [{}] }]))
            }
            None if path.ends_with("/token") => shown(&json!(TOKEN)),
            None => {
                let answer = self.shelf.answer(request).await;
                match self.serve().await {
                    Ok(()) => answer,
                    Err(error) => reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
                }
            }
        }
    }

    async fn reset(&self) -> Outcome {
        self.shelf.reset().await?;
        Ok(self.serve().await?)
    }

    fn is_near(&self) -> bool { false }
}

impl Names {
    fn new() -> io::Result<Self> {
        let shelf = Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": HOST, "name_servers": ["ns.test"] })));
        Ok(Self { shelf: Arc::new(shelf), serial: Arc::default(), folder: Arc::new(home()?) })
    }

    fn start(&self, machine: &Machine) -> io::Result<()> {
        let (address, name) = (machine.private.replacen("10.", "127.", 1), unique("name-server"));
        let block = |zone: &str, serves: &str| format!("{zone} {{\n    bind {address}\n    {serves}\n}}\n");
        let blocks = [block("test", "file parent"), block(HOST, "file zone {\n        reload 1s\n    }"), block(".", "forward . /etc/resolv.conf")];
        let parent = format!("$TTL 300\n@ SOA ns hostmaster 1 3600 600 86400 60\n@ NS ns\nns A {address}\nexample NS ns\n");
        let files = [("Corefile", blocks.concat()), ("parent", parent), ("resolv.conf", format!("nameserver {address}\n"))];
        files.iter().try_for_each(|(file, text)| fs_err::write(self.folder.path().join(file), text))?;
        own(&machine.docker, &[Object::Named(&name)])?;
        let volume = format!("{}:/names:ro", self.folder.path().display());
        docker(&["run", "--detach", "--name", &name, "--network", "host", "--user", "0", "--volume", &volume, "--workdir", "/names", NAME_SERVER], "").map(drop)
    }

    async fn held(&self, path: &str) -> Value {
        let answer = self.shelf.answer(Request::builder().uri(path).body(Bytes::new()).unwrap_or_default()).await;
        let answered = str::from_utf8(answer.body()).ok().and_then(|text| text.parse::<Value>().ok());
        answered.and_then(|answered| answered.get("result").cloned()).unwrap_or_default()
    }

    async fn serve(&self) -> io::Result<()> {
        let records = self.held(RECORDS).await;
        let served = records.as_array().into_iter().flatten().map(|record| {
            let ttl = record.get("ttl").and_then(Value::as_u64).unwrap_or_default();
            let [name, kind, content] = ["name", "type", "content"].map(|field| text(record, field));
            if is_proxied(record) { format!("{name}. 300 A 104.16.0.1\n") } else { format!("{name}. {ttl} {kind} {content}\n") }
        });
        let (served, zone) = (served.collect::<String>(), self.folder.path().join("zone"));
        let known = fs_err::read_to_string(&zone).unwrap_or_default();
        if known.split_once("\n\n").is_none_or(|(_, listed)| listed != served) {
            let serial = self.serial.fetch_add(1, Ordering::Relaxed);
            fs_err::write(&zone, format!("$TTL 300\n@ SOA ns.test. hostmaster {serial} 3600 600 86400 60\n@ NS ns.test.\n\n{served}"))?;
        }
        Ok(())
    }

    async fn leads_to_a_tunnel(&self) -> bool { self.held(RECORDS).await.as_array().into_iter().flatten().any(|record| text(record, "name") == HOST && is_proxied(record)) }

    async fn tunnelled(&self) -> Option<String> {
        let tunnel = self.held(TUNNELS).await.pointer("/0/id")?.as_str()?.to_owned();
        let held = self.held(&format!("{TUNNELS}/{tunnel}/configurations")).await;
        let rule = held.pointer("/config/ingress")?.as_array()?.iter().find(|rule| text(rule, "hostname") == HOST)?;
        rule.get("service")?.as_str().map(str::to_owned)
    }

    async fn entrances(&self, machine: &Machine) -> [Option<String>; 2] {
        let through = async |service: &str| machine.visited(HOST, service).await.ok();
        let tunnelled = match self.tunnelled().await {
            Some(service) => through(&service).await,
            None => None,
        };
        [tunnelled, through(&format!("http://{}:80", machine.private)).await]
    }

    fn engine(&self, machine: &Machine, arguments: &[&str]) -> Result<Command, Box<dyn Error>> {
        let (engine, mut entered) = (machine.engine(arguments), Command::new("unshare"));
        let stated = engine.as_std();
        entered.args(["--user", "--map-root-user", "--mount", "sh", "-c", ENTER]).arg(self.folder.path().join("resolv.conf")).arg(stated.get_program()).args(stated.get_args());
        entered.env_clear().envs(stated.get_envs().filter_map(|(name, value)| Some((name, value?)))).envs(internet());
        entered.current_dir(stated.get_current_dir().ok_or("the engine runs in a checkout")?);
        entered.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        Ok(entered)
    }

    fn applying(&self, machine: &Machine) -> Result<Child, Box<dyn Error>> { Ok(self.engine(machine, &["apply", "production"])?.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?) }

    async fn applied(&self, machine: &Machine) -> Result<(), Box<dyn Error>> { Report::read(&timeout(WITHIN, self.engine(machine, &["apply", "--json", "production"])?.output()).await??)?.whole() }

    async fn planned(&self, machine: &Machine) -> Result<Value, Box<dyn Error>> {
        let Output { stdout, stderr, .. } = timeout(WITHIN, self.engine(machine, &["plan", "--json", "production"])?.output()).await??;
        Ok(zirbana::decoding::read(&stdout).map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&stderr)))?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn text<'value>(value: &'value Value, field: &str) -> &'value str { value.get(field).and_then(Value::as_str).unwrap_or_default() }

fn is_proxied(record: &Value) -> bool { record.get("proxied").and_then(Value::as_bool).unwrap_or_default() }

fn define(machine: &Machine, edge: &Value) -> io::Result<()> {
    let process = "app:web/process:serve";
    let entrances = json!({
        "zone": { "cloudflare.zone": { "id": format!("zone:{HOST}") } },
        "ingress": { "machine": "machine:web", "addresses": ["203.0.113.7"], "ttl": 30 },
        "routes": [with(json!({ "target": process }), edge), { "target": process, "subdomain": "beside" }]
    });
    machine.define(&Value::from(vec![app("web", &json!({}), &json!({ "serve": answering("page") }))]), &with(machine.routed(process), &entrances))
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
        let outputs = state.records.get_mut(&route).and_then(|record| record.standing.as_mut()?.outcome.as_mut()?.as_mut().ok());
        let cached = outputs.and_then(|held| held.values.get_mut("published")?.pointer_mut("/publication/cached")?.as_array_mut());
        cached.into_iter().flatten().filter_map(Value::as_object_mut).for_each(|held| drop(held.insert("until".to_owned(), json!(until))));
        Ok::<_, StateFailure>(())
    });
    let changed = changing.await;
    claim.release().await?;
    Ok(changed?)
}

async fn switched(names: &Names, machine: &Machine, edge: &Value, is_tunnelled: bool) -> Result<(), Box<dyn Error>> {
    let page = || Some("page".to_owned());
    define(machine, edge)?;
    let plan = names.planned(machine).await?;
    let mut stopped = names.applying(machine)?;
    let answered_anew = async {
        while names.leads_to_a_tunnel().await != is_tunnelled {
            sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(WITHIN, answered_anew).await?;
    kill_process(stopped.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the apply ended before the record changed")?, Signal::INT)?;
    timeout(WITHIN, stopped.wait()).await??;
    assert_eq!(names.entrances(machine).await, [page(), page()], "the apply stopped once the record had changed, and it leads to a tunnel: {is_tunnelled}");

    let mut cut = names.applying(machine)?;
    for _ in 0..20 {
        assert_eq!(names.entrances(machine).await, [page(), page()], "resolvers hold both answers, and the record leads to a tunnel: {is_tunnelled}");
        sleep(Duration::from_millis(250)).await;
    }
    let announced = interruptions(&plan);
    assert!(announced.contains_key(ROUTE) && announced.values().all(|interruption| *interruption == "none"), "nobody noticed the change: {plan}");
    let recorded = async {
        while expires(machine).await?.is_none() {
            sleep(Duration::from_millis(250)).await;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(WITHIN, recorded).await??;
    cut.kill().await?;

    let until = Timestamp::now() + Duration::from_secs(20);
    expire(machine, until).await?;
    let visited = async {
        while Timestamp::now() + Duration::from_secs(2) < until {
            assert_eq!(names.entrances(machine).await, [page(), page()], "the next apply waits for the rest of the time");
            sleep(Duration::from_millis(250)).await;
        }
    };
    let (applied, ()) = join(names.applied(machine), visited).await;
    applied?;
    assert!(Timestamp::now() >= until, "the former entrance closed before its answer expired");
    assert_eq!(names.entrances(machine).await, if is_tunnelled { [page(), None] } else { [None, page()] }, "the former entrance is closed");
    let settled = names.planned(machine).await?;
    assert_eq!(interruptions(&settled), BTreeMap::new(), "nothing is left to change: {settled}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_name_that_changes_its_entrance_is_served_at_both_until_the_former_answer_has_expired() -> Outcome {
    let names = Names::new()?;
    let cloud = names.clone();
    supplied(
        "entrances",
        |_| cloud,
        "CLOUDFLARE_API_TOKEN",
        async |machine| {
            names.start(machine)?;
            define(machine, &json!({}))?;
            names.applied(machine).await?;
            assert_eq!(names.entrances(machine).await, [None, Some("page".to_owned())], "a direct route has one entrance");
            Box::pin(switched(&names, machine, &json!({ "edge": { "cloudflare.tunnel": {} } }), true)).await?;
            Box::pin(switched(&names, machine, &json!({}), false)).await
        },
    )
}

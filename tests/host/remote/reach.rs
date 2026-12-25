use core::error::Error;
use core::sync::atomic::{AtomicU32, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::{env, io};

use futures::future::join;
use http::{Method, StatusCode};
use jiff::Timestamp;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::runtime::Runtime;
use tokio::time::{sleep, timeout};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, connected, reply};
use zirbana_docker_tests::{Object, docker};
use zirbana_state::{Holder, Scope, StateFailure};

use crate::support::machine::{Machine, WITHIN, app, internet, with};
use crate::support::{Report, own, unique};

// --- [VALUES] --------------------------------------------------------------------------

const NAME_SERVER: &str = "registry.k8s.io/coredns/coredns:v1.15.0@sha256:0a9d8c8ddf34347eb59aad9a8784f0710de88d6d112726d11d271f9bc6daca26";

const ENTER: &str = r#"mount --bind "$0" /etc/resolv.conf && exec "$@""#;

const TOKEN: &str =
    "eyJhIjoiMDIzZTEwNWY0ZWNlZjhhZDljYTMxYTgzNzJkMGMzNTMiLCJ0IjoiZjcwZmY5ODUtYTRlZi00NjQzLWJiYmMtNGEwZWQ0ZmM4NDE1IiwicyI6Ik1EQXdNREF3TURBd01EQXdNREF3TURBd01EQXdNREF3TURBd01EQXdNREE9In0=";

const TUNNELS: &str = "/client/v4/accounts/023e105f4ecef8ad9ca31a8372d0c353/cfd_tunnel";
const RECORDS: &str = "/client/v4/zones/shop/dns_records";
const HOST: &str = "example.test";

const STORING: &str = "public.ecr.aws/docker/library/registry:3@sha256:b16f50434f3fc0f545c4b340b166b0d80f229c027859729bff1407396d006586";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Mesh(String);

#[async_trait::async_trait]
impl Cloud for Mesh {
    async fn answer(&self, _: Request<Bytes>) -> Reply {
        reply(StatusCode::OK, json!([{ "id": "p1", "name": "web", "ip": self.0, "connected": true, "approval_required": false, "groups": null }]).to_string())
    }

    fn is_near(&self) -> bool { false }
}

#[derive(Debug, Clone)]
struct Names {
    shelf: Arc<Shelf>,
    serial: Arc<AtomicU32>,
    folder: PathBuf,
}

#[async_trait::async_trait]
impl Cloud for Names {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (path, is_read) = (request.uri().path().to_owned(), *request.method() == Method::GET);
        let shown = |result: Value| reply(StatusCode::OK, json!({ "success": true, "result": result }).to_string());
        match path.strip_suffix("/connections").filter(|_| is_read) {
            Some(tunnel) => {
                let version = self.held(&format!("{tunnel}/configurations")).await["version"].take();
                shown(json!([{ "id": "connector", "config_version": version, "conns": [{}] }]))
            }
            None if path.ends_with("/token") => shown(json!(TOKEN)),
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
    async fn start(machine: &Machine) -> Result<Self, Box<dyn Error>> {
        let shelf = Shelf::cloudflare(|objects| objects.stock("zones", "zones/shop", &json!({ "id": "shop", "name": HOST, "name_servers": ["ns.test"] })));
        let names = Self { shelf: Arc::new(shelf), serial: Arc::default(), folder: machine.path("names") };
        let (address, name) = (machine.private.replacen("10.", "127.", 1), unique("name-server"));
        let block = |zone: &str, serves: &str| format!("{zone} {{\n    bind {address}\n    {serves}\n}}\n");
        let blocks = [block("test", "file parent"), block(HOST, "file zone {\n        reload 1s\n    }"), block(".", "forward . /etc/resolv.conf")];
        let parent = format!("$TTL 300\n@ SOA ns hostmaster 1 3600 600 86400 60\n@ NS ns\nns A {address}\nexample NS ns\n");
        fs_err::create_dir(&names.folder)?;
        for (file, text) in [("Corefile", blocks.concat()), ("parent", parent), ("resolv.conf", format!("nameserver {address}\n"))] {
            fs_err::write(names.folder.join(file), text)?;
        }
        names.reset().await?;
        own(&machine.docker, &[Object::Named(&name)])?;
        let volume = format!("{}:/names:ro", names.folder.display());
        docker(&["run", "--detach", "--name", &name, "--network", "host", "--user", "0", "--volume", &volume, "--workdir", "/names", NAME_SERVER], "")?;
        Ok(names)
    }

    async fn held(&self, path: &str) -> Value {
        let answer = self.shelf.answer(Request::builder().uri(path).body(Bytes::new()).unwrap_or_default()).await;
        str::from_utf8(answer.body()).ok().and_then(|text| text.parse::<Value>().ok()).map_or_default(|mut answer| answer["result"].take())
    }

    async fn records(&self) -> Vec<Value> { self.held(RECORDS).await.as_array().cloned().unwrap_or_default() }

    async fn serve(&self) -> io::Result<()> {
        let served = self.records().await.into_iter().map(|record| match record["proxied"].as_bool() {
            Some(true) => format!("{}. 300 A 104.16.0.1\n", record["name"].as_str().unwrap_or_default()),
            _ => format!("{}. {} {} {}\n", record["name"].as_str().unwrap_or_default(), record["ttl"], record["type"].as_str().unwrap_or_default(), record["content"].as_str().unwrap_or_default()),
        });
        let served = served.collect::<String>();
        let known = fs_err::read_to_string(self.folder.join("zone")).unwrap_or_default();
        if known.split_once("\n\n").is_none_or(|(_, records)| records != served) {
            let serial = self.serial.fetch_add(1, Ordering::Relaxed);
            fs_err::write(self.folder.join("zone"), format!("$TTL 300\n@ SOA ns.test. hostmaster {serial} 3600 600 86400 60\n@ NS ns.test.\n\n{served}"))?;
        }
        Ok(())
    }

    async fn leads_to_a_tunnel(&self) -> bool { self.records().await.iter().any(|record| record["name"] == HOST && record["proxied"] == true) }

    async fn tunnelled(&self) -> Option<String> {
        let tunnel = self.held(TUNNELS).await.pointer("/0/id")?.as_str()?.to_owned();
        let held = self.held(&format!("{TUNNELS}/{tunnel}/configurations")).await;
        let rule = held.pointer("/config/ingress")?.as_array()?.iter().find(|rule| rule["hostname"] == HOST)?;
        rule["service"].as_str().map(str::to_owned)
    }

    fn engine(&self, machine: &Machine, arguments: &[&str]) -> Result<Command, Box<dyn Error>> {
        let (engine, mut entered) = (machine.engine(arguments), Command::new("unshare"));
        let stated = engine.as_std();
        entered.args(["--user", "--map-root-user", "--mount", "sh", "-c", ENTER]).arg(self.folder.join("resolv.conf")).arg(stated.get_program()).args(stated.get_args());
        entered.env_clear().envs(stated.get_envs().filter_map(|(name, value)| Some((name, value?)))).envs(internet());
        entered.current_dir(stated.get_current_dir().ok_or("the engine runs in a checkout")?);
        entered.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        Ok(entered)
    }

    async fn applied(&self, machine: &Machine) -> Result<(), Box<dyn Error>> { Report::read(&timeout(WITHIN, self.engine(machine, &["apply", "--json", "production"])?.output()).await??)?.whole() }

    async fn planned(&self, machine: &Machine) -> Result<Value, Box<dyn Error>> {
        let Output { stdout, stderr, .. } = timeout(WITHIN, self.engine(machine, &["plan", "--json", "production"])?.output()).await??;
        Ok(zirbana::decoding::read(&stdout).map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&stderr)))?)
    }

    async fn entrances(&self, machine: &Machine) -> [Option<String>; 2] {
        let through = async |service: String| machine.visited(HOST, &service).await.ok();
        let tunnelled = match self.tunnelled().await {
            Some(service) => through(service).await,
            None => None,
        };
        [tunnelled, through(format!("http://{}:80", machine.private)).await]
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn reached(machine: &Machine, cloud: impl Cloud + 'static, run: impl FnOnce(&Runtime) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let known = fs_err::read(env::var_os("SSL_CERT_FILE").unwrap_or_else(|| "/etc/ssl/certs/ca-certificates.crt".into()))?;
    connected(cloud, |_, runtime| {
        let both = machine.path("authorities.pem");
        fs_err::write(&both, [known, fs_err::read(env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?)?].join(&b'\n'))?;
        let tokens = ["NETBIRD_TOKEN", "CLOUDFLARE_API_TOKEN"].map(|name| (name, Some("token".into())));
        let variables = tokens.into_iter().chain([("SSL_CERT_FILE", Some(both.into_os_string())), ("NO_PROXY", Some("public.ecr.aws,.cloudfront.net".into()))]).collect::<Vec<_>>();
        temp_env::with_vars(variables, || run(runtime))
    })
}

async fn expires(machine: &Machine) -> Result<Option<Timestamp>, Box<dyn Error>> {
    let state = machine.state().await?;
    let cached = state.record(&format!("route:{HOST}").parse()?).and_then(|record| record.outputs()?.values.get("published")?.pointer("/publication/cached")?.as_array()).cloned();
    let until = cached.into_iter().flatten().filter_map(|held| held["until"].as_str().map(str::parse::<Timestamp>)).collect::<Result<Vec<_>, _>>()?;
    Ok(until.into_iter().max().filter(|until| *until > Timestamp::now()))
}

async fn expire(machine: &Machine, until: Timestamp) -> Result<(), Box<dyn Error>> {
    let [user, host, program, command] = ["1000", "laptop", "zirbana", "apply"].map(str::to_owned);
    let claim = machine.store().open(&literal!(Name, "production"), Scope::everything(), &Holder { user, host, program, command, started: Timestamp::now() }).await?;
    let route = format!("route:{HOST}").parse::<Address>()?;
    let changed = claim.update(|state| {
        let outputs = state.records.get_mut(&route).and_then(|record| record.standing.as_mut()?.outcome.as_mut()?.as_mut().ok());
        let cached = outputs.and_then(|outputs| outputs.values.get_mut("published")?.pointer_mut("/publication/cached")?.as_array_mut());
        cached.into_iter().flatten().for_each(|held| held["until"] = json!(until));
        Ok::<_, StateFailure>(())
    });
    let changed = changed.await;
    claim.release().await?;
    Ok(changed?)
}

fn answering(word: &str, port: u16) -> Value {
    let script = format!("mkdir /www && printf '{word}' > /www/index.html && exec httpd -f -p {port} -h /www");
    json!({ "entry": ["sh", "-c", script], "port": port, "keep": { "ready": { "http": "/" } } })
}

fn texts(plan: &Value, field: &str) -> Vec<String> { plan.get(field).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect() }

fn interruptions(plan: &Value) -> BTreeMap<&str, &str> {
    let changes = plan.get("changes").and_then(Value::as_array).into_iter().flatten();
    let changes = changes.filter(|change| !matches!(change.get("action").and_then(Value::as_str), Some("check" | "keep")));
    changes.filter_map(|change| Some((change.get("address")?.as_str()?, change.get("interruption")?.as_str()?))).collect()
}

fn stopped_first(events: &[String], former: &str, next: &str) -> bool {
    let at = |action: &str, id: &str| events.iter().position(|event| event.starts_with(&format!("{action} {id}")));
    at("die", former).zip(at("start", next)).is_some_and(|(ended, started)| ended < started)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_plan_says_who_reaches_a_route_and_refuses_one_that_nobody_can() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("reach").await?;
    let apps = Value::from(vec![app("web", &json!({ "files": { "bucket": { "public": true } } }), &json!({ "serve": answering("first", 8080) }))]);
    let private = machine.routed("app:web/process:serve");
    let everybody = json!({ "routes": [{ "target": "app:web/process:serve" }] });
    let refusal = |plan: &Value| texts(plan, "failures").into_iter().filter(|failure| failure.contains("the route example.org")).count();
    let mut planned = Vec::new();
    for environment in [&private, &with(private.clone(), &json!({ "networks": [] })), &with(private.clone(), &everybody)] {
        machine.define(&apps, environment)?;
        planned.push(machine.plan().await?);
    }
    let [reached, unreached, public] = planned.as_slice() else { return Err("three environments were planned".into()) };
    assert_eq!((reached.pointer("/exposure/private"), refusal(reached)), (Some(&json!([machine.private])), 0), "{reached}");
    assert_eq!((unreached.pointer("/exposure/private"), refusal(unreached)), (Some(&json!([])), 1), "{unreached}");
    let open = public.pointer("/exposure/public").and_then(Value::as_array).ok_or("the plan names the public addresses")?;
    assert!(!open.iter().any(|address| address == &json!(machine.private) || address.as_str().is_some_and(|address| address.starts_with("127."))), "{public}");
    assert_eq!(refusal(public), usize::from(open.is_empty()), "{public}");
    assert_eq!(texts(reached, "notes").iter().filter(|note| note.contains("app:web/bucket:files is public")).count(), 1, "{reached}");
    Ok(())
}

#[test]
fn a_private_route_is_served_over_a_mesh_alone() -> Result<(), Box<dyn Error>> {
    let beside = Runtime::new()?;
    let started = beside.block_on(Machine::start("mesh"))?;
    let served = |runtime: &Runtime| {
        runtime.block_on(async {
            let environment = with(started.routed("app:web/process:serve"), &json!({ "networks": [] }));
            started.define_in(&json!({ "netbird.network": { "endpoint": "https://netbird.example/api" } }), &Value::from(vec![app("web", &json!({}), &json!({ "serve": answering("a page", 8080) }))]), &environment)?;
            let plan = started.plan().await?;
            assert_eq!(plan.pointer("/exposure/private"), Some(&json!([started.private])), "{:?} {plan}", texts(&plan, "notes"));
            started.converge().await?;
            assert_eq!(started.served("example.org").await?, "a page");
            Ok(())
        })
    };
    reached(&started, Mesh(started.private.clone()), served)
}

#[test]
fn a_name_that_changes_its_entrance_is_served_at_both_until_the_former_answer_has_expired() -> Result<(), Box<dyn Error>> {
    let beside = Runtime::new()?;
    let machine = beside.block_on(Machine::start("entrances"))?;
    let names = beside.block_on(Names::start(&machine))?;
    let page = || Some("a page".to_owned());
    let define = |edge: &Value| {
        let process = "app:web/process:serve";
        let entrances = json!({
            "zone": { "cloudflare.zone": { "id": format!("zone:{HOST}") } },
            "ingress": { "machine": "machine:web", "addresses": ["203.0.113.7"], "ttl": 30 },
            "routes": [with(json!({ "target": process }), edge), { "target": process, "subdomain": "beside" }]
        });
        machine.define(&Value::from(vec![app("web", &json!({}), &json!({ "serve": answering("a page", 8080) }))]), &with(machine.routed(process), &entrances))
    };
    let switched = async || -> Result<(), Box<dyn Error>> {
        define(&json!({}))?;
        names.applied(&machine).await?;
        assert_eq!(names.entrances(&machine).await, [None, page()], "a direct route has one entrance");
        for (edge, is_tunnelled) in [(json!({ "edge": { "cloudflare.tunnel": {} } }), true), (json!({}), false)] {
            define(&edge)?;
            let plan = names.planned(&machine).await?;
            let mut stopped = names.engine(&machine, &["apply", "--json", "production"])?.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
            let answered_anew = async {
                while names.leads_to_a_tunnel().await != is_tunnelled {
                    sleep(Duration::from_millis(100)).await;
                }
            };
            timeout(WITHIN, answered_anew).await?;
            kill_process(stopped.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the apply ended before the record changed")?, Signal::INT)?;
            timeout(WITHIN, stopped.wait()).await??;
            assert_eq!(names.entrances(&machine).await, [page(), page()], "the apply stopped once the record had changed, and it leads to a tunnel: {is_tunnelled}");

            let mut cut = names.engine(&machine, &["apply", "--json", "production"])?.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
            for _ in 0..20 {
                assert_eq!(names.entrances(&machine).await, [page(), page()], "resolvers hold both answers, and the record leads to a tunnel: {is_tunnelled}");
                sleep(Duration::from_millis(250)).await;
            }
            let announced = interruptions(&plan);
            assert!(announced.contains_key("route:example.test") && announced.values().all(|interruption| *interruption == "none"), "nobody noticed the change: {plan}");

            let recorded = async {
                while expires(&machine).await?.is_none() {
                    sleep(Duration::from_millis(250)).await;
                }
                Ok::<_, Box<dyn Error>>(())
            };
            timeout(WITHIN, recorded).await??;
            cut.kill().await?;

            let until = Timestamp::now() + Duration::from_secs(20);
            expire(&machine, until).await?;
            let visited = async {
                while Timestamp::now() + Duration::from_secs(2) < until {
                    assert_eq!(names.entrances(&machine).await, [page(), page()], "the next apply waits for the rest of the time");
                    sleep(Duration::from_millis(250)).await;
                }
            };
            let (applied, ()) = join(names.applied(&machine), visited).await;
            applied?;
            assert!(Timestamp::now() >= until, "the former entrance closed before its answer expired");
            assert_eq!(names.entrances(&machine).await, if is_tunnelled { [page(), None] } else { [None, page()] }, "the former entrance is closed");
            let settled = names.planned(&machine).await?;
            assert_eq!(interruptions(&settled), BTreeMap::new(), "nothing is left to change: {settled}");
        }
        Ok(())
    };
    reached(&machine, names.clone(), |runtime| runtime.block_on(switched()))
}

#[tokio::test]
async fn a_plan_announces_an_interruption_exactly_where_the_old_copy_stops_first() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("interruptions").await?;
    let apps = |word: &str, memory: &str| {
        let waiting = json!({ "entry": ["sh", "-c", format!("echo {word}; exec sleep infinity")] });
        let stored = json!({ "id": "app:stored", "source": { "image": { "reference": STORING } }, "processes": { "serve": waiting } });
        let limited = json!({ "entry": ["sleep", "infinity"], "memory": memory });
        let processes = [("web", answering(word, 8080)), ("fixed", answering(word, 18_080)), ("limited", limited)];
        Value::from(processes.into_iter().map(|(name, process)| app(name, &json!({}), &json!({ "serve": process }))).chain([stored]).collect::<Vec<_>>())
    };
    let environment = with(machine.routed("app:web/process:serve"), &json!({ "place": [] }));
    machine.define(&apps("first", "64MiB"), &environment)?;
    machine.converge().await?;
    let before = machine.running().await?;

    let everybody = json!({ "ingress": { "machine": "machine:web", "addresses": ["203.0.113.7"] }, "routes": [{ "target": "app:web/process:serve", "visibility": "private" }, { "target": "app:web/process:serve" }] });
    machine.define(&apps("first", "64MiB"), &with(environment.clone(), &everybody))?;
    let opening = machine.plan().await?;
    assert_eq!(interruptions(&opening).get("machine:web/ingress"), Some(&"service"), "the proxy stops before it opens another port: {opening}");

    machine.define(&apps("second", "128MiB"), &environment)?;
    let plan = machine.plan().await?;
    let announced = interruptions(&plan);
    let ((), events) = machine.changes(machine.converge()).await?;
    let after = machine.running().await?;
    let unit = |name: &str| format!("app.{name}.serve.1");
    for (name, interruption) in [("web", "connections"), ("fixed", "service"), ("stored", "service"), ("limited", "none")] {
        let (former, next) = before.get(&unit(name)).zip(after.get(&unit(name))).ok_or("a process lost its container")?;
        assert_eq!(announced.get(format!("app:{name}/process:serve").as_str()), Some(&interruption), "{name}: {plan}");
        assert_eq!((former == next, stopped_first(&events, former, next)), (interruption == "none", interruption == "service"), "{name}: {events:?}");
    }
    assert_eq!((announced.get("machine:web/ingress"), after.get("ingress.proxy")), (None, before.get("ingress.proxy")), "the proxy runs on");
    Ok(())
}

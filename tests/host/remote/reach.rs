use core::error::Error;
use std::collections::BTreeMap;
use std::env;

use serde_json::{Value, json};
use tokio::runtime::Runtime;
use zirbana_accounts_tests::{Bytes, Cloud, Reply, Request, connected, reply};

use crate::support::machine::{Machine, app, routed, with};

// --- [VALUES] --------------------------------------------------------------------------

const STORING: &str = "public.ecr.aws/docker/library/registry:3@sha256:b16f50434f3fc0f545c4b340b166b0d80f229c027859729bff1407396d006586";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Mesh(String);

#[async_trait::async_trait]
impl Cloud for Mesh {
    async fn answer(&self, _: Request<Bytes>) -> Reply { reply(http::StatusCode::OK, json!([{ "id": "p1", "name": "web", "ip": self.0, "connected": true, "approval_required": false, "groups": null }]).to_string()) }

    fn is_near(&self) -> bool { false }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    let private = routed("app:web/process:serve", &machine.private);
    let everybody = json!({ "routes": [{ "target": "app:web/process:serve" }] });
    let refusal = |plan: &Value| texts(plan, "failures").into_iter().filter(|failure| failure.contains("the route example.org")).count();
    let mut planned = Vec::new();
    for environment in [&private, &with(private.clone(), &json!({ "networks": [] })), &with(private.clone(), &everybody)] {
        machine.define(&apps, environment)?;
        planned.push(machine.plan().await?);
    }
    let [reached, unreached, public] = planned.as_slice() else { return Err("three environments were planned".into()) };
    assert_eq!((reached.pointer("/reach/private"), refusal(reached)), (Some(&json!([machine.private])), 0), "{reached}");
    assert_eq!((unreached.pointer("/reach/private"), refusal(unreached)), (Some(&json!([])), 1), "{unreached}");
    let open = public.pointer("/reach/public").and_then(Value::as_array).ok_or("the plan names the public addresses")?;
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
            let environment = with(routed("app:web/process:serve", &started.private), &json!({ "networks": [] }));
            started.define_in(&json!({ "netbird.network": { "endpoint": "https://netbird.example/api" } }), &Value::from(vec![app("web", &json!({}), &json!({ "serve": answering("a page", 8080) }))]), &environment)?;
            let plan = started.plan().await?;
            assert_eq!(plan.pointer("/reach/private"), Some(&json!([started.private])), "{:?} {plan}", texts(&plan, "notes"));
            started.converge().await?;
            assert_eq!(started.served("example.org").await?, "a page");
            Ok(())
        })
    };
    let known = fs_err::read(env::var_os("SSL_CERT_FILE").unwrap_or_else(|| "/etc/ssl/certs/ca-certificates.crt".into()))?;
    connected(Mesh(started.private.clone()), |_, runtime| {
        let both = started.path("authorities.pem");
        fs_err::write(&both, [known, fs_err::read(env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?)?].join(&b'\n'))?;
        let variables = [("NETBIRD_TOKEN", Some("token".into())), ("SSL_CERT_FILE", Some(both.into_os_string())), ("NO_PROXY", Some("public.ecr.aws,.cloudfront.net".into()))];
        temp_env::with_vars(variables, || served(runtime))
    })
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
    let environment = with(routed("app:web/process:serve", &machine.private), &json!({ "place": [] }));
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

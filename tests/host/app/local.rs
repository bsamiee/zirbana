use core::assert_matches;
use core::error::Error;
use core::iter;
use core::net::Ipv4Addr;
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::env;
use std::io;
#[cfg(target_os = "linux")]
use std::process::{Command, Output, Stdio};

use bollard::models::ExecConfig;
#[cfg(target_os = "linux")]
use rustix::process::{getgid, getuid};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use zirbana::errors::Subject;
use zirbana::reference::Address;
#[cfg(target_os = "linux")]
use zirbana::{
    literal,
    reference::{LOCAL, Segment},
};
use zirbana_deployment::DeploymentError;
#[cfg(target_os = "linux")]
use zirbana_deployment::plan::report::local;
use zirbana_docker::DockerError;
use zirbana_docker_tests::Service;
#[cfg(target_os = "linux")]
use zirbana_machine::docker;

use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::services::{LocalServices, deployment_failure};
use crate::support::{BUSYBOX, running, succeeded};
#[cfg(target_os = "linux")]
use crate::support::{ENGINE, Report};

// --- [FIXTURES] ------------------------------------------------------------------------

fn containers(stated: &[Value]) -> Value { json!({ "local": { "containers": stated } }) }

fn idle(name: &str) -> Value { json!({ "id": format!("container:{name}"), "image": BUSYBOX, "command": ["httpd", "-f"], "keep": { "stop": { "signal": "KILL" } } }) }

fn web(word: &str, ready: &Value) -> Value {
    let command = ["sh", "-c", &format!("mkdir -p /www && printf {word} > /www/index.html && exec httpd -f -p 8080 -h /www")];
    json!({ "id": "container:web", "image": BUSYBOX, "command": command, "port": 8080, "keep": { "ready": ready, "stop": { "signal": "KILL" } } })
}

async fn answer_to_neighbor(trial: &Checkout) -> Result<String, DockerError> {
    let command = ["wget", "-qO-", "http://web:8080/"].map(str::to_owned);
    let answer = trial.docker.output(&trial.project.container_name("neighbor"), ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await?;
    Ok(String::from_utf8_lossy_owned(answer))
}

#[cfg(target_os = "linux")]
fn without_groups(trial: &Checkout, (file, edit): (&str, &str), arguments: &[&str]) -> io::Result<Output> {
    const PRIVATELY: &str = r#"cp --preserve=mode "$1" "$2" && sed --in-place "$3" "$2" && mount --bind "$2" "$1" &&
        { test ! -d /run/nscd || mount --types tmpfs none /run/nscd; } && shift 3 && exec "$@""#;
    let (user, group) = (getuid().as_raw(), getgid().as_raw());
    let mut command = Command::new("sudo");
    command.args(["--non-interactive", "unshare", "--mount", "sh", "-c", PRIVATELY, "sh", file]).arg(trial.home.path().join("private")).arg(edit);
    command.args(["setpriv", "--clear-groups", &format!("--reuid={user}"), &format!("--regid={group}"), "env", "--ignore-environment"]);
    command.arg(format!("PATH={}", env::var("PATH").map_err(io::Error::other)?)).arg(format!("HOME={}", trial.home.path().display()));
    command.arg(ENGINE).args(arguments).current_dir(trial.root.path()).stdin(Stdio::null()).output()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_private_image_without_a_login_leaves_a_cached_container_free_to_start() -> Result<(), Box<dyn Error>> {
    let trial = LocalServices::new("private").await?;
    let platform = trial.docker.daemon().await?.platform;
    let cached = trial.docker.acquire(&BUSYBOX.parse()?, Some(&platform)).await?;
    let registry = Service::registry(Some(""))?.address;
    let private = "container:private".parse::<Address>()?;
    let document = json!({
        "schema": env!("CARGO_PKG_VERSION"), "backend": trial.backend,
        "secrets": { "suppliers": { "sealedFile": { "file": "supplier.age", "identity": { "file": "absent.identity" } } } },
        "local": { "containers": [idle("web"), { "id": private, "image": format!("{registry}/private:current") }] }
    });
    let refusal = deployment_failure(trial.apply_document(&document).await).ok_or("the private image needed no login")?;
    assert_matches!(&refusal, DeploymentError::At { subject: Subject::Declared(address), .. } if address == &private);
    let mut causes = iter::successors(refusal.source(), |&cause| cause.source());
    assert_eq!(causes.find_map(|cause| cause.downcast_ref::<io::Error>().map(io::Error::kind)), Some(io::ErrorKind::NotFound), "{refusal:?}");
    let web = trial.docker.container(&trial.project.container_name("web")).await?.ok_or("the cached container never started")?;
    let image = web.image.ok_or("Docker omitted the image ID")?.parse()?;
    assert!(cached.has_digest(&image), "{image:?}");
    assert_eq!(running(&trial.docker, &trial.project).await?, BTreeMap::from([("web".to_owned(), web.id.ok_or("Docker omitted the container ID")?)]));
    Ok(())
}

#[tokio::test]
async fn an_apply_touches_what_its_definition_changed_and_an_empty_definition_leaves_nothing() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "local")?;
    let (ready, neighbor) = (json!({ "http": "/" }), idle("neighbor"));
    trial.define(&containers(&[web("amber", &ready), neighbor.clone(), idle("old")]))?;
    trial.converge().await?;
    let before = trial.running().await?;

    trial.define(&containers(&[web("indigo", &ready), neighbor, idle("new")]))?;
    let ((), changes) = trial.changes(trial.converge()).await?;
    assert_eq!(answer_to_neighbor(&trial).await?, "indigo", "the neighbor reaches the new version under the same name");
    let running = trial.running().await?;
    let kept = before.get("neighbor").ok_or("the neighbor never ran")?;
    assert!(changes.iter().all(|event| !event.contains(kept.as_str())), "{changes:?}");
    assert_eq!(running.into_keys().collect::<Vec<_>>(), ["neighbor", "new", "web"]);

    trial.define(&json!({}))?;
    trial.converge().await?;
    let left = (trial.docker.project_containers(&trial.project).await?, trial.docker.network(&trial.project.network().name).await?);
    assert_eq!(left, (Vec::new(), None));
    Ok(())
}

#[tokio::test]
async fn a_container_answers_at_its_recorded_port_without_a_session_and_after_its_replacement() -> Result<(), Box<dyn Error>> {
    let (trial, web_container) = (Checkout::new(&local_docker().await?, "recorded")?, "container:web".parse::<Address>()?);
    let unit = trial.project.container_name("web");
    let answer = async || {
        let recorded = trial.state().await?.checkout.and_then(|checkout| checkout.container_ports.get(&web_container).copied()).ok_or("the port of the container is not recorded")?;
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, recorded.get())).await?;
        client.write_all(b"GET / HTTP/1.0\r\n\r\n").await?;
        let mut response = String::new();
        client.read_to_string(&mut response).await?;
        Ok::<_, Box<dyn Error>>(response.lines().last().unwrap_or_default().to_owned())
    };
    for word in ["amber", "indigo"] {
        trial.define(&containers(&[web(word, &json!({ "http": "/" }))]))?;
        trial.converge().await?;
        assert_eq!(answer().await?, word);
        trial.docker.restart(&unit).await?;
        let restarted = trial.docker.container(&unit).await?.ok_or("the container is gone")?;
        trial.docker.wait_ready_as_recorded(&trial.project, &restarted).await?;
        assert_eq!(answer().await?, word, "after a restart");
    }
    Ok(())
}

#[tokio::test]
async fn a_container_named_like_the_pooler_of_a_protected_cache_leaves_with_its_declaration() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "pooler")?;
    let shop =
        json!({ "id": "app:shop", "source": { "image": { "reference": BUSYBOX } }, "resources": { "cart": { "kv": { "protect": true } } }, "processes": { "web": { "entry": ["httpd", "-f"] } } });
    let apply = async |stated: Value| {
        trial.define(&stated)?;
        succeeded(trial.engine(&["apply"])?.output().await?)
    };
    apply(json!({ "apps": [shop] })).await?;
    let state = trial.state().await?;
    let server = state.services.instances.keys().next().ok_or("no key-value server is recorded")?;
    apply(json!({ "apps": [shop], "local": { "containers": [idle(&format!("{server}-pgbouncer"))] } })).await?;
    let beside = trial.running().await?.len();
    apply(json!({})).await?;
    assert_eq!((beside, trial.running().await?.into_keys().collect::<Vec<_>>()), (2, vec![server.to_string()]));
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_shell_older_than_its_group_plans_and_applies_in_it() -> Result<(), Box<dyn Error>> {
    const LOCKED: (&str, &str) = ("/etc/shadow", r"s/^\([^:]*\)::/\1:*:/");
    let trial = Checkout::new(&local_docker().await?, "regroup")?;
    trial.define(&containers(&[idle("web")]))?;
    Report::read(&without_groups(&trial, LOCKED, &["apply", "--json"])?)?.whole()?;
    let planned = zirbana::decoding::read::<Value>(succeeded(without_groups(&trial, LOCKED, &["plan", "--json"])?)?.as_bytes())?;
    assert_eq!((trial.running().await?.len(), planned.get("observed").is_some_and(Value::is_object)), (1, true), "{planned}");
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_plan_of_somebody_outside_the_group_says_that_an_apply_would_add_them() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "outsider")?;
    trial.define(&containers(&[idle("web")]))?;
    let emptied = format!(r"s/^\({}:[^:]*:[^:]*:\).*/\1/", docker::GROUP);
    let planned = zirbana::decoding::read::<Value>(succeeded(without_groups(&trial, ("/etc/group", &emptied), &["plan", "--json"])?)?.as_bytes())?;
    let changes = planned.get("changes").and_then(Value::as_array).into_iter().flatten();
    let address = json!(Address::from(Segment::Machine(literal!(Name, LOCAL))).child(Segment::Runtime));
    let runtime = changes.filter(|change| change.get("address") == Some(&address)).filter_map(|change| change.get("work")).collect::<Vec<_>>();
    let addition = local::engine(&[docker::Change::AddToGroup]).next().ok_or("no group operation")?;
    assert_eq!(runtime, [&json!({ (addition.action): [addition.subject] })], "{planned}");
    Ok(())
}

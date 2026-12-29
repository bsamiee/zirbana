use core::assert_matches;
use core::error::Error;
use core::iter;
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::env;
use std::io;
use std::process::Output;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

use bollard::models::{ContainerConfig, ContainerCreateBody, ContainerInspectResponse, EndpointSettings, ExecConfig, HostConfig, NetworkingConfig};
use bollard::query_parameters::CreateContainerOptions;
use rstest::rstest;
#[cfg(target_os = "linux")]
use rustix::process::{getgid, getuid};
use serde_json::{Value, json};
use sysexits::ExitCode;
use zirbana::errors::Subject;
use zirbana::reference::Address;
#[cfg(target_os = "linux")]
use zirbana::{
    literal,
    reference::{LOCAL, Segment},
};
use zirbana_deployment::DeploymentError;
#[cfg(target_os = "linux")]
use zirbana_deployment::report::local;
use zirbana_docker::DockerError;
use zirbana_docker_tests::{Object, registry};
#[cfg(target_os = "linux")]
use zirbana_machine::docker;
use zirbana_registry::PinnedImage;

use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::services::{LocalServices, deployment_failure};
use crate::support::{BUSYBOX, own, running};
#[cfg(target_os = "linux")]
use crate::support::{ENGINE, Report, succeeded};

// --- [FIXTURES] ------------------------------------------------------------------------

fn containers(stated: &[Value]) -> Value { json!({ "local": { "containers": stated } }) }

fn idle(name: &str) -> Value { json!({ "id": format!("container:{name}"), "image": BUSYBOX, "command": ["httpd", "-f"], "keep": { "stop": { "signal": "KILL" } } }) }

fn web(word: &str, ready: &Value) -> Value {
    let command = ["sh", "-c", &format!("mkdir /www && printf {word} > /www/index.html && exec httpd -f -p 8080 -h /www")];
    json!({ "id": "container:web", "image": BUSYBOX, "command": command, "port": 8080, "keep": { "ready": ready, "stop": { "signal": "KILL" } } })
}

async fn answer_to_neighbor(trial: &Checkout) -> Result<String, DockerError> {
    let command = ["wget", "-qO-", "http://web:8080/"].map(str::to_owned);
    let answer = trial.docker.output(&trial.project.container_name("neighbor"), ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await?;
    Ok(String::from_utf8_lossy_owned(answer))
}

async fn held(trial: &Checkout) -> Result<ContainerInspectResponse, Box<dyn Error>> { Ok(trial.docker.container(&trial.project.container_name("web")).await?.ok_or("no container is named `web`")?) }

async fn remade_by_hand(trial: &Checkout, change: impl FnOnce(ContainerConfig, HostConfig) -> (ContainerConfig, HostConfig)) -> Result<(), Box<dyn Error>> {
    let (docker, name) = (&trial.docker, trial.project.container_name("web"));
    let ContainerInspectResponse { config, host_config, network_settings, .. } = held(trial).await?;
    let (config, host) = change(config.ok_or("Docker omitted the settings")?, host_config.ok_or("Docker omitted the host settings")?);
    let joined = network_settings.and_then(|settings| settings.networks).unwrap_or_default();
    let endpoints = joined.into_iter().map(|(network, endpoint)| (network, EndpointSettings { aliases: endpoint.aliases, ..EndpointSettings::default() }));
    let body = ContainerCreateBody {
        host_config: Some(host),
        networking_config: Some(NetworkingConfig { endpoints_config: Some(endpoints.collect()) }),
        ..serde_path_to_error::deserialize(json!(ContainerConfig { hostname: None, ..config }))?
    };
    own(docker, &[Object::Named(&name)])?;
    docker.remove(&name).await?;
    docker.api().create_container(Some(CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() }), body).await?;
    Ok(docker.api().start_container(&name, None).await.map(drop)?)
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
    let cached = trial.docker.acquire(&PinnedImage::parse(BUSYBOX)?, Some(&platform)).await?;
    let registry = registry(Some(""))?;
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
async fn a_version_that_never_becomes_ready_gets_no_request_and_holds_no_neighbor_back() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "unready")?;
    trial.define(&containers(&[web("amber", &json!({ "http": "/" }))]))?;
    trial.converge().await?;
    let serving = trial.running().await?;

    let refuses = json!({ "exec": ["false"], "within": "10s" });
    trial.define(&containers(&[web("indigo", &refuses), idle("neighbor")]))?;
    let failures = trial.apply().await?.failures;
    assert_matches!(failures.as_slice(), [_]);
    assert_eq!(answer_to_neighbor(&trial).await?, "amber");
    let running = trial.running().await?;
    assert_eq!(running.get("web"), serving.get("web"));
    assert_eq!(running.into_keys().collect::<Vec<_>>(), ["neighbor", "web"]);
    Ok(())
}

#[rstest]
#[case::another_command(|config, host| (ContainerConfig { cmd: Some(["httpd", "-f", "-p", "8080"].map(str::to_owned).into()), ..config }, host))]
#[case::another_variable(|config, host| (ContainerConfig { env: Some(vec!["EXTRA=manual".to_owned()]), ..config }, host))]
#[case::every_privilege(|config, host| (config, HostConfig { privileged: Some(true), ..host }))]
#[tokio::test]
async fn a_container_remade_by_hand_under_the_labels_of_the_engine_is_put_right(#[case] change: fn(ContainerConfig, HostConfig) -> (ContainerConfig, HostConfig)) -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "remade")?;
    trial.define(&containers(&[idle("web")]))?;
    trial.converge().await?;
    let settings = async || {
        let ContainerInspectResponse { config, host_config, .. } = held(&trial).await?;
        Ok::<_, Box<dyn Error>>((config.map(|config| (config.cmd, config.env)), host_config.map(|host| (host.binds, host.privileged))))
    };
    let made = settings().await?;
    remade_by_hand(&trial, change).await?;
    assert_ne!(settings().await?, made, "the change reached the container");
    trial.converge().await?;
    assert_eq!((settings().await?, trial.running().await?.len()), (made, 1));
    Ok(())
}

#[tokio::test]
async fn a_container_of_somebody_else_keeps_its_name_and_network_whatever_the_definition_says() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "foreign")?;
    trial.define(&containers(&[idle("web")]))?;
    trial.converge().await?;
    remade_by_hand(&trial, |config, host| (ContainerConfig { labels: None, ..config }, host)).await?;
    let left = async || Ok::<_, Box<dyn Error>>((held(&trial).await?, trial.docker.network(&trial.project.network().name).await?));
    let before = left().await?;

    let Output { status, stderr, .. } = trial.engine(&["apply"])?.output().await?;
    let refusal = String::from_utf8(stderr)?;
    assert_eq!(ExitCode::try_from(status), Ok(ExitCode::DataErr), "{refusal}");
    assert_eq!(left().await?, before, "after the refusal");

    trial.define(&json!({}))?;
    trial.converge().await?;
    assert_eq!(left().await?, before, "after an apply of an empty definition");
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

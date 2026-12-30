use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::process::{Command, Output, Stdio};
#[cfg(target_os = "linux")]
use std::{env, io};

use bollard::models::ExecConfig;
use rustix::process::{Pid, Signal, kill_process};
#[cfg(target_os = "linux")]
use rustix::process::{getgid, getuid};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker_tests::Service;
use zirbana_terminal::process::ExitStatus;

#[cfg(target_os = "linux")]
use crate::support::ENGINE;
use crate::support::checkout::{Checkout, with};
use crate::support::endpoint::local_docker;
use crate::support::{BUSYBOX, Report, running, succeeded};

// --- [FIXTURES] ------------------------------------------------------------------------

fn idle(name: &str) -> Value { json!({ "id": format!("container:{name}"), "image": BUSYBOX, "command": ["httpd", "-f"], "keep": { "stop": { "signal": "KILL" } } }) }

fn web(word: &str) -> Value {
    let command = ["sh", "-c", &format!("mkdir -p /www && printf {word} > /www/index.html && exec httpd -f -p 8080 -h /www")];
    json!({ "id": "container:web", "image": BUSYBOX, "command": command, "port": 8080, "keep": { "ready": { "http": "/" }, "stop": { "signal": "KILL" } } })
}

async fn printed(trial: &Checkout, container: &str, command: [&str; 3]) -> Result<String, Box<dyn Error>> {
    let config = ExecConfig { cmd: Some(command.map(str::to_owned).into()), ..ExecConfig::default() };
    Ok(String::from_utf8(trial.docker.output(&trial.project.container_name(container), config).await?)?)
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
    let trial = Checkout::new(&local_docker().await?, "private")?;
    let platform = trial.docker.daemon().await?.platform;
    let cached = trial.docker.acquire(&BUSYBOX.parse()?, Some(&platform)).await?;
    let registry = Service::registry(Some(""))?.address;
    trial.define(&json!({
        "secrets": { "suppliers": { "sealedFile": { "file": "supplier.age", "identity": { "file": "absent.identity" } } } },
        "local": { "containers": [idle("web"), { "id": "container:private", "image": format!("{registry}/private:current") }] }
    }))?;
    let refused = trial.apply().await?;
    let named = refused.failures.iter().map(|failure| ["container:private", "supplier.age"].map(|name| failure.contains(name))).collect::<Vec<_>>();
    assert_eq!(named, [[true; 2]], "the container and the file its login needs: {refused:?}");
    let web = trial.docker.container(&trial.project.container_name("web")).await?.ok_or("the cached container never started")?;
    let image = web.inspection.image.ok_or("Docker omitted the image ID")?.parse()?;
    assert!(cached.has_digest(&image), "{image:?}");
    assert_eq!(running(&trial.docker, &trial.project).await?, BTreeMap::from([("web".to_owned(), web.id)]));
    Ok(())
}

#[tokio::test]
async fn a_container_answers_at_its_recorded_port_and_under_its_name_after_a_restart_and_after_its_replacement() -> Result<(), Box<dyn Error>> {
    let (trial, address) = (Checkout::new(&local_docker().await?, "recorded")?, "container:web".parse::<Address>()?);
    let answers = async || {
        let recorded = trial.state().await?.checkout.and_then(|checkout| checkout.container_ports.get(&address).copied()).ok_or("the port of the container is not recorded")?;
        let at_port = reqwest::get(format!("http://127.0.0.1:{recorded}/")).await?.error_for_status()?.text().await?;
        Ok::<_, Box<dyn Error>>([at_port, printed(&trial, "neighbor", ["wget", "-qO-", "http://web:8080/"]).await?])
    };
    trial.define(&json!({ "local": { "containers": [web("amber"), idle("neighbor")] } }))?;
    trial.converge().await?;
    let before = trial.components().await?;
    assert_eq!(answers().await?, ["amber", "amber"], "at the port, and to a neighbor");
    let unit = trial.project.container_name("web");
    trial.docker.restart(&unit).await?;
    let restarted = trial.docker.container(&unit).await?.ok_or("the container is gone")?;
    trial.docker.wait_ready_as_recorded(&trial.project, &restarted).await?;
    assert_eq!(answers().await?, ["amber", "amber"], "after a restart without a session");

    trial.define(&json!({ "local": { "containers": [web("indigo"), idle("neighbor")] } }))?;
    let ((), changes) = trial.changes(trial.converge()).await?;
    assert_eq!(answers().await?, ["indigo", "indigo"], "after its replacement");
    let neighbor = before.get("container:neighbor").ok_or("the neighbor never ran")?;
    assert_eq!(changes.iter().filter(|event| event.contains(neighbor.as_str())).collect::<Vec<_>>(), [""; 0], "events of the neighbor meanwhile");

    trial.define(&json!({}))?;
    trial.converge().await?;
    assert_eq!(trial.docker.project_containers(&trial.project).await?, [], "containers of an empty definition");
    assert_eq!(trial.docker.network(&trial.project.network().name).await?, None, "the network of an empty definition");
    Ok(())
}

#[tokio::test]
async fn a_container_has_the_files_of_its_declaration_and_follows_a_renewed_secret() -> Result<(), Box<dyn Error>> {
    const KEY: &str = "SEARCH_KEY";
    const LISTING: &str = "cd /etc/settings && for file in *; do stat -c '%n %U %a' $file; cat $file; echo; done";
    let trial = Checkout::new(&local_docker().await?, "files")?;
    let private = json!({ "content": { "join": { "parts": ["key=", { "secret": { "name": KEY } }] } }, "owner": "nobody" });
    let vault = with(idle("vault"), &json!({ "files": { "/etc/settings/tls.pem": private } }));
    let apply = async |search: Value, key: &str| {
        trial.define(&json!({ "local": { "containers": [with(idle("search"), &json!({ "files": search })), vault] } }))?;
        Report::read(&trial.engine(&["apply", "--json"])?.env(KEY, key).output().await?)?.whole()
    };
    apply(json!({ "/etc/settings/notice.txt": "closed", "/etc/settings/site.conf": "port 80" }), "first").await?;
    assert_eq!(printed(&trial, "search", ["sh", "-c", LISTING]).await?, "notice.txt root 644\nclosed\nsite.conf root 644\nport 80\n");
    assert_eq!(printed(&trial, "vault", ["sh", "-c", LISTING]).await?, "tls.pem nobody 600\nkey=first\n");

    apply(json!({ "/etc/settings/site.conf": { "content": "port 81", "mode": "0600" } }), "second").await?;
    assert_eq!(printed(&trial, "search", ["sh", "-c", LISTING]).await?, "site.conf root 600\nport 81\n", "a file leaves with its declaration");
    assert_eq!(printed(&trial, "vault", ["sh", "-c", LISTING]).await?, "tls.pem nobody 600\nkey=second\n", "a container whose secret alone changed");
    Ok(())
}

#[tokio::test]
async fn a_container_named_like_the_pooler_of_a_protected_store_leaves_while_the_store_stays() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "pooler")?;
    let shop =
        json!({ "id": "app:shop", "source": { "image": { "reference": BUSYBOX } }, "resources": { "cart": { "kv": { "protect": true } } }, "processes": { "web": { "entry": ["httpd", "-f"] } } });
    trial.define(&json!({ "apps": [shop], "local": { "instances": [{ "service": "kv", "id": "instance:carts" }], "containers": [idle("carts-pgbouncer")] } }))?;
    trial.converge().await?;
    let before = trial.components().await?;
    assert_eq!(before.keys().collect::<Vec<_>>(), ["container:carts-pgbouncer", "instance:carts"]);

    trial.define(&json!({}))?;
    succeeded(trial.engine(&["apply"])?.output().await?)?;
    let store = before.into_iter().filter(|(address, _)| address == "instance:carts").collect::<BTreeMap<_, _>>();
    assert_eq!(trial.components().await?, store, "what an empty definition leaves");
    Ok(())
}

#[tokio::test]
async fn a_command_ends_in_its_container_when_its_client_is_interrupted_or_its_reader_leaves() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "connect")?;
    trial.define(&json!({ "local": { "containers": [idle("web")] } }))?;
    trial.converge().await?;
    let container = trial.project.container_name("web");
    let processes_after = async |signal: Option<Signal>| {
        let mut client = trial.engine(&["connect", "container:web", "--", "yes"])?.spawn()?;
        let mut printed = client.stdout.take().ok_or("the client has no output")?;
        printed.read_exact(&mut [0; 2]).await?;
        match signal {
            Some(signal) => kill_process(client.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the client has ended")?, signal)?,
            None => drop(printed),
        }
        timeout(Duration::from_mins(1), client.wait()).await.map_err(|_| "the client runs on")??;
        let found = trial.docker.capture(&container, ExecConfig { cmd: Some(["pgrep", "yes"].map(str::to_owned).into()), ..ExecConfig::default() }, None, Limits { .. }).await?;
        Ok::<_, Box<dyn Error>>((found.status, found.stdout))
    };
    assert_eq!(processes_after(Some(Signal::INT)).await?, (ExitStatus::Exited(1), Vec::new()), "processes of the command after its client was interrupted");
    assert_eq!(processes_after(None).await?, (ExitStatus::Exited(1), Vec::new()), "processes of the command after its reader left");
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_plan_of_somebody_outside_the_group_of_docker_says_that_an_apply_adds_them() -> Result<(), Box<dyn Error>> {
    const EMPTIED: (&str, &str) = ("/etc/group", r"s/^\(docker:[^:]*:[^:]*:\).*/\1/");
    let trial = Checkout::new(&local_docker().await?, "outsider")?;
    trial.define(&json!({ "local": { "containers": [idle("web")] } }))?;
    let planned = zirbana::decoding::read::<Value>(succeeded(without_groups(&trial, EMPTIED, &["plan", "--json"])?)?.as_bytes())?;
    let changes = planned.get("changes").and_then(Value::as_array).into_iter().flatten();
    let docker = changes.filter(|change| change.get("address").and_then(Value::as_str) == Some("machine:local/runtime")).filter_map(|change| change.get("work")).collect::<Vec<_>>();
    assert_eq!(docker, [&json!({ "add": ["this user to the group `docker`"] })], "{planned}");
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_shell_older_than_its_group_plans_and_applies_in_it() -> Result<(), Box<dyn Error>> {
    const LOCKED: (&str, &str) = ("/etc/shadow", r"s/^\([^:]*\)::/\1:*:/");
    let trial = Checkout::new(&local_docker().await?, "regroup")?;
    trial.define(&json!({ "local": { "containers": [idle("web")] } }))?;
    Report::read(&without_groups(&trial, LOCKED, &["apply", "--json"])?)?.whole()?;
    assert_eq!(trial.components().await?.into_keys().collect::<Vec<_>>(), ["container:web"]);
    let planned = zirbana::decoding::read::<Value>(succeeded(without_groups(&trial, LOCKED, &["plan", "--json"])?)?.as_bytes())?;
    assert!(planned.get("observed").is_some_and(Value::is_object), "a plan that did not reach Docker: {planned}");
    Ok(())
}

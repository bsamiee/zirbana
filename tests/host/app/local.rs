use core::time::Duration;
#[cfg(target_os = "linux")]
use std::process::{Command, Output, Stdio};
#[cfg(target_os = "linux")]
use std::{env, io};

use rustix::process::Signal;
#[cfg(target_os = "linux")]
use rustix::process::{getgid, getuid};
#[cfg(target_os = "linux")]
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::time::timeout;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Container, ProgramFile, Ready, ResourceKind, SealedFileIdentity, SecretSources, container, instance, join, kv, local, sealed_file, secret};
use zirbana_docker_tests::Service;

#[cfg(target_os = "linux")]
use crate::support::ENGINE;
use crate::support::checkout::Checkout;
use crate::support::programs::{idle_container, kill_on_stop, serve, site};
use crate::support::{BUSYBOX, Invocation, signal_client};
#[cfg(target_os = "linux")]
use crate::support::{Report, succeeded};

// --- [FIXTURES] ------------------------------------------------------------------------

fn web(word: &str) -> Container { container("web", BUSYBOX).command(serve(word)).port(8080).keep(kill_on_stop().ready(Ready::http("/"))) }

#[cfg(target_os = "linux")]
fn without_groups(trial: &Checkout, (file, edit): (&str, &str), arguments: &[&str]) -> io::Result<Output> {
    const PRIVATELY: &str = r#"cp --preserve=mode "$1" "$2" && sed --in-place "$3" "$2" && mount --bind "$2" "$1" &&
        { test ! -d /run/nscd || mount --types tmpfs none /run/nscd; } && shift 3 && exec "$@""#;
    let (user, group) = (getuid().as_raw(), getgid().as_raw());
    let mut command = Command::new("sudo");
    command.args(["--non-interactive", "unshare", "--mount", "sh", "-c", PRIVATELY, "sh", file]).arg(trial.path("private")).arg(edit);
    command.args(["setpriv", "--clear-groups", &format!("--reuid={user}"), &format!("--regid={group}"), "env", "--ignore-environment"]);
    command.arg(format!("PATH={}", env::var("PATH").map_err(io::Error::other)?)).arg(format!("HOME={}", trial.home.path().display()));
    command.arg(ENGINE).args(arguments).current_dir(trial.root.path()).stdin(Stdio::null()).output()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_private_image_without_a_login_leaves_a_cached_container_free_to_start() -> Outcome {
    let trial = Checkout::new("private").await?;
    let platform = trial.docker.daemon().await?.platform;
    let cached = trial.docker.acquire(&BUSYBOX.parse()?, Some(&platform)).await?;
    let web = idle_container("web");
    let private = container("private", format!("{}/private:current", Service::registry(Some(""))?.address));
    let secrets = SecretSources::new().suppliers(sealed_file("supplier.age", SealedFileIdentity::file("absent.identity")));
    trial.declare(&trial.backend().secrets(secrets).local(local().containers([&web, &private])))?;
    let refused = trial.apply().await?;
    let named = refused.failures.iter().map(|failure| [private.address().as_str(), "supplier.age"].map(|name| failure.contains(name))).collect::<Vec<_>>();
    assert_eq!(named, [[true; 2]], "the container and the file its login needs: {refused:?}");
    assert_eq!(trial.docker.addresses().await?, [web.address()]);
    let running = trial.docker.newest(&web.address()).await?.ok_or("the cached container never started")?;
    let image = trial.docker.container(&running).await?.and_then(|web| web.inspection.image).ok_or("Docker omitted the image ID")?.parse()?;
    assert!(cached.has_digest(&image), "{image:?}");
    Ok(())
}

#[tokio::test]
async fn a_container_answers_at_its_recorded_port_and_under_its_name_after_a_restart_and_after_its_replacement() -> Outcome {
    let (trial, first, neighbor) = (Checkout::new("recorded").await?, web("amber"), idle_container("neighbor"));
    let [unit, beside] = ["web", "neighbor"].map(|name| trial.project.container_name(name));
    let answers = async || -> Outcome<[String; 2]> {
        let at_port = reqwest::get(format!("http://127.0.0.1:{}/", trial.port(&first).await?)).await?.error_for_status()?.text().await?;
        Ok([at_port, trial.docker.run(&beside, &["wget", "-qO-", "http://web:8080/"]).await?])
    };
    trial.declare(&trial.backend().local(local().containers([&first, &neighbor])))?;
    trial.converge().await?;
    let id = trial.docker.newest(&neighbor.address()).await?.ok_or("the neighbor never ran")?;
    assert_eq!(answers().await?, ["amber", "amber"], "at the port, and to a neighbor");
    trial.docker.restart(&unit).await?;
    let restarted = trial.docker.container(&unit).await?.ok_or("the container is gone")?;
    trial.docker.wait_ready_as_recorded(&restarted).await?;
    assert_eq!(answers().await?, ["amber", "amber"], "after a restart without a session");

    trial.declare(&trial.backend().local(local().containers([&web("indigo"), &neighbor])))?;
    let ((), changes) = trial.docker.changes(trial.converge()).await?;
    assert_eq!(answers().await?, ["indigo", "indigo"], "after its replacement");
    assert_eq!(changes.iter().filter(|event| event.contains(&id)).collect::<Vec<_>>(), [""; 0], "events of the neighbor meanwhile");

    trial.declare(&trial.backend())?;
    trial.converge().await?;
    assert_eq!(trial.docker.summaries().await?, [], "containers of an empty definition");
    assert_eq!(trial.docker.network(&trial.project.network().name).await?, None, "the network of an empty definition");
    Ok(())
}

#[tokio::test]
async fn a_container_has_the_files_of_its_declaration_and_follows_a_renewed_secret() -> Outcome {
    const KEY: &str = "SEARCH_KEY";
    const LISTING: &str = "cd /etc/settings && for file in *; do stat -c '%n %U %a' $file; cat $file; echo; done";
    let trial = Checkout::new("files").await?;
    let search = || idle_container("search");
    let vault = idle_container("vault").files("/etc/settings/tls.pem", ProgramFile::new(join!("key=", secret(KEY))).owner("nobody"));
    let settings = async |search: Container, key: &str| -> Outcome<[String; 2]> {
        trial.declare(&trial.backend().local(local().containers([&search, &vault])))?;
        trial.engine(&["apply"]).env(KEY, key).report().await?.whole()?;
        let [search, vault] = ["search", "vault"].map(async |name| trial.docker.run(&trial.project.container_name(name), &["sh", "-c", LISTING]).await);
        Ok([search.await?, vault.await?])
    };
    let first = settings(search().files("/etc/settings/notice.txt", "closed").files("/etc/settings/site.conf", "port 80"), "first").await?;
    assert_eq!(first, ["notice.txt root 644\nclosed\nsite.conf root 644\nport 80\n", "tls.pem nobody 600\nkey=first\n"]);
    let second = settings(search().files("/etc/settings/site.conf", ProgramFile::new("port 81").mode("0600")), "second").await?;
    assert_eq!(second, ["site.conf root 600\nport 81\n", "tls.pem nobody 600\nkey=second\n"], "a file that left with its declaration, and a container whose secret alone changed");
    Ok(())
}

#[tokio::test]
async fn an_empty_definition_leaves_a_protected_store_and_takes_a_container_named_like_its_pooler() -> Outcome {
    let (trial, beside) = (Checkout::new("protected").await?, idle_container("carts-pgbouncer"));
    let shop = site("shop", "open").resources("cart", kv().protect(true));
    trial.declare(&trial.backend().apps(shop).local(local().instances(instance(ResourceKind::Kv, "carts")).containers(&beside)))?;
    trial.converge().await?;
    let mut store = trial.docker.components().await?;
    let left = store.remove(&beside.address().parse()?);
    assert_eq!((left.is_some(), store.len()), (true, 1), "a container and the store beside it: {store:?}");

    trial.declare(&trial.backend())?;
    trial.engine(&["apply"]).text().await?;
    assert_eq!(trial.docker.components().await?, store, "what an empty definition leaves");
    Ok(())
}

#[tokio::test]
async fn a_command_ends_in_its_container_when_its_client_is_interrupted_or_its_reader_leaves() -> Outcome {
    let (trial, web) = (Checkout::new("connect").await?, idle_container("web"));
    trial.declare(&trial.backend().local(local().containers(&web)))?;
    trial.converge().await?;
    let container = trial.project.container_name("web");
    let processes_after = async |signal: Option<Signal>| -> Outcome<String> {
        let mut client = trial.engine(&["connect", &web.address(), "--", "yes"]).spawn()?;
        let mut printed = client.stdout.take().ok_or("the client has no output")?;
        printed.read_exact(&mut [0; 2]).await?;
        match signal {
            Some(signal) => signal_client(&client, signal)?,
            None => drop(printed),
        }
        timeout(Duration::from_mins(1), client.wait()).await.map_err(|_| "the client runs on")??;
        trial.docker.run(&container, &["sh", "-c", "pgrep yes || true"]).await
    };
    assert_eq!(processes_after(Some(Signal::INT)).await?, "", "processes of the command after its client was interrupted");
    assert_eq!(processes_after(None).await?, "", "processes of the command after its reader left");
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_shell_older_than_its_group_applies_in_it_and_a_plan_says_that_an_apply_adds_whoever_is_outside() -> Outcome {
    const EMPTIED: (&str, &str) = ("/etc/group", r"s/^\(docker:[^:]*:[^:]*:\).*/\1/");
    const LOCKED: (&str, &str) = ("/etc/shadow", r"s/^\([^:]*\)::/\1:*:/");
    let (trial, web) = (Checkout::new("groups").await?, idle_container("web"));
    trial.declare(&trial.backend().local(local().containers(&web)))?;
    let planned = |edit| -> Outcome<Value> { Ok(zirbana::decoding::read(succeeded(without_groups(&trial, edit, &["plan", "--json"])?)?.as_bytes())?) };
    let outside = planned(EMPTIED)?;
    let changes = outside.get("changes").and_then(Value::as_array).into_iter().flatten();
    let docker = changes.filter(|change| change.get("address").and_then(Value::as_str) == Some("machine:local/runtime")).filter_map(|change| change.get("work")).collect::<Vec<_>>();
    assert_eq!(docker, [&json!({ "add": ["this user to the group `docker`"] })], "{outside}");

    Report::read(&without_groups(&trial, LOCKED, &["apply", "--json"])?)?.whole()?;
    assert_eq!(trial.docker.addresses().await?, [web.address()]);
    let inside = planned(LOCKED)?;
    assert!(inside.get("observed").is_some_and(Value::is_object), "a plan that did not reach Docker: {inside}");
    Ok(())
}

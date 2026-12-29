use core::error::Error;
use core::time::Duration;
use std::io;
use std::process::Stdio;

use bollard::models::ExecConfig;
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio::time::{sleep, timeout};
use zirbana_deployment::host::progress::Session;

use super::up::{page, printing};
use crate::support::checkout::{Checkout, Up, serving, whole};
use crate::support::endpoint::local_docker;
use crate::support::{BUSYBOX, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const NOTES: &str = "app:notes/process:web";

const PROGRAM: &str = "process.stdin.resume().on('end', () => process.exit());
require('node:http').createServer((_, answer) => answer.end('program')).listen(process.env.PORT, '127.0.0.1');";

const QUEUE: &str = "app:worker/process:queue";

const SITE: &str = "app:site/process:web";

const WITHIN: Duration = Duration::from_mins(1);

// --- [FIXTURES] ------------------------------------------------------------------------

fn in_place_of_site(trial: &Checkout) -> io::Result<Child> { trial.engine(&["exec", SITE, "--", "node", "-e", PROGRAM])?.stdin(Stdio::piped()).spawn() }

async fn answering(session: &Session, text: &str) -> Result<(), Box<dyn Error>> {
    let answering = async {
        while page(session, SITE).await.ok().as_deref() != Some(text) {
            sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(WITHIN, answering).await.map_err(|_| format!("{SITE} never answered `{text}`").into())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_program_answers_in_place_of_a_process_and_the_same_container_again_once_it_is_killed() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "program")?;
    let calling = json!({ "entry": ["tail", "-f", "/dev/null"], "env": { "SITE_URL": { "output": { "from": SITE, "field": "url" } } }, "keep": { "stop": { "signal": "KILL" } } });
    let notes = json!({ "id": "app:notes", "source": { "image": { "reference": BUSYBOX } }, "processes": { "web": calling } });
    trial.define(&json!({ "apps": [printing("site", "container"), notes] }))?;
    let up = trial.up().await?;
    whole(&up.session)?;
    let before = trial.running().await?;
    let peer = serving(&up.session, NOTES)?.container.as_deref().ok_or("the session names no container")?;
    let asked = async || {
        let command = ["sh", "-c", r#"until wget -q -O - "$SITE_URL"; do sleep 0.1; done"#].map(str::to_owned).into();
        Ok::<_, Box<dyn Error>>(String::from_utf8(trial.docker.output(peer, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?)?)
    };
    assert_eq!(asked().await?, "container");

    let mut exec = in_place_of_site(&trial)?;
    answering(&up.session, "program").await?;
    assert_eq!(asked().await?, "program", "a peer that calls the process by its name");

    exec.kill().await?;
    answering(&up.session, "container").await?;
    assert_eq!((asked().await?.as_str(), trial.running().await?), ("container", before), "the peer, and the containers");
    up.interrupted().await
}

#[tokio::test]
async fn an_edit_made_while_a_program_answers_is_served_once_the_program_ends() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "program")?;
    trial.define(&json!({ "apps": [printing("site", "first")] }))?;
    let mut up = Up::start(&mut trial.engine(&["up"])?).await?;
    whole(&up.session)?;
    let mut exec = in_place_of_site(&trial)?;
    answering(&up.session, "program").await?;

    trial.define(&json!({ "apps": [printing("site", "second")] }))?;
    let edited = up.reports.edited(&up.session).await?;
    assert_eq!(page(&up.session, SITE).await?, "program", "beside {:?}", edited.failure);

    drop(exec.stdin.take());
    exec.wait().await?.exit_ok()?;
    answering(&up.session, "second").await?;
    up.interrupted().await
}

#[tokio::test]
async fn a_program_runs_twice_in_a_row_in_place_of_a_process_nobody_started() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "program")?;
    let web = json!({ "entry": ["httpd", "-f", "-p", "8080"], "port": 8080, "env": { "PORT": "1" } });
    trial.define(&json!({ "apps": [{ "id": "app:site", "source": { "image": { "reference": BUSYBOX } }, "processes": { "web": web } }] }))?;
    let port = async || succeeded(trial.engine(&["exec", SITE, "--", "printenv", "PORT"])?.output().await?);
    let ports = [port().await?, port().await?];
    assert!(ports.iter().all(|port| port != "1\n"), "the ports the address leads to, and not the declared variable: {ports:?}");
    Ok(())
}

#[tokio::test]
async fn up_starts_a_process_once_the_program_that_took_its_place_before_ends() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "program")?;
    let queue = json!({ "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } });
    let worker = json!({ "id": "app:worker", "source": { "image": { "reference": BUSYBOX } }, "processes": { "queue": queue } });
    trial.define(&json!({ "apps": [printing("site", "beside"), worker] }))?;
    let mut exec = trial.engine(&["exec", QUEUE, "--", "sh", "-c", "echo started; exec cat"])?.stdin(Stdio::piped()).spawn()?;
    timeout(WITHIN, exec.stdout.as_mut().ok_or("`exec` has no output")?.read_u8()).await??;

    let mut up = trial.up().await?;
    assert!(serving(&up.session, QUEUE).is_err(), "beside the program: {:?}", up.session);
    drop(exec.stdin.take());
    exec.wait().await?.exit_ok()?;
    up.reports.until(|session| serving(session, QUEUE).is_ok()).await?;
    up.interrupted().await
}

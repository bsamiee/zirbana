use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::process::Stdio;

use bollard::models::ExecConfig;
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio::time::timeout;
use zirbana::reference::Address;

use crate::support::BUSYBOX;
use crate::support::checkout::{Checkout, Up, page, printing, serving, whole};
use crate::support::endpoint::local_docker;
use crate::support::fixtures::until;

// --- [VALUES] --------------------------------------------------------------------------

const PROGRAM: &str = "process.stdin.resume().on('end', () => process.exit());
require('node:http').createServer((_, answer) => answer.end('program')).listen(process.env.PORT, '127.0.0.1');";

const QUEUE: &str = "app:worker/process:queue";

const SITE: &str = "app:site/process:web";

// --- [FIXTURES] ------------------------------------------------------------------------

fn in_place_of_site(trial: &Checkout) -> io::Result<Child> { trial.engine(&["exec", SITE, "--", "node", "-e", PROGRAM])?.stdin(Stdio::piped()).spawn() }

async fn recorded_page(trial: &Checkout) -> Result<Option<(NonZero<u16>, String)>, Box<dyn Error>> {
    let site = SITE.parse::<Address>()?;
    let Some(port) = trial.state().await?.checkout.and_then(|checkout| checkout.ports.get(&site).copied()) else { return Ok(None) };
    let asking = async { reqwest::get(format!("http://127.0.0.1:{port}/")).await?.text().await };
    Ok(asking.await.ok().map(|page| (port, page)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_program_answers_in_place_of_a_process_whose_container_comes_back_with_the_edits_made_meanwhile() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "program")?;
    let calling = json!({ "entry": ["tail", "-f", "/dev/null"], "env": { "SITE_URL": { "output": { "from": SITE, "field": "url" } } }, "keep": { "stop": { "signal": "KILL" } } });
    let notes = json!({ "id": "app:notes", "source": { "image": { "reference": BUSYBOX } }, "processes": { "web": calling } });
    trial.define(&json!({ "apps": [printing("site", "first"), notes] }))?;
    let _session = trial.session_process().await?;
    let mut up = Up::start(&mut trial.engine(&["up"])?).await?;
    whole(&up.session)?;
    let before = trial.components().await?;
    let peer = serving(&up.session, "app:notes/process:web")?.container.clone().ok_or("the session names no container")?;
    let session = up.session.clone();
    let answers = async || {
        let command = ["sh", "-c", r#"wget -q -T 5 -O - "$SITE_URL" || true"#].map(str::to_owned).into();
        let asked = trial.docker.output(&peer, ExecConfig { cmd: Some(command), ..ExecConfig::default() }).await?;
        Ok::<_, Box<dyn Error>>([page(&session, SITE).await.unwrap_or_default(), String::from_utf8(asked)?])
    };
    assert_eq!(answers().await?, ["first"; 2], "what a browser gets, and a peer that calls the process by its name");

    let mut exec = in_place_of_site(&trial)?;
    assert_eq!(until(&answers, |now| *now == ["program"; 2]).await?, ["program"; 2], "while a program runs in its place");
    exec.kill().await?;
    assert_eq!(until(&answers, |now| *now == ["first"; 2]).await?, ["first"; 2], "after the program was killed");
    assert_eq!(trial.components().await?, before, "containers after the program was killed");

    let mut exec = in_place_of_site(&trial)?;
    assert_eq!(until(&answers, |now| *now == ["program"; 2]).await?, ["program"; 2], "while the next program runs in its place");
    trial.define(&json!({ "apps": [printing("site", "second"), notes] }))?;
    let edited = up.reports.edited(&session).await?;
    assert_eq!(answers().await?, ["program"; 2], "after an edit beside the program: {:?}", edited.failure);
    drop(exec.stdin.take());
    exec.wait().await?.exit_ok()?;
    assert_eq!(until(&answers, |now| *now == ["second"; 2]).await?, ["second"; 2], "once the program has ended");
    up.interrupted().await
}

#[tokio::test]
async fn programs_that_replace_a_process_nobody_started_answer_at_its_address_one_after_the_other() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "program")?;
    let web = json!({ "entry": ["httpd", "-f", "-p", "8080"], "port": 8080, "env": { "PORT": "1" } });
    trial.define(&json!({ "apps": [{ "id": "app:site", "source": { "image": { "reference": BUSYBOX } }, "processes": { "web": web } }] }))?;
    let _session = trial.session_process().await?;
    let answered = async || {
        let mut exec = in_place_of_site(&trial)?;
        let answer = until(async || recorded_page(&trial).await, Option::is_some).await?;
        drop(exec.stdin.take());
        exec.wait().await?.exit_ok()?;
        Ok::<_, Box<dyn Error>>(answer.ok_or("nothing answers at the address of the process")?)
    };
    let (first, second) = (answered().await?, answered().await?);
    assert_eq!((first.1.as_str(), &second), ("program", &first), "the port and the page of each program");
    Ok(())
}

#[tokio::test]
async fn up_takes_over_a_process_once_the_program_that_ran_before_it_ends() -> Result<(), Box<dyn Error>> {
    let trial = Checkout::new(&local_docker().await?, "program")?;
    let queue = json!({ "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } });
    let worker = json!({ "id": "app:worker", "source": { "image": { "reference": BUSYBOX } }, "processes": { "queue": queue } });
    trial.define(&json!({ "apps": [printing("site", "beside"), worker] }))?;
    let _session = trial.session_process().await?;
    let mut exec = trial.engine(&["exec", QUEUE, "--", "sh", "-c", "echo started; exec cat"])?.stdin(Stdio::piped()).spawn()?;
    timeout(Duration::from_mins(1), exec.stdout.as_mut().ok_or("`exec` has no output")?.read_u8()).await.map_err(|_| "the program never started")??;
    let mut up = trial.up().await?;
    assert!(serving(&up.session, QUEUE).is_err(), "beside the program: {:?}", up.session);
    assert_eq!(page(&up.session, SITE).await?, "beside", "what else `up` starts");
    drop(exec.stdin.take());
    exec.wait().await?.exit_ok()?;
    up.reports.until(|session| serving(session, QUEUE).is_ok()).await?;
    up.interrupted().await
}

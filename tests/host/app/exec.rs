use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::process::Stdio;

use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, app, image};

use crate::support::BUSYBOX;
use crate::support::checkout::{Checkout, Up, container, page, serving};
use crate::support::fixtures::{settles, until};
use crate::support::programs::{httpd, idle, site};

// --- [VALUES] --------------------------------------------------------------------------

const PROGRAM: &str = "process.stdin.resume().on('end', () => process.exit());
require('node:http').createServer((_, answer) => answer.end('program')).listen(process.env.PORT, '127.0.0.1');";

// --- [FIXTURES] ------------------------------------------------------------------------

fn in_place_of(process: &str, trial: &Checkout) -> io::Result<Child> { trial.engine(&["exec", process, "--", "node", "-e", PROGRAM]).stdin(Stdio::piped()).spawn() }

async fn recorded_page(process: &str, trial: &Checkout) -> Outcome<Option<(NonZero<u16>, String)>> {
    let process = process.parse::<Address>()?;
    let Some(port) = trial.state().await?.checkout.and_then(|checkout| checkout.ports.get(&process).copied()) else { return Ok(None) };
    let asking = async { reqwest::get(format!("http://127.0.0.1:{port}/")).await?.text().await };
    Ok(asking.await.ok().map(|page| (port, page)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_program_answers_in_place_of_a_process_whose_container_comes_back_with_the_edits_made_meanwhile() -> Outcome {
    let trial = Checkout::new("program").await?;
    let first = site("site", "first");
    let notes = app("notes", image(BUSYBOX)).processes("web", idle().env("SITE_URL", first.select("web").url()));
    let (declare, replaced) = (|site: &App| trial.declare(&trial.backend().apps([site, &notes])), first.select("web").address());
    declare(&first)?;
    let _session = trial.session_process().await?;
    let mut up = trial.up().await?;
    let (before, session) = (trial.docker.components().await?, up.session.clone());
    let peer = container(&session, &notes)?;
    let answers = async || -> Outcome<[String; 2]> { Ok([page(&session, &first).await.unwrap_or_default(), trial.docker.run(peer, &["sh", "-c", r#"wget -q -T 5 -O - "$SITE_URL" || true"#]).await?]) };
    assert_eq!(answers().await?, ["first"; 2], "what a browser gets, and a peer that calls the process by its name");

    let mut exec = in_place_of(&replaced, &trial)?;
    settles(&answers, ["program"; 2], "while a program runs in its place").await?;
    exec.kill().await?;
    settles(&answers, ["first"; 2], "after the program was killed").await?;
    assert_eq!(trial.docker.components().await?, before, "containers after the program was killed");

    let mut exec = in_place_of(&replaced, &trial)?;
    settles(&answers, ["program"; 2], "while the next program runs in its place").await?;
    declare(&site("site", "second"))?;
    let edited = up.settled().await?;
    assert_eq!(answers().await?, ["program"; 2], "after an edit beside the program: {:?}", edited.failure);
    exec.wait().await?.exit_ok()?;
    settles(&answers, ["second"; 2], "once the program has ended").await?;
    up.interrupted().await
}

#[tokio::test]
async fn programs_answer_in_place_of_processes_nobody_started_and_up_takes_over_once_the_last_one_ends() -> Outcome {
    let trial = Checkout::new("program").await?;
    let site = app("site", image(BUSYBOX)).processes("web", httpd("container").port(8080).env("PORT", "1"));
    let worker = app("worker", image(BUSYBOX)).processes("queue", idle());
    trial.declare(&trial.backend().apps([&site, &worker]))?;
    let process = site.select("web").address();
    let _session = trial.session_process().await?;
    let answered = async || -> Outcome<(NonZero<u16>, String)> {
        let mut exec = in_place_of(&process, &trial)?;
        let answer = until(async || recorded_page(&process, &trial).await, Option::is_some).await?;
        exec.wait().await?.exit_ok()?;
        Ok(answer.ok_or("nothing answers at the address of the process")?)
    };
    let (first, second) = (answered().await?, answered().await?);
    assert_eq!((first.1.as_str(), &second), ("program", &first), "the port and the page of each program");

    let mut exec = trial.engine(&["exec", &worker.select("queue").address(), "--", "sh", "-c", "echo started; exec cat"]).stdin(Stdio::piped()).spawn()?;
    timeout(Duration::from_mins(1), exec.stdout.as_mut().ok_or("`exec` has no output")?.read_u8()).await.map_err(|_| "the program never started")??;
    let mut up = Up::open(&mut trial.engine(&["up"])).await?;
    assert!(serving(&up.session, &worker).is_err(), "beside the program: {:?}", up.session);
    assert_eq!(page(&up.session, &site).await?, "container", "what else `up` starts");
    exec.wait().await?.exit_ok()?;
    up.until(|session| serving(session, &worker).is_ok()).await?;
    up.interrupted().await
}

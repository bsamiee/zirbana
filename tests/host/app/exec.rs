use core::num::NonZero;
use std::process::Stdio;

use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, app, image};

use crate::support::checkout::{Checkout, Up, fetched, page, serving};
use crate::support::fixtures::{eventually, settles};
use crate::support::programs::{httpd, idle};
use crate::support::{BUSYBOX, Invocation, Running};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn programs_answer_in_place_of_processes_that_nobody_started_or_that_run_which_come_back_with_the_edits_made_meanwhile() -> Outcome {
    const PROGRAM: &[&str] = &[
        "node",
        "-e",
        "process.stdin.resume().on('end', () => process.exit());
require('node:http').createServer((_, answer) => answer.end('program')).listen(process.env.PORT, '127.0.0.1');",
    ];
    let trial = Checkout::new("program").await?;
    let site = |word: &str| app("site", image(BUSYBOX)).processes("web", httpd(word).port(8080).env("PORT", "1"));
    let (first, worker) = (site("first"), app("worker", image(BUSYBOX)).processes("queue", idle()));
    let notes = app("notes", image(BUSYBOX)).processes("web", idle().env("SITE_URL", first.select("web").url()));
    let declare = |site: &App| trial.declare(&trial.backend().apps([site, &worker, &notes]));
    let (web, queue) = (first.select("web").address(), worker.select("queue").address());
    let in_place_of = |process: &str, program: &[&str]| -> Outcome<Running> { trial.engine(&[&["exec", process, "--"], program].concat()).stdin(Stdio::piped()).start() };
    declare(&first)?;
    let _session = trial.session_process().await?;
    let recorded = async || -> Outcome<(NonZero<u16>, String)> {
        let checkout = trial.state().await?.checkout.ok_or("nothing is recorded of the checkout")?;
        let port = *checkout.ports.get(&web.parse()?).ok_or("the process has no address yet")?;
        Ok((port, fetched(&format!("http://127.0.0.1:{port}/")).await?))
    };
    let answered = async || -> Outcome<(NonZero<u16>, String)> {
        let mut exec = in_place_of(&web, PROGRAM)?;
        let answer = exec.until(eventually(&recorded)).await??;
        exec.text().await.map(|_| answer)
    };
    let (one, two) = (answered().await?, answered().await?);
    assert_eq!((one.1.as_str(), &two), ("program", &one), "the port and the page of each program");

    let started = trial.path("started");
    let mut working = in_place_of(&queue, &["sh", "-c", r#": >"$0" && exec cat"#, started.to_str().ok_or("the home of the case is no text")?])?;
    working.until(eventually(async || Ok(fs_err::metadata(&started).map(drop)?))).await??;
    let mut up = Up::open(&mut trial.engine(&["up"])).await?;
    assert!(serving(&up.session, &worker).is_err(), "beside the program: {:?}", up.session);
    working.text().await?;
    let session = up.until(|session| serving(session, &worker).is_ok()).await?;

    let before = trial.docker.components().await?;
    let asked = async || trial.docker.inside(notes.address(), r#"wget -q -T 5 -O - "$SITE_URL" || true"#).await;
    let answers = async || -> Outcome<[String; 2]> { Ok([page(&session, &first).await.unwrap_or_default(), asked().await?]) };
    settles(&answers, ["first"; 2], "what a browser gets, and a peer that calls the process by its name").await?;
    let mut exec = in_place_of(&web, PROGRAM)?;
    exec.until(settles(&answers, ["program"; 2], "while a program runs in its place")).await??;
    exec.killed().await?;
    settles(&answers, ["first"; 2], "after the program was killed").await?;
    assert_eq!(trial.docker.components().await?, before, "containers after the program was killed");
    let mut exec = in_place_of(&web, PROGRAM)?;
    exec.until(settles(&answers, ["program"; 2], "while the next program runs in its place")).await??;
    declare(&site("second"))?;
    let edited = up.settled().await?;
    assert_eq!(answers().await?, ["program"; 2], "after an edit beside the program: {:?}", edited.failure);
    exec.text().await?;
    settles(&answers, ["second"; 2], "once the program has ended").await?;
    up.interrupted().await
}

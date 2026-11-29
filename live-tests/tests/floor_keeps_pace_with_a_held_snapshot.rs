use core::time::Duration;
use core::{assert_matches, iter};
use std::io;

use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::models::{ContainerCreateBody, HostConfig};
use bollard::query_parameters::{CreateContainerOptions, RemoveContainerOptions};
use futures::stream::{self, StreamExt as _, TryStreamExt as _};
use nonempty_collections::{IntoNonEmptyIterator as _, NonEmptyIterator as _};
use serde::Deserialize;
use tokio::io::AsyncWriteExt as _;
use tokio::time::{self, Instant};
use zirbana_catalog::{Member, WORK, WORK_VERSION};
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::{Docker, changed, daemon, dialed};
use zirbana_planner::PlanError;
use zirbana_planner::docker::{Change, image};

use crate::ssh_reaches_docker_on_a_machine::{Untried, machine};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Arm {
    Unlifted,
    Lifted,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const SERVER: &str = "zirbana-trial-floor";
const SCRIPTS: [(&str, &str); 3] = [
    ("/tmp/send.sql", "SELECT zirbana.send('jobs', '{\"n\":1}');\n"),
    (
        "/tmp/lease.sql",
        "SELECT coalesce(l.id, '') AS id, coalesce(l.delivery, '') AS delivery, (l.id IS NULL)::int AS empty \
         FROM (SELECT) AS one LEFT JOIN zirbana.lease('jobs', 5, '30 seconds', 'attempts', 1) AS l ON true \\gset\n\
         \\if :empty\n\\sleep 50 ms\n\\else\nSELECT zirbana.complete(:id::uuid, :delivery::uuid);\n\\endif\n",
    ),
    ("/tmp/lift.sql", "SELECT zirbana.lift();\n\\sleep 1 s\n"),
];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Deserialize)]
struct Sample {
    done: u64,
    backlog: u64,
    lag: Option<f64>,
    below: u64,
}

#[derive(Debug, Clone, Copy)]
struct Window {
    completed: u64,
    ended: Sample,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Unmeasured {
    #[error("`{command}` in the server's container ended {code:?}: {said}")]
    Exited { command: String, code: Option<i64>, said: String },
    #[error("the server answered no connection in {within:?}")]
    Unready { within: Duration },
    #[error(transparent)]
    Machine(#[from] Box<Untried>),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Json(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn ran(docker: &Docker, command: &[&str]) -> Result<String, Unmeasured> {
    let options = CreateExecOptions {
        cmd: Some(command.iter().map(|word| (*word).to_owned()).collect()),
        user: Some("postgres".to_owned()),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        ..CreateExecOptions::default()
    };
    let exec = docker.create_exec(SERVER, options).await?;
    let said = match docker.start_exec(&exec.id, None).await? {
        StartExecResults::Attached { output, input: _ } => {
            let text = output.map_ok(|frame| String::from_utf8_lossy(&frame.into_bytes()).into_owned());
            text.try_collect::<String>().await?
        }
        StartExecResults::Detached => String::new(),
    };
    match docker.inspect_exec(&exec.id).await?.exit_code {
        Some(0) => Ok(said),
        code => Err(Unmeasured::Exited { command: command.join(" "), code, said }),
    }
}

async fn removed(docker: &Docker) -> Result<(), bollard::errors::Error> {
    match docker.remove_container(SERVER, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await {
        Ok(()) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_lifted_floor_completes_at_the_send_rate_through_a_held_snapshot_where_an_unlifted_one_falls() -> Result<(), Unmeasured> {
    async fn served(docker: &Docker) -> Result<(), Unmeasured> {
        const READY: Duration = Duration::from_mins(1);
        let wanted = image(Member::Postgres, &daemon(docker).await?)?;
        Box::pin(changed(docker, Change::Pull(wanted.clone()))).await.map_err(|failures| failures.into_nonempty_iter().reduce(|_, last| last))?;
        let body = ContainerCreateBody {
            image: Some(wanted.name),
            cmd: Some(["postgres", "-c", "shared_buffers=512MB"].map(str::to_owned).to_vec()),
            env: Some(vec!["POSTGRES_PASSWORD=zirbana-trial".to_owned()]),
            host_config: Some(HostConfig { shm_size: Some(1 << 30), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        docker.create_container(Some(CreateContainerOptions { name: Some(SERVER.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        docker.start_container(SERVER, None).await?;
        let deadline = Instant::now() + READY;
        while let Err(Unmeasured::Exited { command: _, code: _, said: _ }) = ran(docker, &["pg_isready", "--host=127.0.0.1", "--quiet"]).await {
            (Instant::now() < deadline).ok_or(Unmeasured::Unready { within: READY })?;
            time::sleep(Duration::from_millis(250)).await;
        }
        for (path, text) in SCRIPTS {
            ran(docker, &["sh", "-c", "printf '%s' \"$1\" > \"$0\"", path, text]).await?;
        }
        Ok(())
    }
    async fn measured(docker: &Docker, rate: u32, arm: Arm) -> Result<Vec<Window>, Unmeasured> {
        const DATABASE: &str = "floor";
        const RUN: Duration = Duration::from_secs(160);
        const HELD_FROM: Duration = Duration::from_secs(10);
        const HELD_FOR: Duration = Duration::from_secs(140);
        const SAMPLED: Duration = Duration::from_secs(10);
        const CLIENTS: &str = "32";
        const SAMPLE: &str = "SELECT json_build_object(\
            'done', (SELECT count(*) FROM zirbana.job WHERE state = 'done'), \
            'backlog', (SELECT count(*) FROM zirbana.job WHERE state = 'waiting' AND delivery IS NULL), \
            'lag', (SELECT extract(epoch FROM clock_timestamp() - floor)::float8 FROM zirbana.queue WHERE name = 'jobs' AND floor > '-infinity'), \
            'below', (SELECT count(*) FROM zirbana.job j JOIN zirbana.queue q ON q.name = j.queue \
            WHERE j.state = 'waiting' AND j.visible_at < q.floor))";
        let ([send, lease, lift], seconds, paced) = (SCRIPTS.map(|(path, _)| path), RUN.as_secs().to_string(), rate.to_string());
        let versioned = format!("SELECT set_config('zirbana.version', '{WORK_VERSION}', true)");
        let held = format!("SELECT pg_sleep({})", HELD_FOR.as_secs());
        let pgbench = |script: &'static str, clients: &'static str| {
            let run = ["--client", clients, "--jobs", clients, "--time", &seconds, DATABASE];
            [["pgbench", "--no-vacuum", "--protocol=prepared", "--progress=10", "--file", script].as_slice(), &run].concat()
        };
        let (sending, working) = ([pgbench(send, CLIENTS).as_slice(), &["--rate", &paced]].concat(), pgbench(lease, CLIENTS));
        ran(docker, &["dropdb", "--if-exists", "--force", DATABASE]).await?;
        ran(docker, &["createdb", DATABASE]).await?;
        ran(
            docker,
            &[
                "psql",
                "--dbname",
                DATABASE,
                "--quiet",
                "--single-transaction",
                "--set=ON_ERROR_STOP=1",
                "--command",
                &versioned,
                "--command",
                WORK,
                "--command",
                "SELECT zirbana.home('jobs', false, '7 days', '{}')",
            ],
        )
        .await?;
        let started = Instant::now();
        let holding = async {
            time::sleep_until(started + HELD_FROM).await;
            ran(
                docker,
                &[
                    "psql",
                    "--dbname",
                    DATABASE,
                    "--set=ON_ERROR_STOP=1",
                    "--command",
                    "BEGIN ISOLATION LEVEL REPEATABLE READ",
                    "--command",
                    "SELECT count(*) FROM zirbana.job",
                    "--command",
                    &held,
                    "--command",
                    "COMMIT",
                ],
            )
            .await
        };
        let lifting = async {
            match arm {
                Arm::Unlifted => Ok(String::new()),
                Arm::Lifted => ran(docker, &pgbench(lift, "1")).await,
            }
        };
        let instants = iter::successors(Some(Duration::ZERO), |at| Some(*at + SAMPLED)).take_while(|at| *at <= RUN);
        let sampling = stream::iter(instants)
            .then(async |at| {
                time::sleep_until(started + at).await;
                let said = ran(docker, &["psql", "--dbname", DATABASE, "--no-align", "--tuples-only", "--command", SAMPLE]).await?;
                Ok::<_, Unmeasured>(serde_path_to_error::deserialize::<_, Sample>(&mut serde_json::Deserializer::from_str(&said))?)
            })
            .try_collect::<Vec<_>>();
        let (senders, workers, lifter, holder, samples) = tokio::join!(ran(docker, &sending), ran(docker, &working), lifting, holding, sampling);
        let said = [senders?, workers?, lifter?, holder?].concat();
        let samples = samples?;
        let windows = iter::zip(&samples, samples.iter().skip(1));
        let windows = windows.map(|(before, after)| Window { completed: (after.done - before.done) / SAMPLED.as_secs(), ended: *after });
        let windows = windows.collect::<Vec<_>>();
        let rows = iter::zip(&windows, 1..).map(|(Window { completed, ended: Sample { done: _, backlog, lag, below } }, window)| {
            format!("{:>3} s  {completed:>5}/s  backlog {backlog:>6}  floor lag {lag:>6.2?}  below {below}", window * SAMPLED.as_secs())
        });
        tokio::io::stdout().write_all(format!("{rate} a second, {arm:?}:\n{said}{}\n", rows.collect::<Vec<_>>().join("\n")).as_bytes()).await?;
        Ok(windows)
    }
    const RATE: u32 = 2000;
    let machine = machine().await.map_err(Box::new)?;
    let docker = dialed(&machine)?;
    removed(&docker).await?;
    let outcome = async {
        served(&docker).await?;
        let unlifted = measured(&docker, RATE, Arm::Unlifted).await?;
        Ok::<_, Unmeasured>((unlifted, measured(&docker, RATE, Arm::Lifted).await?))
    }
    .await;
    removed(&docker).await?;
    let (unlifted, lifted) = outcome?;
    let rate = u64::from(RATE);
    let paced = |windows: &[Window]| windows.iter().all(|window| window.completed * 10 >= rate * 9);
    let fell = |windows: &[Window]| windows.iter().map(|window| window.completed).sum::<u64>() * 2 < rate * 4;
    assert_matches!(lifted.get(2..15), Some(held) if paced(held), "a lifted floor keeps 90% of {rate} a second through the hold");
    assert!(lifted.iter().all(|window| window.ended.below == 0), "no waiting job sits below a lifted floor at any sample");
    assert_matches!(lifted.get(14), Some(Window { completed: _, ended }) if ended.backlog <= rate, "one second of sends waits at most");
    assert_matches!(unlifted.get(11..15), Some(late) if fell(late), "an unlifted queue completes under half of {rate} a second late in the hold");
    Ok(())
}

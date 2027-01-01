use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpSocket;
use tokio::time::Instant;
use zirbana_service_manager::liveness::{Kind, Liveness, Probes, Question, Records, Services, Stage, State, Supervised, Watchdog};
use zirbana_service_manager::supervision::{Check, Scope};
use zirbana_service_manager::{Manager, ProcessState, ServiceId, ServiceManager, ServiceStatus};
use zirbana_ssh_tests::with_host;
use zirbana_terminal::process::ExitStatus;

use crate::fixtures::{PREFIX, first, services};
use crate::readiness::loopback;

// --- [VALUES] --------------------------------------------------------------------------

const PROVEN: State = State { stage: Stage::Serving { failures: 0 }, has_passed: true, restarts: 0 };
const UNPROVEN: State = State { has_passed: false, ..PROVEN };

// --- [FIXTURES] ------------------------------------------------------------------------

const fn probes() -> Probes {
    let question = Question::Response(const { NonZero::new(8080).unwrap() });
    Probes { liveness: Liveness { question, every: Duration::from_secs(10), within: Duration::from_secs(2), failures: const { NonZero::new(3).unwrap() } }, starts_within: Duration::from_mins(1), .. }
}

fn launchd(command: &str) -> (u32, Vec<u8>) {
    match command {
        "launchctl list" => (0, "PID\tStatus\tLabel\n17473\t1\tcom.apple.Finder\n71692\t2\texample.web\n-\t3\texample.api\n-\t-6\texample.db\n-\t0\texamples.web\n".into()),
        "launchctl print-disabled gui/501" => (0, "disabled services = {\n\t\"example.api\" => enabled\n\t\"example.db\" => disabled\n}\n".into()),
        "id -u" => (0, "501\n".into()),
        read if read.starts_with("sh -c ") => (0, Vec::new()),
        other => (127, other.into()),
    }
}

async fn served(socket: TcpSocket, status: &str) -> io::Result<()> {
    let listener = socket.listen(16)?;
    loop {
        let (mut peer, _) = listener.accept().await?;
        if peer.read(&mut [0; 1024]).await? > 0 {
            peer.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n").as_bytes()).await?;
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [STATES]

#[rstest]
#[case::failures_in_a_row(PROVEN, &[(0, '+'), (10, '-'), (20, '-'), (30, '-')], Some(30))]
#[case::an_answer_between_failures(PROVEN, &[(0, '+'), (10, '-'), (20, '-'), (30, '+'), (40, '-'), (50, '-')], None)]
#[case::failures_while_it_starts(PROVEN, &[(10, '-'), (20, '-'), (30, '-'), (40, '-'), (59, '-')], None)]
#[case::a_start_that_never_ends(PROVEN, &[(30, '-'), (60, '-'), (70, '-'), (80, '-'), (90, '-')], Some(90))]
#[case::another_start_between_failures(PROVEN, &[(0, '+'), (10, '-'), (20, '-'), (21, 'n'), (30, '-'), (40, '-'), (80, '-')], None)]
#[case::another_start_that_hangs(PROVEN, &[(0, '+'), (10, 'n'), (20, '+'), (30, '-'), (40, '-'), (50, '-')], Some(50))]
#[case::a_probe_that_never_passed(UNPROVEN, &[(0, '+'), (10, '-'), (20, '-'), (30, '-'), (600, '-')], None)]
#[case::a_probe_that_passed_once(UNPROVEN, &[(0, '+'), (10, '+'), (20, '-'), (30, '-'), (40, '-')], Some(40))]
fn a_program_hangs_after_failures_in_a_row_once_it_has_started_and_passed(#[case] first: State, #[case] turns: &[(u64, char)], #[case] want: Option<u64>) {
    let (probes, opened) = (probes(), Instant::now());
    let mut states = turns.iter().scan(probes.started(first, opened), |state, &(at, answer)| {
        let now = opened + Duration::from_secs(at);
        *state = match answer {
            'n' => probes.started(*state, now),
            answer => state.judged(answer == '+', now),
        };
        Some((at, probes.is_hung(*state)))
    });
    assert_eq!(states.find_map(|(at, is_hung)| is_hung.then_some(at)), want, "`n` starts it again and the first `+` ends a start: {turns:?}");
}

#[test]
fn each_restart_that_does_not_help_waits_longer_and_others_wait_for_the_first_alone() {
    let (probes, now) = (probes(), Instant::now());
    let restarts = iter::successors(Some(probes.restarted(PROVEN, now)), |state| Some(probes.restarted(*state, now))).take(5).collect::<Vec<_>>();
    let lasts = |state: &State, seconds| state.is_returning(now + Duration::from_secs(seconds));
    let patience = |state: &State| if let Stage::Starting { until } = state.stage { (until - now).as_secs() } else { 0 };
    assert_eq!(restarts.iter().map(|state| (patience(state), lasts(state, 0))).collect::<Vec<_>>(), [(60, true), (120, false), (240, false), (300, false), (300, false)]);
    let back = restarts.iter().map(|state| state.judged(true, now)).collect::<Vec<_>>();
    assert_eq!((restarts.first().map(|first| lasts(first, 60)), back.first().map(|first| lasts(first, 0)), lasts(&probes.started(PROVEN, now), 0)), (Some(false), Some(false), false));
    assert_eq!(back.last().map(|last| patience(&probes.restarted(last.judged(true, now), now))), Some(60), "once it passes, the next restart is a first one");
}

// --- [LAUNCHD]

#[tokio::test]
async fn launchd_tells_how_each_job_of_an_owner_runs_or_ended() -> Result<(), Box<dyn Error>> {
    let read = with_host(launchd, async |host| {
        let services = ServiceManager { machine: host.into(), ..services(Manager::Launchd, Path::new("/Users/dev")) };
        Ok((services.observe(PREFIX, &[]).await.map_err(first)?.services, services.status(&ServiceId::new("example.we".to_owned(), Scope::User)).await?))
    });
    let want = [
        ("api", ProcessState::Ended(ExitStatus::Exited(3)), None),
        ("db", ProcessState::Ended(ExitStatus::Signalled(6)), Some(false)),
        ("web", ProcessState::Running { pid: const { NonZero::new(71_692).unwrap() } }, None),
    ];
    let want = want.map(|(name, process, enabled)| (ServiceId::new(format!("{PREFIX}{name}"), Scope::User), ServiceStatus { process, enabled, ..ServiceStatus::default() }));
    assert_eq!(read.await?, (BTreeMap::from(want), Some(ServiceStatus::default())));
    Ok(())
}

#[tokio::test]
async fn a_job_passes_by_its_own_answer_beside_another_program_on_ipv6() -> Result<(), Box<dyn Error>> {
    let (other, own) = loopback()?;
    let question = Question::Check(Check::Http { port: own.local_addr()?.port().try_into()?, path: "/".to_owned() });
    let probes = Probes { liveness: Liveness { question, every: Duration::from_millis(50), ..probes().liveness }, .. };
    let watching = with_host(launchd, async |host| {
        let manager = ServiceManager { machine: host.into(), ..services(Manager::Launchd, Path::new("/Users/dev")) };
        let jobs = Services { manager, scope: Scope::User, programs: [("example.web".to_owned(), Supervised { user: None, probes })].into() };
        let watchdog = Watchdog::from(Records::default());
        let mut records = watchdog.records();
        tokio::select! {
            passed = records.wait_for(|records| records.of(Kind::Service).contains_key("example.web")) => drop(passed?),
            () = watchdog.supervise(&jobs) => return Err("the watchdog ended".into()),
        }
        Ok(())
    });
    tokio::select! {
        passed = watching => passed,
        Err(broken) = served(other, "503 Service Unavailable") => Err(broken.into()),
        Err(broken) = served(own, "200 OK") => Err(broken.into()),
    }
}

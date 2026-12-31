use core::error::Error;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::HashMap;
use std::io::{self, ErrorKind};

use futures::{Stream, StreamExt, stream};
use nonempty_collections::NEVec;
use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpSocket;
use tokio::time::{Instant, timeout};
use zirbana_service_manager::liveness::{Change, Kind, Liveness, Probes, Process, Programs, Question, Records, Stage, Start, State, Watchdog};
use zirbana_service_manager::supervision::Check;

use crate::readiness::loopback;

// --- [FIXTURES] ------------------------------------------------------------------------

const PROVEN: State = State { stage: Stage::Serving { failures: 0 }, has_passed: true, restarts: 0 };

const UNPROVEN: State = State { has_passed: false, ..PROVEN };

const fn probes() -> Probes {
    let question = Question::Response(const { NonZero::new(8080).unwrap() });
    Probes { liveness: Liveness { question, every: Duration::from_secs(10), within: Duration::from_secs(2), failures: const { NonZero::new(3).unwrap() } }, starts_within: Duration::from_mins(1), .. }
}

struct Web(NonZero<u16>);

impl Programs for Web {
    const KIND: Kind = Kind::Service;

    type Error = io::Error;

    fn changes(&self) -> impl Stream<Item = Change> { stream::iter([Change::Listed(["web".to_owned()].into())]).chain(stream::pending()) }

    async fn probes(&self, _: &str) -> io::Result<Option<Probes>> {
        let question = Question::Check(Check::Http { port: self.0, path: "/".to_owned() });
        Ok(Some(Probes { liveness: Liveness { question, every: Duration::from_millis(50), ..probes().liveness }, .. }))
    }

    async fn observe(&self, name: &str) -> io::Result<Option<Process>> { Ok(Some(Process { name: name.to_owned(), start: Start::Process(NonZero::<u32>::MIN), labels: HashMap::new(), .. })) }

    async fn execute(&self, _: &str, _: &NEVec<String>) -> io::Result<()> { Ok(()) }

    async fn restart(&self, _: &str) -> io::Result<()> { Ok(()) }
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

#[tokio::test]
async fn a_service_passes_by_its_own_answer_beside_another_program_on_ipv6() -> Result<(), Box<dyn Error>> {
    let drawn = iter::repeat_with(loopback).find(|drawn| !matches!(drawn, Err(taken) if taken.kind() == ErrorKind::AddrInUse));
    let (other, own) = drawn.ok_or("a port is free")??;
    let (web, watchdog) = (Web(own.local_addr()?.port().try_into()?), Watchdog::from(Records::default()));
    let mut records = watchdog.records();
    tokio::select! {
        passed = timeout(Duration::from_secs(10), records.wait_for(|records| records.of(Kind::Service).contains_key("web"))) => drop(passed??),
        () = watchdog.supervise(&web) => return Err("the watchdog ended".into()),
        Err(broken) = served(other, "503 Service Unavailable") => return Err(broken.into()),
        Err(broken) = served(own, "200 OK") => return Err(broken.into()),
    }
    Ok(())
}

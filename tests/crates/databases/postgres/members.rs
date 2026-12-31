use core::{error::Error, iter};

use proptest::collection::vec;
use proptest::prelude::{Just, prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::select;
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use zirbana_postgres::replication::{DataDirectory, Doubt, Lsn, Member, MemberName, Mode, Position, Standby, Verdict};

use super::replication::{at, changed, forks, named, numbered, standby, writer};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Server {
    data: DataDirectory,
    commits: Vec<usize>,
}

impl Server {
    const fn is_writing(&self) -> bool { self.data.is_running && matches!(self.data.mode, Mode::Writing) }

    fn answer(&self) -> Result<Member, &'static str> {
        let member = if self.is_writing() { writer } else { standby };
        self.data.is_running.ok_or("its port is closed").map(|()| Member { ancestors: self.data.ancestors.clone(), ..member(self.data.position, &[]) })
    }

    fn committing(self, commit: usize) -> Self {
        let commits = self.commits.into_iter().chain([commit]).collect::<Vec<_>>();
        Self { data: DataDirectory { position: at(self.data.position.timeline, commits.len() as u64), ..self.data }, commits }
    }

    fn following(&self, writer: &Self) -> Result<Self, String> {
        writer.commits.starts_with(&self.commits).ok_or_else(|| format!("{self:?} drops commits to follow {writer:?}"))?;
        Ok(Self { data: DataDirectory { mode: Mode::Following, ..writer.data.clone() }, ..writer.clone() })
    }

    fn promoted(self, former: u32) -> Self {
        let Position { timeline, lsn, .. } = self.data.position;
        let ancestors = iter::chain(self.data.ancestors, [(timeline, lsn)]).collect();
        Self { data: DataDirectory { position: at(timeline.max(former) + 1, lsn.0), ancestors, mode: Mode::Writing, is_running: true }, ..self }
    }
}

#[derive(Debug, Clone, Copy)]
enum Event {
    Turn,
    PowerCut,
    Commit,
    Election,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn directory(position: Position, ancestors: &[(u32, u64)], mode: Mode, is_running: bool) -> DataDirectory { DataDirectory { position, ancestors: forks(ancestors), mode, is_running } }

fn last_writer(lsn: u64, mode: Mode) -> DataDirectory { directory(at(2, lsn), &[(1, 50)], mode, mode == Mode::Writing) }

fn turned(servers: &[Server], names: &[MemberName], index: usize) -> Result<Server, String> {
    let own = servers.get(index).cloned().ok_or_else(|| format!("no server {index}"))?;
    let answers = names.iter().cloned().zip(servers.iter().map(Server::answer)).enumerate().filter(|(other, _)| *other != index).map(|(_, answer)| answer).collect();
    let judged = |is_running| {
        let data = DataDirectory { is_running, ..own.data.clone() };
        let verdict = data.judge(&answers);
        (data.next(&verdict), verdict)
    };
    Ok(match judged(own.data.is_running) {
        (mode, verdict) if own.data.is_running && mode == own.data.mode => {
            let ahead = names.iter().zip(servers).find(|(name, server)| server.is_writing() && matches!(&verdict, Verdict::Behind { member } if member == *name));
            ahead.map(|(_, writer)| own.following(writer)).transpose()?.unwrap_or(own)
        }
        _ => Server { data: DataDirectory { mode: judged(false).0, is_running: true, ..own.data.clone() }, ..own },
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HISTORIES]

#[property_test]
fn whatever_fails_the_last_writer_goes_on_alone_and_no_commit_is_dropped_in_silence(
    #[strategy = (2..=4_usize).prop_flat_map(|count| {
        let event = select(vec![Event::Turn, Event::Turn, Event::Turn, Event::PowerCut, Event::Commit, Event::Commit, Event::Election]);
        (Just(count), vec((event, 0..count), 0..150))
    })]
    (count, events): (usize, Vec<(Event, usize)>),
) {
    let names = numbered(count)?;
    let modes = iter::chain([Mode::Writing], iter::repeat_n(Mode::Following, count - 1));
    let (mut servers, mut last) = (modes.map(|mode| Server { data: directory(at(1, 0), &[], mode, true), commits: Vec::new() }).collect::<Vec<_>>(), 0);
    let rounds = (0..4 * count).map(|turn| (Event::Turn, turn % count));
    for (number, (event, index)) in events.into_iter().chain(rounds).enumerate() {
        match event {
            Event::Turn => servers[index] = turned(&servers, &names, index).map_err(TestCaseError::fail)?,
            Event::PowerCut => servers[index].data.is_running = false,
            Event::Commit => servers.iter_mut().filter(|server| server.is_writing()).for_each(|server| *server = server.clone().committing(number)),
            Event::Election => {
                let candidates = servers.iter().enumerate().filter(|(_, server)| !servers[last].data.is_running && server.data.is_running && server.data.mode != Mode::Writing);
                if let Some((elected, server)) = candidates.max_by_key(|(_, server)| (server.data.position.timeline, server.commits.len())) {
                    servers[elected] = server.clone().promoted(servers[last].data.position.timeline);
                    last = elected;
                }
            }
        }
        prop_assert!(servers.iter().filter(|server| server.is_writing()).count() <= 1, "{servers:?}");
    }
    let writer = &servers[last];
    prop_assert!(writer.is_writing(), "server {last} wrote last in {servers:?}");
    for (index, server) in servers.iter().enumerate().filter(|(index, _)| *index != last) {
        let is_whole = server.commits == writer.commits && server.data.position == writer.data.position;
        prop_assert_eq!(server.data.mode, if is_whole { Mode::Following } else { Mode::Diverged }, "server {} beside {} in {:?}", index, last, &servers);
    }
}

// --- [VERDICTS]

#[rstest]
#[case::running_beside_a_standby_that_answered_later(last_writer(120, Mode::Writing), standby(at(2, 130), &[(1, 50)]), Mode::Writing, None)]
#[case::running_during_an_election(last_writer(120, Mode::Writing), Member { is_held: true, ..standby(at(2, 120), &[(1, 50)]) }, Mode::Writing, None)]
#[case::running_beside_a_former_writer(last_writer(120, Mode::Writing), writer(at(1, 90), &[]), Mode::Writing, None)]
#[case::second_writer_of_its_timeline(last_writer(120, Mode::Writing), writer(at(2, 130), &[(1, 50)]), Mode::Diverged, Some(at(1, 50)))]
#[case::promoted_with_all_its_commits(last_writer(120, Mode::Writing), writer(at(3, 130), &[(1, 50), (2, 120)]), Mode::Following, None)]
#[case::promoted_from_an_earlier_commit(last_writer(120, Mode::Writing), writer(at(3, 110), &[(1, 50), (2, 100)]), Mode::Diverged, Some(at(2, 100)))]
#[case::standby_of_a_promoted_member(last_writer(120, Mode::Writing), standby(at(3, 110), &[(1, 50), (2, 100)]), Mode::Diverged, Some(at(2, 100)))]
#[case::same_numbers_with_another_past(last_writer(120, Mode::Writing), writer(at(3, 200), &[(1, 40), (2, 150)]), Mode::Diverged, Some(at(1, 40)))]
#[case::disk_of_an_earlier_day(last_writer(60, Mode::Waiting), standby(at(2, 100), &[(1, 50)]), Mode::Following, None)]
#[case::record_cut_in_half_by_a_power_cut(
    last_writer(100, Mode::Waiting),
    changed(standby(at(2, 108), &[(1, 50)]), |standby| Standby { replayed: Lsn(100), ..*standby }),
    Mode::Writing,
    None
)]
fn a_last_writer_stops_for_another_one_alone(#[case] own: DataDirectory, #[case] other: Member, #[case] expected: Mode, #[case] fork: Option<Position>) -> Result<(), Box<dyn Error>> {
    let verdict = own.judge(&named([("other", Ok::<_, &str>(other))])?);
    let diverged = match verdict {
        Verdict::Diverged { fork, .. } => fork,
        Verdict::Latest | Verdict::Behind { .. } | Verdict::Undecided { .. } => None,
    };
    assert_eq!((own.next(&verdict), diverged), (expected, fork), "what follows, and the last position both have in common: {verdict}");
    Ok(())
}

#[test]
fn a_last_writer_names_everybody_it_waits_for() -> Result<(), Box<dyn Error>> {
    let own = directory(at(2, 120), &[(1, 50)], Mode::Writing, false);
    let elsewhere = Position { system: own.position.system ^ 1, ..own.position };
    let answers = [
        ("absent", Err("no answer")),
        ("elected", Ok(Member { is_held: true, ..standby(at(2, 120), &[(1, 50)]) })),
        ("foreign", Ok(writer(elsewhere, &[(1, 50)]))),
        ("obsolete", Ok(writer(at(1, 90), &[]))),
        ("present", Ok(standby(at(2, 110), &[(1, 50)]))),
        ("slow", Ok(changed(standby(at(2, 150), &[(1, 50)]), |standby| Standby { replayed: Lsn(110), awaits_wal: false, ..*standby }))),
    ];
    let verdict = own.judge(&named(answers)?);
    let doubts =
        named([("absent", Doubt::Silent("no answer".to_owned())), ("elected", Doubt::Held), ("foreign", Doubt::Foreign(elsewhere.system)), ("obsolete", Doubt::Writing), ("slow", Doubt::Replaying)])?;
    assert_eq!((own.next(&verdict), verdict), (Mode::Waiting, Verdict::Undecided { doubts }));
    Ok(())
}

#[test]
fn commits_after_a_fork_lie_on_every_later_timeline() {
    let own = directory(at(3, 90), &[(1, 50), (2, 70)], Mode::Diverged, false);
    assert_eq!(own.since(at(1, 40)).collect::<Vec<_>>(), [(1, Lsn(40)..Lsn(50)), (2, Lsn(50)..Lsn(70)), (3, Lsn(70)..Lsn(90))]);
    assert_eq!(own.since(at(2, 70)).collect::<Vec<_>>(), [(3, Lsn(70)..Lsn(90))]);
}

use core::{error::Error, ops::Range};
use std::collections::BTreeMap;

use proptest::collection::vec;
use proptest::prelude::{Just, prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::select;
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use zirbana_postgres::replication::{DataDirectory, Doubt, LimitChange, Lsn, Member, MemberName, Mode, Position, Role, Standby, Verdict};

use super::replication::{at, names, standby, writer};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Server {
    timeline: u32,
    ancestors: Vec<(u32, u64)>,
    commits: Vec<usize>,
    mode: Mode,
    is_running: bool,
}

impl Server {
    const fn position(&self) -> Position { at(self.timeline, self.commits.len() as u64) }

    fn data(&self, is_running: bool) -> DataDirectory { directory(self.position(), &self.ancestors, self.mode, is_running) }

    fn answer(&self) -> Result<Member, &'static str> {
        let member = match self.mode {
            Mode::Writing => writer(self.position(), &self.ancestors),
            Mode::Waiting | Mode::Following | Mode::Diverged => standby(self.position(), &self.ancestors),
        };
        self.is_running.ok_or("its port is closed").map(|()| member)
    }

    const fn is_writing(&self) -> bool { self.is_running && matches!(self.mode, Mode::Writing) }

    fn follow(self, writer: &Self) -> Result<Self, String> {
        writer.commits.starts_with(&self.commits).ok_or_else(|| format!("{self:?} drops commits to follow {writer:?}"))?;
        Ok(Self { timeline: writer.timeline, ancestors: writer.ancestors.clone(), commits: writer.commits.clone(), ..self })
    }

    fn promote(self, former: u32) -> Self {
        let ended = (self.timeline, self.commits.len() as u64);
        Self { timeline: self.timeline.max(former) + 1, ancestors: self.ancestors.into_iter().chain([ended]).collect(), mode: Mode::Writing, ..self }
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

fn directory(position: Position, ancestors: &[(u32, u64)], mode: Mode, is_running: bool) -> DataDirectory {
    DataDirectory { position, ancestors: ancestors.iter().map(|&(timeline, end)| (timeline, Lsn(end))).collect(), mode, is_running }
}

const fn received(received: u64, replayed: u64, awaits_wal: bool) -> Role {
    Role::Standby(Standby { receiver: None, received: Some(Lsn(received)), replayed: Lsn(replayed), awaits_wal, is_paused: false, writer: None })
}

fn turn(servers: &mut [Server], names: &[MemberName], index: usize) -> Result<(), String> {
    let own = servers.get(index).cloned().ok_or("no such server")?;
    let answers = names.iter().cloned().zip(servers.iter().map(Server::answer)).enumerate().filter(|(other, _)| *other != index).map(|(_, answer)| answer).collect::<BTreeMap<_, _>>();
    let decide = |is_running| {
        let verdict = own.data(is_running).judge(&answers);
        (own.data(is_running).next(&verdict), verdict)
    };
    let next = match decide(own.is_running) {
        (mode, Verdict::Behind { member }) if own.is_running && mode == own.mode => match names.iter().zip(&*servers).find(|(name, _)| **name == member).map(|(_, ahead)| ahead) {
            Some(ahead) if ahead.is_writing() => own.follow(ahead)?,
            Some(_) | None => own,
        },
        (mode, _) if own.is_running && mode == own.mode => own,
        _ => Server { mode: decide(false).0, is_running: true, ..own },
    };
    *servers.get_mut(index).ok_or("no such server")? = next;
    Ok(())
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
    let names = (0..count).map(|index| format!("server_{index}").parse()).collect::<Result<Vec<MemberName>, _>>()?;
    let new = |index| Server { timeline: 1, ancestors: Vec::new(), commits: Vec::new(), mode: if index == 0 { Mode::Writing } else { Mode::Following }, is_running: true };
    let (mut servers, mut last) = ((0..count).map(new).collect::<Vec<_>>(), 0);
    let rounds = (0..4).flat_map(|_| 0..count).map(|index| (Event::Turn, index));
    for (number, (event, index)) in events.into_iter().chain(rounds).enumerate() {
        match event {
            Event::Turn => turn(&mut servers, &names, index).map_err(TestCaseError::fail)?,
            Event::PowerCut => servers[index].is_running = false,
            Event::Commit => servers.iter_mut().filter(|server| server.is_writing()).for_each(|server| server.commits.push(number)),
            Event::Election if servers[last].is_running => (),
            Event::Election => {
                let candidates = servers.iter().enumerate().filter(|(_, server)| server.is_running && server.mode != Mode::Writing);
                if let Some((elected, _)) = candidates.max_by_key(|(_, server)| (server.timeline, server.commits.len())) {
                    servers[elected] = servers[elected].clone().promote(servers[last].timeline);
                    last = elected;
                }
            }
        }
        prop_assert!(servers.iter().filter(|server| server.is_writing()).count() <= 1, "{servers:?}");
    }
    prop_assert!(servers[last].is_writing(), "server {last} wrote last in {servers:?}");
    for (index, server) in servers.iter().enumerate().filter(|(index, _)| *index != last) {
        let is_part = servers[last].commits.starts_with(&server.commits);
        let expected = if is_part && server.position() == servers[last].position() { Mode::Following } else { Mode::Diverged };
        prop_assert_eq!(server.mode, expected, "server {} beside {} in {:?}", index, last, &servers);
    }
}

// --- [VERDICTS]

#[rstest]
#[case::silent(None, Mode::Writing)]
#[case::standby_asked_a_moment_later(Some(standby(at(2, 130), &[(1, 50)])), Mode::Writing)]
#[case::standby_that_waits_on_a_former_timeline(Some(standby(at(1, 90), &[])), Mode::Writing)]
#[case::writer_of_a_former_timeline(Some(writer(at(1, 90), &[])), Mode::Writing)]
#[case::election_at_a_standby(Some(Member { is_held: true, ..standby(at(2, 120), &[(1, 50)]) }), Mode::Writing)]
#[case::promoted_behind_its_last_commit(Some(writer(at(3, 110), &[(1, 50), (2, 100)])), Mode::Diverged)]
#[case::promoted_with_all_its_commits(Some(writer(at(3, 130), &[(1, 50), (2, 120)])), Mode::Following)]
#[case::follower_of_a_promoted_member(Some(standby(at(3, 110), &[(1, 50), (2, 100)])), Mode::Diverged)]
#[case::writer_on_its_own_timeline(Some(writer(at(2, 130), &[(1, 50)])), Mode::Diverged)]
fn a_running_writer_stops_for_another_one_alone(#[case] other: Option<Member>, #[case] expected: Mode) -> Result<(), Box<dyn Error>> {
    let running = directory(at(2, 120), &[(1, 50)], Mode::Writing, true);
    let [name] = names(["other"])?;
    let verdict = running.judge(&BTreeMap::from([(name, other.ok_or("no answer"))]));
    assert_eq!(running.next(&verdict), expected, "{verdict}");
    Ok(())
}

#[test]
fn a_last_writer_names_everybody_it_waits_for() -> Result<(), Box<dyn Error>> {
    let [absent, elected, foreign, obsolete, present, slow] = names(["absent", "elected", "foreign", "obsolete", "present", "slow"])?;
    let own = directory(at(2, 120), &[(1, 50)], Mode::Writing, false);
    let elsewhere = Position { system: own.position.system ^ 1, ..own.position };
    let answers = [
        (absent.clone(), Err("no answer")),
        (elected.clone(), Ok(Member { is_held: true, ..standby(at(2, 120), &[(1, 50)]) })),
        (foreign.clone(), Ok(writer(elsewhere, &[(1, 50)]))),
        (obsolete.clone(), Ok(writer(at(1, 90), &[]))),
        (present, Ok(standby(at(2, 110), &[(1, 50)]))),
        (slow.clone(), Ok(Member { role: received(150, 110, false), ..standby(at(2, 150), &[(1, 50)]) })),
    ];
    let verdict = own.judge(&answers.into());
    let doubts = [(absent, Doubt::Silent("no answer".to_owned())), (elected, Doubt::Held), (foreign, Doubt::Foreign(elsewhere.system)), (obsolete, Doubt::Writing), (slow, Doubt::Replaying)];
    assert_eq!(verdict, Verdict::Undecided { doubts: doubts.into() });
    assert_eq!(own.next(&verdict), Mode::Waiting);
    Ok(())
}

#[rstest]
#[case::record_cut_in_half_by_a_power_cut(at(2, 100), Member { role: received(108, 100, true), ..standby(at(2, 100), &[(1, 50)]) }, None)]
#[case::disk_of_an_earlier_day(at(2, 60), standby(at(2, 100), &[(1, 50)]), Some(at(2, 60)))]
#[case::continued_from_its_last_commit(at(2, 100), writer(at(3, 200), &[(1, 50), (2, 100)]), Some(at(2, 100)))]
#[case::continued_from_an_earlier_commit(at(2, 100), writer(at(3, 200), &[(1, 50), (2, 80)]), Some(at(2, 80)))]
#[case::same_numbers_with_another_past(at(2, 100), writer(at(3, 200), &[(1, 40), (2, 150)]), Some(at(1, 40)))]
#[case::second_writer_of_its_timeline(at(2, 100), writer(at(2, 150), &[(1, 50)]), Some(at(1, 50)))]
fn a_last_writer_knows_what_the_others_have_of_its_commits(#[case] position: Position, #[case] other: Member, #[case] fork: Option<Position>) -> Result<(), Box<dyn Error>> {
    let [name] = names(["other"])?;
    let expected = match fork {
        None => Verdict::Latest,
        Some(fork) if fork == position => Verdict::Behind { member: name.clone() },
        fork => Verdict::Diverged { member: name.clone(), fork },
    };
    for mode in [Mode::Writing, Mode::Waiting] {
        assert_eq!(directory(position, &[(1, 50)], mode, false).judge(&BTreeMap::from([(name.clone(), Ok::<_, &str>(other.clone()))])), expected, "{mode}");
    }
    Ok(())
}

#[test]
fn commits_after_a_fork_lie_on_every_later_timeline() {
    let own = directory(at(3, 90), &[(1, 50), (2, 70)], Mode::Diverged, false);
    let spans = |fork| own.since(fork).collect::<Vec<(u32, Range<Lsn>)>>();
    assert_eq!(spans(at(1, 40)), [(1, Lsn(40)..Lsn(50)), (2, Lsn(50)..Lsn(70)), (3, Lsn(70)..Lsn(90))]);
    assert_eq!(spans(at(2, 70)), [(3, Lsn(70)..Lsn(90))]);
}

// --- [LIMITS]

#[property_test]
fn limits_change_without_a_standby_below_its_writer(
    #[strategy = vec((1..4_u64, 1..4_u64), 2..=4)] current: Vec<(u64, u64)>,
    #[strategy = (1..4_u64, 1..4_u64)] desired: (u64, u64),
    replays_early: bool,
) {
    let limits = |(connections, senders): (u64, u64)| BTreeMap::from([("max_connections".to_owned(), connections), ("max_wal_senders".to_owned(), senders)]);
    let is_enough = |held: &BTreeMap<String, u64>, required: &BTreeMap<String, u64>| required.iter().all(|(name, value)| held.get(name) >= Some(value));
    let names = (0..current.len()).map(|index| format!("server_{index}").parse()).collect::<Result<Vec<MemberName>, _>>()?;
    let first = limits(current[0]);
    let mut members = names
        .iter()
        .zip(&current)
        .enumerate()
        .map(|(index, (name, &(connections, senders)))| {
            let raised = limits((connections.max(current[0].0), senders.max(current[0].1)));
            let member = if index == 0 { Member { limits: first.clone(), ..writer(at(1, 100), &[]) } } else { Member { limits: raised, ..standby(at(1, 100), &[]) } };
            (name.clone(), member)
        })
        .collect::<BTreeMap<_, _>>();
    let (desired, mut replayed) = (limits(desired), names.iter().skip(1).map(|name| (name.clone(), first.clone())).collect::<BTreeMap<_, _>>());
    for _ in 0..4 * names.len() {
        let end = members[&names[0]].position;
        let written = members[&names[0]].limits.clone();
        let replay = |member: &mut Member| {
            if let Role::Standby(standby) = &mut member.role {
                standby.replayed = end.lsn
            }
        };
        let answers = members.iter().map(|(name, member)| (name.clone(), Ok::<_, &str>(member.clone()))).collect();
        match LimitChange::next(&desired, &answers) {
            None => break,
            Some(LimitChange::Wait { member }) => {
                members.entry(member.clone()).and_modify(replay);
                replayed.insert(member, written);
            }
            Some(LimitChange::Restart { member, limits }) if member == names[0] => {
                let lowest = members.iter().filter(|(name, _)| **name != member).find(|(_, standby)| !is_enough(&standby.limits, &limits));
                prop_assert!(lowest.is_none(), "{lowest:?} would stop at a writer with {limits:?}");
                members.entry(member).and_modify(|writer| (writer.limits, writer.position) = (limits, at(1, end.lsn.0 + 1)));
                if replays_early {
                    let later = Lsn(end.lsn.0 + 1);
                    for (name, standby) in members.iter_mut().filter(|(name, _)| **name != names[0]) {
                        if let Role::Standby(standby) = &mut standby.role {
                            standby.replayed = later;
                        }
                        replayed.insert(name.clone(), desired.clone());
                    }
                }
            }
            Some(LimitChange::Restart { member, limits }) => {
                prop_assert!(is_enough(&limits, &replayed[&member]), "{member} refuses to start with {limits:?} after it replayed {:?}", replayed[&member]);
                members.entry(member).and_modify(|standby| standby.limits = limits);
            }
        }
    }
    prop_assert!(members.values().all(|member| member.limits == desired), "{members:?} instead of {desired:?}");
}

#[test]
fn a_writer_is_not_restarted_while_it_would_wait_for_a_silent_member() -> Result<(), Box<dyn Error>> {
    let [first, second] = names(["first", "second"])?;
    let answers = BTreeMap::from([(first, Ok(writer(at(1, 100), &[]))), (second.clone(), Err("no answer"))]);
    let more = BTreeMap::from([("max_connections".to_owned(), 200)]);
    assert_eq!(LimitChange::next(&more, &answers), Some(LimitChange::Wait { member: second }));
    Ok(())
}

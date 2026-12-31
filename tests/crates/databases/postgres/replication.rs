use core::{assert_matches, error::Error, fmt, iter, time::Duration};
use std::collections::BTreeMap;
use std::io;

use itertools::Itertools;
use jiff::Timestamp;
use proptest::collection::vec;
use proptest::option::weighted;
use proptest::prelude::{Just, any, prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::select;
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use tokio::runtime::Builder;
use zirbana_postgres::PostgresError;
use zirbana_postgres::replication::{
    Activity, BootTime, DataDirectory, Election, ElectionError, Fence, Former, InvalidMemberName, LastPosition, Loss, Lsn, Member, MemberName, Mode, Nonvoter, Objection, Policy, Position, Quorum,
    Reading, Role, Routing, Standby, Timeline, Verdict,
};
use zirbana_postgres::statistics::WalReceiverStatus;

// --- [VALUES] --------------------------------------------------------------------------

const SYSTEM: u64 = 7_431_804_457_120_934_401;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HISTORIES]

#[derive(Debug, Clone)]
struct Server {
    name: MemberName,
    data: DataDirectory,
    commits: Vec<(u32, usize)>,
}

impl Server {
    const fn is_writing(&self) -> bool { self.data.is_running && matches!(self.data.mode, Mode::Writing) }

    fn judged(&self, servers: &[Self], is_running: bool) -> Verdict {
        let answer = |server: &Self| {
            let member = if server.is_writing() { writer } else { standby };
            server.data.is_running.ok_or("its port is closed").map(|()| Member { ancestors: server.data.ancestors.clone(), ..member(server.data.position, &[]) })
        };
        let others = servers.iter().filter(|other| other.name != self.name).map(|other| (other.name.clone(), answer(other)));
        DataDirectory { is_running, ..self.data.clone() }.judge(&others.collect())
    }

    fn turned(&self, servers: &[Self]) -> Result<Self, String> {
        let verdict = self.judged(servers, self.data.is_running);
        if !self.data.is_running || verdict.mode() != self.data.mode {
            let mode = self.judged(servers, false).mode();
            return Ok(Self { data: DataDirectory { mode, is_running: true, ..self.data.clone() }, ..self.clone() });
        }
        let ahead = servers.iter().find(|server| server.is_writing() && matches!(&verdict, Verdict::Behind { ahead } if *ahead == server.name));
        let Some(Self { data, commits, .. }) = ahead else { return Ok(self.clone()) };
        commits.starts_with(&self.commits).ok_or_else(|| format!("{self:?} drops commits to follow {ahead:?}"))?;
        Ok(Self { name: self.name.clone(), data: DataDirectory { mode: Mode::Following, ..data.clone() }, commits: commits.clone() })
    }

    fn committing(self, commit: usize) -> Self {
        let timeline = self.data.position.timeline;
        let commits = self.commits.into_iter().chain([(timeline, commit)]).collect::<Vec<_>>();
        Self { data: DataDirectory { position: at(timeline, commits.len() as u64), ..self.data }, commits, ..self }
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

// --- [ELECTIONS]

pub(super) struct Stopped(pub(super) MemberName);

impl Fence for Stopped {
    fn member(&self) -> &MemberName { &self.0 }
}

struct Failover {
    last: LastPosition,
    quorum: Option<Quorum> = None,
    ancestors: &'static [(u32, u64)] = &[],
    limit: u64 = u64::MAX,
    answers: BTreeMap<MemberName, Result<Member, fmt::Error>>,
}

impl Failover {
    fn new<const N: usize>(last: LastPosition, members: [(&str, Member); N]) -> Result<Self, InvalidMemberName> {
        Ok(Self { last, answers: named(members.map(|(name, member)| (name, Ok(member))))?, .. })
    }

    fn beside(other: Member) -> Result<Self, InvalidMemberName> { Self::new(observed(1, 200), [("whole", standby(at(1, 200), &[])), ("other", other)]) }

    async fn hold(self) -> Result<Result<(MemberName, Loss), ElectionError>, PostgresError> {
        let Self { last, quorum, ancestors, limit, answers } = self;
        let (fence, ancestors) = (Stopped("main".parse().map_err(io::Error::other)?), forks(ancestors));
        let former = Former { last, quorum: quorum.as_ref(), ancestors: &ancestors };
        match Election::hold(&fence, former, limit, Duration::ZERO, async || answers.clone()).await {
            Err(PostgresError::Election(refusal)) => Ok(Err(refusal)),
            held => held.map(|election| Ok((election.member().clone(), election.loss()))),
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [MEMBERS]

const fn at(timeline: u32, lsn: u64) -> Position { Position { system: SYSTEM, timeline, lsn: Lsn(lsn) } }

pub(super) fn names<const N: usize>(names: [&str; N]) -> Result<[MemberName; N], InvalidMemberName> { names.try_map(str::parse) }

fn named<T, const N: usize>(entries: [(&str, T); N]) -> Result<BTreeMap<MemberName, T>, InvalidMemberName> { entries.into_iter().map(|(name, entry)| Ok((name.parse()?, entry))).collect() }

fn numbered(count: usize) -> Result<Vec<MemberName>, InvalidMemberName> { (0..count).map(|index| format!("server_{index}").parse()).collect() }

fn forks(positions: &[(u32, u64)]) -> BTreeMap<u32, Lsn> { positions.iter().map(|&(timeline, lsn)| (timeline, Lsn(lsn))).collect() }

fn standby(position: Position, ancestors: &[(u32, u64)]) -> Member {
    let role = Role::Standby(Standby { received: Some(position.lsn), replayed: position.lsn, awaits_wal: true, .. });
    Member { time: Timestamp::UNIX_EPOCH, position, ancestors: forks(ancestors), role, .. }
}

fn writer(position: Position, ancestors: &[(u32, u64)]) -> Member { Member { role: Role::Writer { slots: BTreeMap::new(), archived: None, oldest: Lsn(0) }, ..standby(position, ancestors) } }

fn changed(member: Member, change: impl FnOnce(&Standby) -> Standby) -> Member {
    match member.role {
        Role::Standby(standby) => Member { role: Role::Standby(change(&standby)), ..member },
        Role::Writer { .. } => member,
    }
}

const fn reading(standby: &Standby) -> Standby { Standby { received: None, awaits_wal: false, ..*standby } }

const fn receiving(standby: &Standby) -> Standby { Standby { receiver: Some(WalReceiverStatus::Streaming), ..*standby } }

fn directory(position: Position, ancestors: &[(u32, u64)], mode: Mode, is_running: bool) -> DataDirectory { DataDirectory { position, ancestors: forks(ancestors), mode, is_running } }

// --- [ELECTIONS]

const fn observed(timeline: u32, lsn: u64) -> LastPosition { LastPosition::observed(at(timeline, lsn), Timestamp::UNIX_EPOCH) }

fn ended(state: &str, timeline: u32, lsn: u64) -> Result<LastPosition, PostgresError> {
    let control = format!("Database system identifier: {SYSTEM}\nDatabase cluster state: {state}\nLatest checkpoint location: {}\nLatest checkpoint's TimeLineID: {timeline}\n", Lsn(lsn));
    LastPosition::of_shutdown(&control)
}

fn stopped(timeline: u32, lsn: u64) -> Result<LastPosition, PostgresError> { ended("shut down", timeline, lsn) }

const fn at_least(bytes: u64, until: Position) -> Loss { Loss::AtLeast { bytes, until, at: Timestamp::UNIX_EPOCH } }

fn quorum(timeline: u32, voters: &[MemberName], synchronous: usize) -> Result<Quorum, PostgresError> {
    Policy::new(voters.iter().cloned().collect(), synchronous).map(|policy| Quorum::new(timeline, policy))
}

fn one_of_two(timeline: u32) -> Result<Option<Quorum>, Box<dyn Error>> { Ok(Some(quorum(timeline, &names(["near", "far"])?, 1)?)) }

// --- [ROUTES]

pub(super) const fn timeline(id: u32) -> Timeline { Timeline { system: SYSTEM, id } }

pub(super) const fn instant(count: u64) -> BootTime { BootTime(Duration::from_secs(count)) }

pub(super) fn readings(answers: &[(&MemberName, u32, u64, Activity)], asked: u64) -> BTreeMap<MemberName, Reading> {
    let reading =
        |&(name, timeline, lsn, activity): &(&MemberName, u32, u64, Activity)| (name.clone(), Reading { asked: instant(asked), name: Some(name.clone()), position: at(timeline, lsn), activity });
    answers.iter().map(reading).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HISTORIES]

#[property_test]
fn whatever_fails_the_last_writer_goes_on_alone_and_every_other_one_knows_which_of_its_commits_are_lost(
    #[strategy = (2..=4_usize).prop_flat_map(|count| {
        let event = select(vec![Event::Turn, Event::Turn, Event::Turn, Event::PowerCut, Event::Commit, Event::Commit, Event::Election]);
        (Just(count), vec((event, 0..count), 0..150))
    })]
    (count, events): (usize, Vec<(Event, usize)>),
) {
    let modes = iter::chain([Mode::Writing], iter::repeat(Mode::Following));
    let servers = iter::zip(numbered(count)?, modes).map(|(name, mode)| Server { name, data: directory(at(1, 0), &[], mode, true), commits: Vec::new() });
    let (mut servers, mut last) = (servers.collect::<Vec<_>>(), 0);
    let rounds = (0..4 * count).map(|turn| (Event::Turn, turn % count));
    for (number, (event, index)) in events.into_iter().chain(rounds).enumerate() {
        match event {
            Event::Turn => servers[index] = servers[index].turned(&servers).map_err(TestCaseError::fail)?,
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
    for server in servers.iter().filter(|server| server.name != writer.name) {
        let is_whole = server.commits == writer.commits && server.data.position == writer.data.position;
        prop_assert_eq!(server.data.mode, if is_whole { Mode::Following } else { Mode::Diverged }, "{:?} beside {:?}", server, writer);
        if let Verdict::Diverged { fork, .. } = server.judged(&servers, true) {
            let shared = iter::zip(&server.commits, &writer.commits).take_while(|(own, other)| own == other).count();
            let lost = server.commits[shared..].iter().map(|&(timeline, _)| timeline).dedup_with_count().map(|(count, timeline)| (timeline, count as u64)).collect::<Vec<_>>();
            let found = fork.map(|fork| (fork.lsn, server.data.since(fork).map(|(timeline, span)| (timeline, span.end.bytes_since(span.start))).collect::<Vec<_>>()));
            prop_assert_eq!(found, Some((Lsn(shared as u64), lost)), "fork and commits after it by timeline, {:?} beside {:?}", server, writer);
        }
    }
}

// --- [VERDICTS]

#[rstest]
#[case::standby_that_was_asked_after_it(120, Mode::Writing, standby(at(2, 130), &[(1, 50)]), Verdict::Writing)]
#[case::former_writer_that_answers_again(120, Mode::Writing, writer(at(1, 90), &[]), Verdict::Writing)]
#[case::second_writer_of_its_timeline(120, Mode::Writing, writer(at(2, 130), &[(1, 50)]), Verdict::Diverged { ahead: "other".parse()?, fork: Some(at(1, 50)) })]
#[case::disk_of_an_earlier_day(60, Mode::Waiting, standby(at(2, 100), &[(1, 50)]), Verdict::Behind { ahead: "other".parse()? })]
#[case::record_cut_in_half_by_a_power_cut(100, Mode::Waiting, changed(standby(at(2, 108), &[(1, 50)]), |standby| Standby { replayed: Lsn(100), ..*standby }), Verdict::Writing)]
fn a_last_writer_stops_for_another_one_alone(#[case] lsn: u64, #[case] mode: Mode, #[case] other: Member, #[case] expected: Verdict) -> Result<(), InvalidMemberName> {
    let own = directory(at(2, lsn), &[(1, 50)], mode, mode == Mode::Writing);
    assert_eq!(own.judge(&named([("other", Ok::<_, &str>(other))])?), expected);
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
    let objections = named([
        ("absent", Objection::Silent("no answer".to_owned())),
        ("elected", Objection::Held),
        ("foreign", Objection::Foreign(elsewhere.system)),
        ("obsolete", Objection::Writing),
        ("slow", Objection::Replaying),
    ])?;
    assert_eq!(own.judge(&named(answers)?), Verdict::Undecided { mode: Mode::Waiting, objections });
    Ok(())
}

// --- [NAMES]

#[rstest]
#[case::nobody_else("db-1", "db_2", Some("db_1"))]
#[case::beside_that_name("db-1", "db_1", Some("db_1_2"))]
#[case::beside_a_name_as_long_as_a_slot_can_have(
    "a23456789012345678901234567890123456789012345678901234567890123",
    "a23456789012345678901234567890123456789012345678901234567890123",
    Some("a234567890123456789012345678901234567890123456789012345678901_2")
)]
#[case::slot_that_keeps_wal_for_the_archive("unarchived-wal", "db_1", None)]
fn a_member_takes_the_name_of_its_machine_unless_another_or_a_slot_has_it(#[case] machine: &str, #[case] other: &str, #[case] expected: Option<&str>) {
    let name = MemberName::unused(machine, |name| name.to_string() == other).ok().map(|name| name.to_string());
    assert_eq!(name.as_deref(), expected, "beside {other}");
}

// --- [QUORUMS]

#[property_test]
fn a_quorum_never_relies_on_a_voter_that_was_taken_out(#[strategy = vec(any::<[bool; 2]>(), 1..=5)] voters: Vec<[bool; 2]>) {
    let names = numbered(voters.len())?;
    let quorum = quorum(1, &names, voters.iter().filter(|[has_flushed, _]| *has_flushed).count())?.without(&names[0]);
    let others = names.iter().zip(&voters).skip(1);
    let knows_every_commit = quorum.knows_every_commit(|voter| others.clone().any(|(name, [_, answers])| name == voter && *answers));
    let has_the_commit = others.clone().any(|(_, [has_flushed, answers])| *has_flushed && *answers);
    prop_assert!(!knows_every_commit || has_the_commit, "{quorum:?} without the commit of {voters:?}");
}

#[test]
fn a_voter_is_made_again_only_once_the_recorded_quorum_does_without_it() -> Result<(), Box<dyn Error>> {
    let voters @ [one, _] = &names(["one", "two"])?;
    let recorded = quorum(2, voters, 1)?;
    assert_matches!(Nonvoter::new(one.clone(), Some(&recorded)), Err(PostgresError::Refused { .. }), "while it can be the only one with a commit");
    assert_matches!([Nonvoter::new(one.clone(), Some(&recorded.without(one))), Nonvoter::new(one.clone(), None)], [Ok(_), Ok(_)], "once that is recorded, and where commits wait for nobody");
    assert_matches!(Policy::new(voters.clone().into(), 3), Err(PostgresError::Refused { .. }), "two standbys cannot flush a commit three times");
    Ok(())
}

// --- [ELECTIONS]

#[property_test]
fn an_election_never_hides_a_lost_commit(
    #[strategy = vec((0..50_u64, weighted(0.8, any::<bool>())), 1..=5)] standbys: Vec<(u64, Option<bool>)>,
    #[strategy = 0..=5_usize] synchronous: usize,
    #[strategy = 0..20_u64] ahead: u64,
    #[strategy = weighted(0.5, 0..50_u64)] unseen: Option<u64>,
) {
    let (voters, synchronous) = (numbered(standbys.len())?, synchronous.min(standbys.len()));
    let settled = voters.iter().zip(&standbys).filter(|(_, (_, has_read_all))| *has_read_all == Some(true)).map(|(name, &(lsn, _))| (name, lsn)).collect::<BTreeMap<_, _>>();
    let answers = voters.iter().zip(&standbys).map(|(name, &(lsn, has_read_all))| {
        let answer = has_read_all.map(|has_read_all| if has_read_all { standby(at(1, lsn), &[]) } else { changed(standby(at(1, lsn / 2), &[]), reading) });
        (name.clone(), answer.ok_or(fmt::Error))
    });
    let flushed = standbys.iter().map(|&(lsn, _)| lsn).sorted_unstable().rev().collect::<Vec<_>>();
    let written = flushed[0] + ahead;
    let durable = synchronous.checked_sub(1).map_or(written, |last| flushed[last]);
    let is_known = unseen.is_none() || synchronous > 0 && voters.iter().combinations(synchronous).all(|flushed| flushed.iter().any(|name| settled.contains_key(*name)));

    let last = unseen.map_or_else(|| stopped(1, written), |unseen| Ok(observed(1, written.saturating_sub(unseen))))?;
    let failover = Failover { last, quorum: Some(quorum(1, &voters, synchronous)?), answers: answers.collect(), .. };
    let Ok((member, loss)) = Builder::new_current_thread().enable_time().build()?.block_on(failover.hold())? else {
        prop_assert!(settled.is_empty(), "nobody was elected although {settled:?} had read all they hold");
        return Ok(());
    };
    let held = settled.get(&member).copied();
    prop_assert_eq!(held, settled.values().copied().max(), "the member with the most WAL");
    match loss {
        Loss::Nothing => prop_assert!(held >= Some(durable), "{held:?} lacks a commit acknowledged at {durable}"),
        Loss::Exactly { bytes, until } => prop_assert!(is_known && until.lsn.0 >= durable && held == until.lsn.0.checked_sub(bytes), "{bytes} bytes until {until}"),
        Loss::AtLeast { .. } => prop_assert!(!is_known, "the loss is known"),
    }
}

#[rstest]
#[case::voter_was_made_again_from_an_older_backup(
    Failover { quorum: one_of_two(2)?, ..Failover::new(observed(2, 200), [("near", standby(at(2, 150), &[(1, 100)])), ("far", standby(at(1, 90), &[]))])? },
    Ok(("near".parse()?, at_least(50, at(2, 200))))
)]
#[case::voter_lost_the_end_of_the_timeline_when_it_was_rewound(
    Failover { quorum: one_of_two(1)?, ..Failover::new(observed(1, 200), [("near", writer(at(2, 500), &[(1, 180)])), ("far", standby(at(2, 500), &[(1, 180)]))])? },
    Ok(("near".parse()?, at_least(20, at(1, 200))))
)]
#[case::promoted_member_lost_no_more_than_allowed(
    Failover { limit: 20, ..Failover::new(stopped(1, 120)?, [("promoted", writer(at(2, 500), &[(1, 100)])), ("ahead", changed(standby(at(1, 110), &[]), receiving))])? },
    Ok(("promoted".parse()?, Loss::Exactly { bytes: 20, until: at(1, 120) }))
)]
#[case::writer_may_have_gone_on_and_no_loss_is_allowed(
    Failover { limit: 0, ..Failover::new(observed(1, 100), [("only", standby(at(1, 100), &[]))])? },
    Err((false, ElectionError::NoCandidate(named([("only", Objection::Loss(at_least(0, at(1, 100))))])?)))
)]
#[case::two_members_were_promoted(
    Failover::new(observed(1, 200), [("near", writer(at(2, 210), &[(1, 190)])), ("far", writer(at(2, 220), &[(1, 200)]))])?,
    Err((false, ElectionError::Writing(names(["near", "far"])?.into())))
)]
#[case::promotion_broke_off_before_its_new_timeline(Failover::beside(writer(at(1, 200), &[]))?, Err((false, ElectionError::Writing(names(["other"])?.into()))))]
#[case::standby_follows_a_writer_that_did_not_answer(Failover::beside(standby(at(2, 190), &[(1, 180)]))?, Err((true, ElectionError::Superseded { ended: 1, began: at(2, 180) })))]
#[case::standby_heard_of_that_writer(
    Failover::beside(Member { successors: forks(&[(2, 180)]), ..standby(at(1, 200), &[]) })?,
    Err((true, ElectionError::Superseded { ended: 1, began: at(2, 180) }))
)]
#[case::promoted_member_followed_that_writer(Failover::beside(writer(at(3, 210), &[(1, 180), (2, 195)]))?, Err((true, ElectionError::Superseded { ended: 1, began: at(2, 180) })))]
#[case::last_writer_starts_again_and_holds_a_standby(
    Failover::beside(Member { is_held: true, ..standby(at(1, 200), &[]) })?,
    Err((true, ElectionError::Held(names(["other"])?.into())))
)]
#[tokio::test]
async fn who_takes_over_and_what_is_lost_follows_from_the_answers(#[case] failover: Failover, #[case] expected: Result<(MemberName, Loss), (bool, ElectionError)>) -> Result<(), Box<dyn Error>> {
    let outcome = failover.hold().await?.map_err(|refusal| (refusal.is_transient(), refusal));
    assert_eq!(outcome, expected, "member and loss, or whether it can pass that nobody takes over, and why");
    Ok(())
}

#[tokio::test]
async fn a_member_that_cannot_take_over_is_named_with_its_reason_and_whether_that_can_pass() -> Result<(), Box<dyn Error>> {
    let lost = |bytes| Objection::Loss(Loss::Exactly { bytes, until: at(4, 100) });
    let members = [
        ("behind_a_fork_it_heard_of", Ok(Member { successors: forks(&[(4, 45)]), ..standby(at(1, 40), &[]) }), lost(60), false),
        ("at_the_recorded_fork", Ok(standby(at(3, 50), &[])), lost(50), false),
        ("past_the_recorded_fork", Ok(standby(at(3, 51), &[])), Objection::Timeline(3), false),
        ("on_a_timeline_nobody_places", Ok(standby(at(2, 40), &[])), Objection::Timeline(2), false),
        ("in_another_cluster", Ok(standby(Position { system: 1, ..at(4, 100) }, &[])), Objection::Foreign(1), false),
        ("writing_on_a_former_timeline", Ok(writer(at(3, 40), &[])), Objection::Writing, false),
        ("paused", Ok(changed(standby(at(4, 100), &[]), |standby| Standby { is_paused: true, ..*standby })), Objection::Paused, true),
        ("replaying", Ok(changed(standby(at(4, 100), &[]), reading)), Objection::Replaying, true),
        ("silent", Err(fmt::Error), Objection::Silent(fmt::Error.to_string()), true),
    ];
    let fenced = named([("main", Ok(standby(at(4, 100), &[])))])?;
    let answers = named(members.each_ref().map(|(name, answer, ..)| (*name, answer.clone())))?.into_iter().chain(fenced).collect();
    let quorum = Some(quorum(1, &names(["unasked"])?, 1)?);
    let Err(ElectionError::NoCandidate(reasons)) = Failover { last: stopped(4, 100)?, quorum, ancestors: &[(3, 50)], limit: 49, answers }.hold().await? else {
        return Err("somebody took over".into());
    };
    let expected = named(members.map(|(name, _, reason, can_pass)| (name, (can_pass, reason))))?.into_iter().chain(named([("unasked", (true, Objection::Unasked))])?);
    let reasons = reasons.into_iter().map(|(name, reason)| (name, (reason.is_transient(), reason)));
    assert_eq!(reasons.collect::<BTreeMap<_, _>>(), expected.collect(), "beside the fenced writer, which answers too");
    Ok(())
}

#[rstest]
#[case::still_receiving(receiving, "moving")]
#[case::just_started(reading, "moving")]
#[case::receiver_began_again_at_its_segment(|standby: &Standby| Standby { received: Some(Lsn(32)), awaits_wal: false, ..*standby }, "moving")]
#[case::started_and_read_all_it_holds(|standby: &Standby| Standby { received: None, ..*standby }, "settled")]
#[case::replay_behind_a_slow_query(|standby: &Standby| Standby { replayed: Lsn(10), awaits_wal: false, ..*standby }, "settled")]
#[case::receiver_without_a_writer(|standby: &Standby| Standby { receiver: Some(WalReceiverStatus::Connecting), ..*standby }, "settled")]
#[tokio::test]
async fn an_election_waits_while_a_position_can_still_move(#[case] change: fn(&Standby) -> Standby, #[case] elected: &str) -> Result<(), Box<dyn Error>> {
    let ([settled, moving], none) = (names(["settled", "moving"])?, BTreeMap::new());
    let mut answers = iter::once(changed(standby(at(1, 60), &[]), change)).chain(iter::repeat(standby(at(1, 100), &[])));
    let ask = async || BTreeMap::from([(settled.clone(), Ok(standby(at(1, 80), &[]))), (moving.clone(), answers.next().ok_or(fmt::Error))]);
    let former = Former { last: stopped(1, 100)?, quorum: None, ancestors: &none };
    let election = Election::hold(&Stopped("main".parse()?), former, u64::MAX, Duration::from_mins(1), ask).await?;
    assert_eq!(election.member().to_string(), elected, "a member that ends at 100 beside one that ends at 80, as the first answer says 60");
    Ok(())
}

#[test]
fn the_latest_position_is_that_of_the_latest_timeline_and_a_final_one_ends_it() -> Result<(), PostgresError> {
    let last = stopped(2, 90)?;
    assert_eq!(LastPosition::latest([observed(1, 900), observed(2, 80), last]), Some(last));
    assert_eq!(LastPosition::latest([last, observed(3, 10)]), Some(observed(3, 10)), "a member was promoted since");
    assert_matches!(ended("shut down in recovery", 2, 90), Err(PostgresError::Refused { .. }), "where a standby stopped, its writer can have gone on");
    Ok(())
}

// --- [ROUTES]

#[test]
fn a_server_that_is_not_the_member_it_was_asked_for_gets_no_route() -> Result<(), Box<dyn Error>> {
    let [one, two] = &names(["one", "two"])?;
    let answer = Reading { asked: instant(0), name: Some(one.clone()), position: at(2, 90), activity: Activity::Writing };
    let foreign = Reading { name: None, position: Position { system: 1, ..at(5, 90) }, ..answer };
    for (other, reason) in [(answer.clone(), "the address of `two` leads to `one`"), (foreign, "a server of another cluster has the address of `two`")] {
        let routing = Routing::new(timeline(2), Duration::from_mins(1)).observe([(one.clone(), answer.clone()), (two.clone(), other)].into());
        assert_eq!((routing.writers(), routing.timeline()), (vec![(one, Activity::Writing)], timeline(2)), "{reason}");
    }
    Ok(())
}

#[test]
fn a_standby_is_as_old_as_the_time_since_the_writer_passed_it() -> Result<(), Box<dyn Error>> {
    use Activity::{Following, Writing};

    let [main, near, far] = &names(["main", "near", "far"])?;
    let round =
        |routing: Routing, asked: u64, [written, first, last]: [u64; 3]| routing.observe(readings(&[(main, 1, written, Writing), (near, 1, first, Following), (far, 1, last, Following)], asked));
    let ages = |routing: &Routing, now| [near, far].map(|name| routing.age(name, instant(now)).map(|age| age.as_secs()));
    let nearest = |routing: &Routing, now, limit| routing.reader(Duration::from_secs(limit), instant(now), |name| name != near).cloned();

    let idle = (0..=50).fold(Routing::new(timeline(1), Duration::from_secs(10)), |routing, asked| round(routing, asked, [100, 100, 99]));
    assert_eq!(ages(&idle, 50), [Some(0), None], "one has all of an idle writer, and one lacks its last record for longer than anybody accepts");
    let busy = round(round(idle, 51, [200, 100, 200]), 52, [300, 150, 300]);
    assert_eq!(ages(&busy, 52), [Some(2), Some(0)], "the writer went past 150 after second 50");
    assert_eq!([nearest(&busy, 52, 2), nearest(&busy, 52, 1)], [Some(near.clone()), Some(far.clone())], "the near standby while it is young enough");

    let late = readings(&[(main, 1, 300, Writing)], 53).into_iter().chain(readings(&[(near, 1, 300, Following)], 56)).collect();
    assert_eq!(ages(&busy.clone().observe(late), 57), [Some(4), None], "the writer took 3 seconds to answer, so its position is from second 53 at the earliest");
    let silent = busy.observe(readings(&[(near, 1, 300, Following), (far, 1, 300, Following)], 60));
    assert_eq!([nearest(&silent, 60, 8), nearest(&silent, 60, 7)], [Some(near.clone()), None], "nobody has heard the writer for 8 seconds");
    let promoted = silent.observe(readings(&[(far, 2, 310, Writing), (near, 1, 310, Following)], 61));
    assert_eq!(ages(&promoted, 61), [None; 2], "a standby that has yet to follow the new writer, and that writer");
    Ok(())
}

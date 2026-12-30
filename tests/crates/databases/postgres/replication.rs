use core::{cell::Cell, error::Error, time::Duration};
use std::collections::BTreeMap;
use std::io;

use itertools::Itertools;
use jiff::Timestamp;
use proptest::collection::vec;
use proptest::sample::select;
use proptest::{prelude::any, prelude::prop_assert, prelude::prop_assert_eq, property_test};
use rstest::rstest;
use serde::Deserialize;
use serde_json::json;
use tokio::runtime::Builder;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{Reception, Turn};
use zirbana_postgres::replication::{
    Activity, BootTime, Election, ElectionError, Fence, Former, Ineligible, InvalidMemberName, InvalidPosition, LastPosition, Loss, Lsn, Member, MemberName, Mode, Nonvoter, Policy, Position, Quorum,
    Reading, Role, Routing, ShutdownCheckpoint, Standby, StillVoting, Verdict, Writer,
};
use zirbana_postgres::statistics::WalReceiverStatus;

// --- [VALUES] --------------------------------------------------------------------------

const SYSTEM: u64 = 7_431_804_457_120_934_401;

const UNKNOWN: &BTreeMap<u32, Lsn> = &BTreeMap::new();

const UNLIMITED: &BTreeMap<String, u64> = &BTreeMap::new();

// --- [TYPES] ---------------------------------------------------------------------------

struct Stopped<'case>(&'case MemberName);

impl Fence for Stopped<'_> {
    fn member(&self) -> &MemberName { self.0 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Settled,
    Reading,
    Silence,
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) const fn at(timeline: u32, lsn: u64) -> Position { Position { system: SYSTEM, timeline, lsn: Lsn(lsn) } }

pub(super) fn names<const N: usize>(names: [&str; N]) -> Result<[MemberName; N], Box<dyn Error>> {
    let parsed = names.into_iter().map(str::parse).collect::<Result<Vec<_>, _>>()?;
    Ok(parsed.try_into().map_err(|parsed: Vec<MemberName>| format!("{parsed:?} of {names:?}"))?)
}

pub(super) fn standby(position: Position, ancestors: &[(u32, u64)]) -> Member {
    let role = Standby { receiver: None, received: Some(position.lsn), replayed: position.lsn, awaits_wal: true, is_paused: false, writer: None };
    let limits = [("max_connections".to_owned(), 100)].into();
    Member { time: Timestamp::UNIX_EPOCH, name: None, position, ancestors: forks(ancestors), successors: BTreeMap::new(), limits, is_held: false, role: Role::Standby(role) }
}

pub(super) fn writer(position: Position, ancestors: &[(u32, u64)]) -> Member { Member { role: Role::Writer { slots: BTreeMap::new() }, ..standby(position, ancestors) } }

fn forks(positions: &[(u32, u64)]) -> BTreeMap<u32, Lsn> { positions.iter().map(|&(timeline, lsn)| (timeline, Lsn(lsn))).collect() }

fn knowing(member: Member, successors: &[(u32, u64)]) -> Member { Member { successors: forks(successors), ..member } }

fn changed(member: Member, change: impl FnOnce(Standby) -> Standby) -> Member {
    match member.role {
        Role::Standby(standby) => Member { role: Role::Standby(change(standby)), ..member },
        Role::Writer { .. } => member,
    }
}

const fn observed(timeline: u32, lsn: u64) -> LastPosition { LastPosition::Observed { position: at(timeline, lsn), at: Timestamp::UNIX_EPOCH } }

fn stopped(timeline: u32, lsn: u64) -> Result<LastPosition, PostgresError> {
    let control = format!("Database system identifier: {SYSTEM}\nDatabase cluster state: shut down\nLatest checkpoint location: {}\nLatest checkpoint's TimeLineID: {timeline}\n", Lsn(lsn));
    ShutdownCheckpoint::read(&control).map(LastPosition::Final)
}

const fn former(last: LastPosition, quorum: Option<&Quorum>) -> Former<'_> { Former { last, quorum, ancestors: UNKNOWN, limits: UNLIMITED } }

async fn elected(former: Former<'_>, members: &[(&MemberName, Member)], limit: u64) -> Result<Result<Election, ElectionError>, PostgresError> {
    let main = "main".parse::<MemberName>().map_err(io::Error::other)?;
    let ask = async || members.iter().map(|(name, member)| ((*name).clone(), Ok::<_, io::Error>(member.clone()))).collect::<BTreeMap<_, _>>();
    match Election::hold(&Stopped(&main), former, limit, Duration::ZERO, ask).await {
        Err(PostgresError::Election(refusal)) => Ok(Err(refusal)),
        held => held.map(Ok),
    }
}

fn quorum(timeline: u32, voters: &[MemberName], synchronous: usize) -> Result<Quorum, serde_json::Error> {
    Quorum::deserialize(json!({ "timeline": timeline, "voters": voters, "synchronous": synchronous }))
}

pub(super) fn readings(answers: &[(&MemberName, u32, u64, Activity)], asked: u64) -> BTreeMap<MemberName, Reading> {
    let reading =
        |&(name, timeline, lsn, activity): &(&MemberName, u32, u64, Activity)| (name.clone(), Reading { asked: instant(asked), name: Some(name.clone()), position: at(timeline, lsn), activity });
    answers.iter().map(reading).collect()
}

pub(super) const fn instant(count: u64) -> BootTime { BootTime(Duration::from_secs(count)) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [POSITIONS]

#[rstest]
#[case::start("0/0", 0, "0/00000000")]
#[case::from_the_manual("16/B374D848", 0x16_B374_D848, "16/B374D848")]
#[case::without_leading_zeros("0/5012a40", 0x0501_2A40, "0/05012A40")]
#[case::end("ffffffff/FFFFFFFF", u64::MAX, "FFFFFFFF/FFFFFFFF")]
fn an_lsn_is_read_and_written_as_postgresql_does(#[case] text: &str, #[case] number: u64, #[case] written: &str) -> Result<(), InvalidPosition> {
    let lsn = text.parse::<Lsn>()?;
    assert_eq!((lsn, lsn.to_string().as_str()), (Lsn(number), written), "`{text}`");
    Ok(())
}

#[rstest]
#[case::lsn_alone("0/5012A40")]
#[case::no_lsn("7431804457120934401-2")]
#[case::no_timeline("7431804457120934401--0/5012A40")]
#[case::negative_system("-7431804457120934401-2-0/5012A40")]
#[case::number_for_an_lsn("7431804457120934401-2-5012A40")]
#[case::signed_half("7431804457120934401-2-+0/5012A40")]
#[case::half_past_32_bits("7431804457120934401-2-0/105012A40")]
#[case::statement_behind_it("7431804457120934401-2-0/5012A40'; DROP TABLE orders")]
fn text_that_is_no_position_is_refused(#[case] text: &str) {
    assert!(text.parse::<Position>().is_err(), "`{text}` was read as a position");
}

#[property_test]
fn a_position_survives_a_cookie(system: u64, timeline: u32, lsn: u64) {
    let position = Position { system, timeline, lsn: Lsn(lsn) };
    prop_assert_eq!(position.to_string().parse(), Ok(position));
}

// --- [QUORUMS]

#[rstest]
#[case::wildcard("*")]
#[case::hyphen("db-1")]
#[case::uppercase("Db1")]
#[case::empty("")]
#[case::past_63_bytes("a234567890123456789012345678901234567890123456789012345678901234")]
#[case::reserved_slot("pg_conflict_detection")]
fn a_name_no_slot_can_have_names_no_member(#[case] name: &str) {
    assert!(name.parse::<MemberName>().is_err(), "`{name}` was taken as a name");
}

#[test]
fn the_setting_lists_every_voter_in_quotes() -> Result<(), Box<dyn Error>> {
    let voters = names(["first", "any", "2nd"])?;
    let written = |synchronous| Policy::new(voters.clone().into(), synchronous).map(|policy| policy.synchronous_standby_names());
    assert_eq!([written(0)?, written(2)?], ["", r#"ANY 2 ("2nd", "any", "first")"#], "names that are keywords or start with a digit");
    assert!(written(4).is_err(), "3 standbys cannot flush a commit 4 times");
    Ok(())
}

#[property_test]
fn a_quorum_never_relies_on_a_voter_that_was_taken_out(#[strategy = vec(any::<[bool; 2]>(), 1..=5)] voters: Vec<[bool; 2]>) {
    let voters = voters.into_iter().enumerate().map(|(index, [has_flushed, answers])| Ok((format!("standby_{index}").parse::<MemberName>()?, has_flushed, answers)));
    let voters = voters.collect::<Result<Vec<_>, InvalidMemberName>>()?;
    let names = voters.iter().map(|(name, ..)| name.clone()).collect::<Vec<_>>();
    let Some(((replaced, ..), others)) = voters.split_first() else { return Ok(()) };
    let quorum = quorum(1, &names, voters.iter().filter(|(_, has_flushed, _)| *has_flushed).count())?.without(replaced);
    let knows_every_commit = quorum.knows_every_commit(|name| others.iter().any(|(other, _, answers)| other == name && *answers));
    let has_the_commit = others.iter().any(|(_, has_flushed, answers)| *has_flushed && *answers);
    prop_assert!(!knows_every_commit || has_the_commit, "{quorum:?} without the commit of {voters:?}");
}

#[test]
fn a_voter_is_made_again_only_once_the_recorded_quorum_does_without_it() -> Result<(), Box<dyn Error>> {
    let [one, two] = &names(["one", "two"])?;
    let recorded = quorum(2, &[one.clone(), two.clone()], 1)?;
    let refusal = Nonvoter::new(one, Some(&recorded)).err();
    assert_eq!(refusal, Some(StillVoting { member: one.clone(), timeline: 2 }));
    let without = recorded.without(one);
    let allowed = [Some(&without), None].map(|recorded| Nonvoter::new(one, recorded).map(|nonvoter| nonvoter.member().clone()));
    assert_eq!(allowed, [Ok(one.clone()), Ok(one.clone())], "after {without:?} was recorded, and where commits wait for nobody");
    Ok(())
}

// --- [MEMBERS]

#[rstest]
#[case::nobody_else("db-1", &[], "db_1")]
#[case::beside_one_of_that_name("db-1", &["db_1"], "db_1_2")]
#[case::beside_two_of_that_name("db-1", &["db_1", "db_1_2"], "db_1_3")]
#[case::beside_others("db-1", &["db_2"], "db_1")]
fn a_member_takes_the_name_of_its_machine_unless_another_has_it(#[case] machine: &str, #[case] taken: &[&str], #[case] want: &str) -> Result<(), InvalidMemberName> {
    let taken = taken.iter().map(|name| name.parse()).collect::<Result<Vec<MemberName>, _>>()?;
    assert_eq!(MemberName::unused(machine, |name| taken.contains(name))?, want.parse::<MemberName>()?, "beside {taken:?}");
    Ok(())
}

#[test]
fn a_numbered_name_stays_within_the_length_of_a_slot() -> Result<(), InvalidMemberName> {
    let longest = "a".repeat(63).parse::<MemberName>()?;
    assert_eq!(MemberName::unused(&longest.to_string(), |name| *name == longest)?, format!("{}_2", "a".repeat(61)).parse::<MemberName>()?);
    Ok(())
}

#[rstest]
#[case::writer(Mode::Writing, None, Some(Mode::Writing), false)]
#[case::writer_that_waits_for_the_others(Mode::Waiting, None, None, false)]
#[case::standby_that_streams(Mode::Following, Some(Reception::Streaming), Some(Mode::Following), false)]
#[case::standby_that_catches_up(Mode::Following, Some(Reception::CatchingUp), None, false)]
#[case::standby_whose_changes_nobody_keeps(Mode::Following, Some(Reception::Outdated), None, true)]
#[case::standby_that_finds_no_writer(Mode::Following, None, None, false)]
fn a_member_has_settled_once_it_writes_or_streams(#[case] mode: Mode, #[case] reception: Option<Reception>, #[case] settled: Option<Mode>, #[case] lacks_data: bool) {
    let turn = Turn::Kept { mode, verdict: Verdict::Latest, reception };
    let reached = [Mode::Writing, Mode::Following].into_iter().find(|expected| turn.is_settled(*expected));
    assert_eq!((reached, turn.lacks_data()), (settled, lacks_data), "{turn}");
}

// --- [ELECTIONS]

#[property_test]
fn an_election_never_hides_a_lost_commit(
    #[strategy = vec((0..50_u64, select(vec![Answer::Settled, Answer::Reading, Answer::Silence])), 1..=5)] standbys: Vec<(u64, Answer)>,
    #[strategy = 0..=5_usize] synchronous: usize,
    #[strategy = 0..20_u64] ahead: u64,
    clean: bool,
) {
    let synchronous = synchronous.min(standbys.len());
    let voters = (0..standbys.len()).map(|index| format!("standby_{index}").parse()).collect::<Result<Vec<MemberName>, _>>()?;
    let settled = voters.iter().zip(&standbys).filter(|(_, (_, answer))| *answer == Answer::Settled).map(|(name, &(lsn, _))| (name, lsn)).collect::<BTreeMap<_, _>>();
    let members = voters.iter().zip(&standbys).filter_map(|(name, &(lsn, answer))| match answer {
        Answer::Settled => Some((name, standby(at(1, lsn), &[]))),
        Answer::Reading => Some((name, changed(standby(at(1, lsn / 2), &[]), |standby| Standby { received: None, awaits_wal: false, ..standby }))),
        Answer::Silence => None,
    });
    let members = members.collect::<Vec<_>>();
    let written = standbys.iter().map(|&(lsn, _)| lsn).max().unwrap_or_default() + ahead;
    let acknowledged = synchronous.checked_sub(1).and_then(|index| standbys.iter().map(|&(lsn, _)| lsn).sorted_unstable().rev().nth(index));
    let is_known = synchronous > 0 && voters.iter().combinations(synchronous).all(|flushed| flushed.iter().any(|name| settled.contains_key(*name)));

    let last = if clean { stopped(1, written)? } else { observed(1, written / 2) };
    let quorum = quorum(1, &voters, synchronous)?;
    let runtime = Builder::new_current_thread().enable_time().build()?;
    let Ok(election) = runtime.block_on(elected(former(last, Some(&quorum)), &members, u64::MAX))? else {
        prop_assert!(settled.is_empty(), "nobody was elected although {settled:?} had read all they hold");
        return Ok(());
    };
    let held = settled.get(election.member()).copied();
    prop_assert_eq!(held, settled.values().copied().max(), "the member with the most WAL");
    let durable = acknowledged.unwrap_or(written);
    match election.loss() {
        Loss::Nothing => prop_assert!(held >= Some(durable), "{held:?} lacks a commit acknowledged at {durable}"),
        Loss::Exactly { bytes, until } => prop_assert!((is_known || clean) && until.lsn.0 >= durable && held.map(|own| until.lsn.bytes_since(Lsn(own))) == Some(bytes), "{bytes} bytes until {until}"),
        Loss::AtLeast { .. } => prop_assert!(!is_known && !clean, "the loss is known"),
    }
}

#[tokio::test]
async fn only_a_voter_on_the_timeline_of_the_writer_tells_what_was_committed_there() -> Result<(), Box<dyn Error>> {
    let [near, far] = &names(["near", "far"])?;
    let votes = async |timeline: u32, members: &[(&MemberName, Member)]| {
        let recorded = quorum(timeline, &[near.clone(), far.clone()], 1)?;
        Ok::<_, Box<dyn Error>>(elected(former(observed(timeline, 200), Some(&recorded)), members, u64::MAX).await??.loss())
    };
    let following = standby(at(2, 150), &[(1, 100)]);
    let unknown = Loss::AtLeast { bytes: 50, until: at(2, 200), at: Timestamp::UNIX_EPOCH };
    assert_eq!(votes(2, &[(near, following.clone()), (far, following.clone())]).await?, Loss::Nothing);
    assert_eq!(votes(2, &[(near, following), (far, standby(at(1, 90), &[]))]).await?, unknown, "a voter made again from an older backup");
    let (promoted, rewound) = (writer(at(2, 500), &[(1, 180)]), standby(at(2, 500), &[(1, 180)]));
    let unknown = Loss::AtLeast { bytes: 20, until: at(1, 200), at: Timestamp::UNIX_EPOCH };
    assert_eq!(votes(1, &[(near, promoted), (far, rewound)]).await?, unknown, "a voter that lost the end of timeline 1 when it was rewound");
    Ok(())
}

#[tokio::test]
async fn nobody_is_elected_while_another_member_can_write() -> Result<(), Box<dyn Error>> {
    let [one, two] = &names(["one", "two"])?;
    let full = || standby(at(1, 200), &[]);
    let refusal = async |other: Member| elected(former(observed(1, 200), None), &[(one, full()), (two, other)], u64::MAX).await.map(Result::err);
    let superseded = |timeline, lsn| Some(ElectionError::Superseded { ended: 1, began: at(timeline, lsn) });
    assert_eq!(refusal(writer(at(1, 200), &[])).await?, Some(ElectionError::Writing([two.clone()].into())), "a promotion that broke off before its new timeline");
    assert_eq!(refusal(standby(at(2, 190), &[(1, 180)])).await?, superseded(2, 180), "a standby follows a writer that did not answer");
    assert_eq!(refusal(knowing(full(), &[(2, 180)])).await?, superseded(2, 180), "a standby heard of that writer and holds more than it");
    assert_eq!(refusal(writer(at(3, 210), &[(1, 180), (2, 195)])).await?, superseded(2, 180), "it followed another writer before it was promoted, whose commits nobody counted");
    assert_eq!(refusal(Member { is_held: true, ..full() }).await?, Some(ElectionError::Held([two.clone()].into())), "a last writer that starts again holds a standby");
    let both = elected(former(observed(1, 200), None), &[(one, writer(at(2, 210), &[(1, 190)])), (two, writer(at(2, 220), &[(1, 200)]))], u64::MAX).await?;
    assert_eq!(both.err(), Some(ElectionError::Writing([one.clone(), two.clone()].into())), "two members were promoted");
    Ok(())
}

#[tokio::test]
async fn a_promoted_member_is_taken_up_whoever_holds_more_if_its_loss_is_allowed() -> Result<(), Box<dyn Error>> {
    let [promoted, ahead] = &names(["promoted", "ahead"])?;
    let receiving = changed(standby(at(1, 110), &[]), |standby| Standby { receiver: Some(WalReceiverStatus::Streaming), ..standby });
    let members = [(promoted, writer(at(2, 500), &[(1, 100)])), (ahead, receiving)];
    let elect = async |limit| elected(former(stopped(1, 120)?, None), &members, limit).await;
    let loss = Loss::Exactly { bytes: 20, until: at(1, 120) };
    assert_eq!(elect(20).await?.map(|election| (election.member().clone(), election.loss())), Ok((promoted.clone(), loss)), "bytes of timeline 1 behind its end on timeline 2");
    assert_eq!(elect(19).await?.err(), Some(ElectionError::Promoted { member: promoted.clone(), loss }), "promoted by hand with a greater loss than allowed");
    Ok(())
}

#[rstest]
#[case::before_the_fork(standby(at(1, 150), &[]), &[(1, 150)], Ok(Loss::Exactly { bytes: 50, until: at(2, 200) }))]
#[case::told_by_its_own_history(knowing(standby(at(1, 140), &[]), &[(2, 150)]), &[], Ok(Loss::Exactly { bytes: 60, until: at(2, 200) }))]
#[case::behind_the_fork(standby(at(1, 151), &[]), &[(1, 150)], Err(Ineligible::Timeline(1)))]
#[case::unknown_fork(standby(at(1, 150), &[]), &[], Err(Ineligible::Timeline(1)))]
#[tokio::test]
async fn a_standby_that_has_yet_to_follow_the_lost_writer_can_replace_it(
    #[case] member: Member,
    #[case] ancestors: &[(u32, u64)],
    #[case] expected: Result<Loss, Ineligible>,
) -> Result<(), Box<dyn Error>> {
    let [only] = &names(["only"])?;
    let last = Former { ancestors: &forks(ancestors), ..former(stopped(2, 200)?, None) };
    let elected = elected(last, &[(only, member)], u64::MAX).await?.map(|election| election.loss());
    assert_eq!(elected, expected.map_err(|reason| ElectionError::NoCandidate([(only.clone(), reason)].into())));
    Ok(())
}

#[rstest]
#[case::still_receiving(|standby| Standby { receiver: Some(WalReceiverStatus::Streaming), ..standby }, true)]
#[case::just_started(|standby| Standby { received: None, awaits_wal: false, ..standby }, true)]
#[case::receiver_began_again_at_its_segment(|standby| Standby { received: Some(Lsn(64)), awaits_wal: false, ..standby }, true)]
#[case::started_and_read_all_it_holds(|standby| Standby { received: None, awaits_wal: true, ..standby }, false)]
#[case::replay_behind_a_slow_query(|standby| Standby { replayed: Lsn(10), awaits_wal: false, ..standby }, false)]
#[case::receiver_without_a_writer(|standby| Standby { receiver: Some(WalReceiverStatus::Connecting), ..standby }, false)]
#[tokio::test]
async fn an_election_waits_while_a_position_can_still_move(#[case] change: fn(Standby) -> Standby, #[case] waits: bool) -> Result<(), Box<dyn Error>> {
    let [main, settled, moving] = &names(["main", "settled", "moving"])?;
    let (full, rounds) = (standby(at(1, 100), &[]), Cell::new(0));
    let ask = async || {
        rounds.update(|round| round + 1);
        let member = if rounds.get() == 1 { changed(full.clone(), change) } else { full.clone() };
        BTreeMap::from([(settled.clone(), Ok::<_, io::Error>(standby(at(1, 50), &[]))), (moving.clone(), Ok(member))])
    };
    let election = Election::hold(&Stopped(main), former(stopped(1, 100)?, None), 0, Duration::from_mins(1), ask).await?;
    assert_eq!((election.member(), rounds.get()), (moving, if waits { 2 } else { 1 }));
    Ok(())
}

#[tokio::test]
async fn an_election_that_lacks_the_answer_of_one_voter_can_be_held_again() -> Result<(), Box<dyn Error>> {
    let [main, voters @ ..] = &names(["main", "first", "second"])?;
    let [first, second] = voters;
    let (quorum, rounds) = (quorum(1, voters, 1)?, Cell::new(0));
    let ask = async || {
        rounds.update(|round| round + 1);
        let late = if rounds.get() == 1 { Err(io::Error::other("no answer")) } else { Ok(standby(at(1, 100), &[])) };
        BTreeMap::from([(first.clone(), Ok(standby(at(1, 100), &[]))), (second.clone(), late)])
    };
    let hold = async || Election::hold(&Stopped(main), former(observed(1, 90), Some(&quorum)), 0, Duration::from_mins(1), &ask).await;
    let refused = hold().await;
    assert!(matches!(&refused, Err(PostgresError::Election(refusal)) if refusal.is_transient()), "{refused:?} while a voter is silent");
    let elected = hold().await?;
    assert_eq!((elected.member(), elected.loss()), (first, Loss::Nothing), "once both voters answer");
    Ok(())
}

#[tokio::test]
async fn an_election_of_members_that_lack_too_much_stays_as_it_is() -> Result<(), Box<dyn Error>> {
    let [behind, foreign] = &names(["behind", "foreign"])?;
    let members = [(behind, standby(at(1, 60), &[])), (foreign, standby(Position { system: 1, ..at(1, 100) }, &[]))];
    let refused = elected(former(stopped(1, 100)?, None), &members, 39).await?;
    assert!(refused.as_ref().is_err_and(|refusal| !refusal.is_transient()), "{refused:?} of members that answer the same each time");
    Ok(())
}

#[tokio::test]
async fn an_election_without_a_candidate_names_the_reason_of_each_member() -> Result<(), Box<dyn Error>> {
    let members @ [main, behind, foreign, limited, paused, reading, silent, unasked, writing] = &names(["main", "behind", "foreign", "limited", "paused", "reading", "silent", "unasked", "writing"])?;
    let full = || standby(at(2, 100), &[(1, 50)]);
    let ask = async || {
        let answers = [
            (main, Ok(full())),
            (behind, Ok(standby(at(2, 60), &[(1, 50)]))),
            (foreign, Ok(standby(Position { system: 1, ..at(2, 100) }, &[]))),
            (limited, Ok(Member { limits: [("max_connections".to_owned(), 99)].into(), ..full() })),
            (paused, Ok(changed(full(), |standby| Standby { is_paused: true, ..standby }))),
            (reading, Ok(changed(full(), |standby| Standby { received: None, awaits_wal: false, ..standby }))),
            (silent, Err(io::Error::other("no route"))),
            (writing, Ok(writer(at(1, 90), &[]))),
        ];
        BTreeMap::from(answers.map(|(name, answer)| (name.clone(), answer)))
    };
    let (quorum, limits) = (quorum(2, members, 1)?, [("max_connections".to_owned(), 100)].into());
    let former = Former { limits: &limits, ..former(stopped(2, 100)?, Some(&quorum)) };
    let refusal = Election::hold(&Stopped(main), former, 39, Duration::ZERO, ask).await;
    let reasons = [
        (behind, Ineligible::Loss(Loss::Exactly { bytes: 40, until: at(2, 100) })),
        (foreign, Ineligible::System(1)),
        (limited, Ineligible::Limits(vec!["max_connections".to_owned()])),
        (paused, Ineligible::Paused),
        (reading, Ineligible::Unsettled),
        (silent, Ineligible::Silent("no route".to_owned())),
        (unasked, Ineligible::Unasked),
        (writing, Ineligible::Writing),
    ];
    let expected = ElectionError::NoCandidate(reasons.map(|(name, reason)| (name.clone(), reason)).into());
    assert!(matches!(&refusal, Err(PostgresError::Election(refusal)) if *refusal == expected), "{refusal:?} in place of {expected:?}");
    Ok(())
}

#[rstest]
#[case::no_loss_allowed(0, false)]
#[case::some_loss_allowed(1, true)]
#[tokio::test]
async fn a_silent_writer_is_replaced_only_where_loss_is_allowed(#[case] limit: u64, #[case] is_replaced: bool) -> Result<(), Box<dyn Error>> {
    let [only] = &names(["only"])?;
    let elected = elected(former(observed(1, 100), None), &[(only, standby(at(1, 100), &[]))], limit).await?;
    assert_eq!(elected.is_ok(), is_replaced, "{elected:?} with everything that was seen, and a writer that may have gone on");
    Ok(())
}

// --- [LAST_POSITIONS]

#[rstest]
#[case::running("in production")]
#[case::crashed("in crash recovery")]
#[case::standby("shut down in recovery")]
fn a_server_that_did_not_shut_down_as_the_writer_has_no_final_position(#[case] state: &str) {
    let control = format!("Database system identifier: {SYSTEM}\nDatabase cluster state: {state}\nLatest checkpoint location: 0/3000028\nLatest checkpoint's TimeLineID: 1\n");
    let read = ShutdownCheckpoint::read(&control);
    assert!(matches!(read, Err(PostgresError::Refused { .. })), "{read:?}");
}

#[test]
fn the_latest_position_is_that_of_the_latest_timeline_and_a_final_one_ends_it() -> Result<(), PostgresError> {
    let ended = stopped(2, 90)?;
    assert_eq!(LastPosition::latest([observed(1, 900), observed(2, 80), ended]), Some(ended));
    assert_eq!(LastPosition::latest([ended, observed(3, 10)]), Some(observed(3, 10)), "a member was promoted since");
    Ok(())
}

// --- [ROUTES]

#[test]
fn writes_go_to_one_writer_on_the_highest_timeline_ever_seen() -> Result<(), Box<dyn Error>> {
    use Activity::{Following, Leaving, Writing};

    let [one, two] = &names(["one", "two"])?;
    let fresh = Routing::new(SYSTEM, 2, Duration::from_mins(1));
    let after = |answers: &[(&MemberName, u32, u64, Activity)]| fresh.clone().observe(readings(answers, 0));
    assert_eq!(after(&[(one, 2, 90, Writing), (two, 2, 90, Following)]).writer(), Writer::Serving(one));
    assert_eq!(after(&[(one, 2, 90, Leaving), (two, 2, 90, Following)]).writer(), Writer::Leaving(one), "a switchover goes on");
    assert_eq!(after(&[(one, 1, 900, Writing), (two, 2, 90, Writing)]).writer(), Writer::Serving(two), "a former writer came back with more WAL");
    assert_eq!(after(&[(one, 1, 900, Writing)]).writer(), Writer::Absent, "a former writer after a restart of the router");
    assert_eq!(after(&[(one, 2, 90, Writing), (two, 3, 95, Following)]).writer(), Writer::Absent, "a standby follows a writer this router cannot reach");
    assert_eq!(after(&[(one, 2, 90, Writing), (two, 2, 95, Writing)]).writer(), Writer::Several(vec![one, two]));
    Ok(())
}

#[test]
fn a_server_that_is_not_the_member_it_was_asked_for_gets_no_route() -> Result<(), Box<dyn Error>> {
    let [one, two] = &names(["one", "two"])?;
    let answer = Reading { asked: instant(0), name: Some(one.clone()), position: at(2, 90), activity: Activity::Writing };
    let routing = |other: Reading| Routing::new(SYSTEM, 2, Duration::from_mins(1)).observe([(one.clone(), answer.clone()), (two.clone(), other)].into());
    let same = routing(answer.clone());
    assert_eq!(same.writer(), Writer::Serving(one), "the address of `two` leads to `one`");
    let foreign = routing(Reading { name: None, position: Position { system: 1, ..at(5, 90) }, ..answer.clone() });
    assert_eq!((foreign.writer(), foreign.timeline()), (Writer::Serving(one), 2), "a server of another cluster has the address of `two`");
    Ok(())
}

#[test]
fn a_standby_is_as_old_as_the_time_since_the_writer_passed_it() -> Result<(), Box<dyn Error>> {
    use Activity::{Following, Writing};

    let [main, near, far] = &names(["main", "near", "far"])?;
    let round = |routing: Routing, asked: u64, lsns: [u64; 3]| {
        let [written, first, last] = lsns;
        routing.observe(readings(&[(main, 1, written, Writing), (near, 1, first, Following), (far, 1, last, Following)], asked))
    };
    let distance = |name: &MemberName| name != near;
    let idle = (0..=50).fold(Routing::new(SYSTEM, 1, Duration::from_secs(10)), |routing, asked| round(routing, asked, [100, 100, 99]));
    let ages = [near, far].map(|name| idle.age(name, instant(50)));
    assert_eq!(ages, [Some(Duration::ZERO), None], "a standby that has all of an idle writer, and one that lacks its last record for longer than anybody accepts");

    let busy = round(round(idle, 51, [200, 100, 200]), 52, [300, 150, 300]);
    let ages = [near, far].map(|name| busy.age(name, instant(52)));
    assert_eq!(ages, [Some(Duration::from_secs(2)), Some(Duration::ZERO)], "the writer went past 150 after second 50");
    let readers = [2, 1].map(|limit| busy.reader(Duration::from_secs(limit), instant(52), distance));
    assert_eq!(readers, [Some(near), Some(far)], "the near standby while it is young enough, else the far one");

    let late = readings(&[(main, 1, 300, Writing)], 53).into_iter().chain(readings(&[(near, 1, 300, Following)], 56)).collect();
    assert_eq!(busy.clone().observe(late).age(near, instant(57)), Some(Duration::from_secs(4)), "the writer took 3 seconds to answer, so its position is from second 53 at the earliest");

    let silent = busy.observe(readings(&[(near, 1, 300, Following), (far, 1, 300, Following)], 60));
    let readers = [8, 7].map(|limit| silent.reader(Duration::from_secs(limit), instant(60), distance));
    assert_eq!(readers, [Some(near), None], "nobody has heard the writer for 8 seconds");
    let promoted = silent.observe(readings(&[(far, 2, 310, Writing), (near, 1, 310, Following)], 61));
    assert_eq!(promoted.age(near, instant(61)), None, "a standby that has yet to follow the new writer");
    Ok(())
}

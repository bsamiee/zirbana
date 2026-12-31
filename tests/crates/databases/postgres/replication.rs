use core::{assert_matches, error::Error, fmt, iter, time::Duration};
use std::collections::BTreeMap;
use std::io;

use itertools::Itertools;
use jiff::Timestamp;
use proptest::collection::vec;
use proptest::option::weighted;
use proptest::{prelude::any, prelude::prop_assert, prelude::prop_assert_eq, property_test};
use rstest::rstest;
use tokio::runtime::Builder;
use zirbana_postgres::PostgresError;
use zirbana_postgres::replication::{
    Activity, BootTime, Election, ElectionError, Fence, Former, Ineligible, InvalidMemberName, InvalidPolicy, LastPosition, Loss, Lsn, Member, MemberName, Nonvoter, Policy, Position, Quorum, Reading,
    Role, Routing, Standby, StillVoting, Writer,
};
use zirbana_postgres::statistics::WalReceiverStatus;

// --- [VALUES] --------------------------------------------------------------------------

const SYSTEM: u64 = 7_431_804_457_120_934_401;

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Elected(MemberName, Loss),
    Repeated(ElectionError),
    GivenUp(ElectionError),
}

impl Failover {
    fn new<const N: usize>(last: LastPosition, members: [(&str, Member); N]) -> Result<Self, InvalidMemberName> {
        Ok(Self { last, answers: named(members)?.into_iter().map(|(name, member)| (name, Ok(member))).collect(), .. })
    }

    async fn hold(self) -> Result<Outcome, PostgresError> {
        let Self { last, quorum, ancestors, limit, answers } = self;
        let (fence, ancestors) = (Stopped("main".parse().map_err(io::Error::other)?), forks(ancestors));
        let former = Former { last, quorum: quorum.as_ref(), ancestors: &ancestors };
        match Election::hold(&fence, former, limit, Duration::ZERO, async || answers.clone()).await {
            Ok(election) => Ok(Outcome::Elected(election.member().clone(), election.loss())),
            Err(PostgresError::Election(refusal)) if refusal.is_transient() => Ok(Outcome::Repeated(refusal)),
            Err(PostgresError::Election(refusal)) => Ok(Outcome::GivenUp(refusal)),
            Err(other) => Err(other),
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [MEMBERS]

pub(super) const fn at(timeline: u32, lsn: u64) -> Position { Position { system: SYSTEM, timeline, lsn: Lsn(lsn) } }

pub(super) fn names<const N: usize>(names: [&str; N]) -> Result<[MemberName; N], InvalidMemberName> { names.try_map(str::parse) }

pub(super) fn named<T, const N: usize>(entries: [(&str, T); N]) -> Result<BTreeMap<MemberName, T>, InvalidMemberName> { entries.into_iter().map(|(name, entry)| Ok((name.parse()?, entry))).collect() }

pub(super) fn numbered(count: usize) -> Result<Vec<MemberName>, InvalidMemberName> { (0..count).map(|index| format!("server_{index}").parse()).collect() }

pub(super) fn forks(positions: &[(u32, u64)]) -> BTreeMap<u32, Lsn> { positions.iter().map(|&(timeline, lsn)| (timeline, Lsn(lsn))).collect() }

pub(super) fn standby(position: Position, ancestors: &[(u32, u64)]) -> Member {
    let role = Role::Standby(Standby { received: Some(position.lsn), replayed: position.lsn, awaits_wal: true, .. });
    Member { time: Timestamp::UNIX_EPOCH, position, ancestors: forks(ancestors), role, .. }
}

pub(super) fn writer(position: Position, ancestors: &[(u32, u64)]) -> Member { Member { role: Role::Writer { slots: BTreeMap::new(), archived: None }, ..standby(position, ancestors) } }

pub(super) fn changed(member: Member, change: impl FnOnce(&Standby) -> Standby) -> Member {
    match member.role {
        Role::Standby(standby) => Member { role: Role::Standby(change(&standby)), ..member },
        Role::Writer { .. } => member,
    }
}

const fn reading(standby: &Standby) -> Standby { Standby { received: None, awaits_wal: false, ..*standby } }

const fn receiving(standby: &Standby) -> Standby { Standby { receiver: Some(WalReceiverStatus::Streaming), ..*standby } }

// --- [ELECTIONS]

const fn observed(timeline: u32, lsn: u64) -> LastPosition { LastPosition::observed(at(timeline, lsn), Timestamp::UNIX_EPOCH) }

fn ended(state: &str, timeline: u32, lsn: u64) -> Result<LastPosition, PostgresError> {
    let control = format!("Database system identifier: {SYSTEM}\nDatabase cluster state: {state}\nLatest checkpoint location: {}\nLatest checkpoint's TimeLineID: {timeline}\n", Lsn(lsn));
    LastPosition::of_shutdown(&control)
}

fn stopped(timeline: u32, lsn: u64) -> Result<LastPosition, PostgresError> { ended("shut down", timeline, lsn) }

const fn at_least(bytes: u64, until: Position) -> Loss { Loss::AtLeast { bytes, until, at: Timestamp::UNIX_EPOCH } }

fn unable<const N: usize>(reasons: [(&str, Ineligible); N]) -> Result<ElectionError, InvalidMemberName> { named(reasons).map(ElectionError::NoCandidate) }

fn quorum(timeline: u32, voters: &[MemberName], synchronous: usize) -> Result<Quorum, InvalidPolicy> {
    Policy::new(voters.iter().cloned().collect(), synchronous).map(|policy| Quorum::new(timeline, policy))
}

fn one_of_two(timeline: u32) -> Result<Option<Quorum>, Box<dyn Error>> { Ok(Some(quorum(timeline, &names(["near", "far"])?, 1)?)) }

// --- [ROUTES]

pub(super) const fn instant(count: u64) -> BootTime { BootTime(Duration::from_secs(count)) }

pub(super) fn readings(answers: &[(&MemberName, u32, u64, Activity)], asked: u64) -> BTreeMap<MemberName, Reading> {
    let reading =
        |&(name, timeline, lsn, activity): &(&MemberName, u32, u64, Activity)| (name.clone(), Reading { asked: instant(asked), name: Some(name.clone()), position: at(timeline, lsn), activity });
    answers.iter().map(reading).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [NAMES]

#[rstest]
#[case::whole("7431804457120934401-2-16/B374D848", Some(at(2, 0x16_B374_D848)))]
#[case::lsn_alone("16/B374D848", None)]
#[case::half_past_32_bits("7431804457120934401-2-0/105012A40", None)]
#[case::signed_half("7431804457120934401-2-+0/5012A40", None)]
fn a_position_an_app_gets_back_from_its_client_is_read_whole_or_refused(#[case] text: &str, #[case] expected: Option<Position>) {
    assert_eq!(text.parse().ok(), expected, "`{text}`");
}

#[rstest]
#[case::hyphen("db-1")]
#[case::past_63_bytes("a234567890123456789012345678901234567890123456789012345678901234")]
#[case::reserved_slot("pg_conflict_detection")]
fn a_name_no_slot_can_have_names_no_member(#[case] name: &str) {
    assert_eq!(name.parse::<MemberName>().ok(), None);
}

#[rstest]
#[case::nobody_else("db-1", "db_2", "db_1")]
#[case::beside_that_name("db-1", "db_1", "db_1_2")]
#[case::beside_a_name_as_long_as_a_slot_can_have(
    "a23456789012345678901234567890123456789012345678901234567890123",
    "a23456789012345678901234567890123456789012345678901234567890123",
    "a234567890123456789012345678901234567890123456789012345678901_2"
)]
fn a_member_takes_the_name_of_its_machine_unless_another_has_it(#[case] machine: &str, #[case] other: &str, #[case] expected: &str) -> Result<(), InvalidMemberName> {
    assert_eq!(MemberName::unused(machine, |name| name.to_string() == other)?.to_string(), expected, "beside {other}");
    Ok(())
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
    assert_eq!(Nonvoter::new(one, Some(&recorded)).err(), Some(StillVoting { member: one.clone(), timeline: 2 }));
    assert_matches!([Nonvoter::new(one, Some(&recorded.without(one))), Nonvoter::new(one, None)], [Ok(_), Ok(_)], "once that is recorded, and where commits wait for nobody");
    assert_matches!(Policy::new(voters.clone().into(), 3), Err(InvalidPolicy { voters: 2, synchronous: 3 }), "two standbys cannot flush a commit three times");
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
    let Outcome::Elected(member, loss) = Builder::new_current_thread().enable_time().build()?.block_on(failover.hold())? else {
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
    Outcome::Elected("near".parse()?, at_least(50, at(2, 200)))
)]
#[case::voter_lost_the_end_of_the_timeline_when_it_was_rewound(
    Failover { quorum: one_of_two(1)?, ..Failover::new(observed(1, 200), [("near", writer(at(2, 500), &[(1, 180)])), ("far", standby(at(2, 500), &[(1, 180)]))])? },
    Outcome::Elected("near".parse()?, at_least(20, at(1, 200)))
)]
#[case::voter_was_not_asked(
    Failover { quorum: one_of_two(2)?, limit: 39, ..Failover::new(stopped(2, 100)?, [("near", standby(at(2, 60), &[]))])? },
    Outcome::Repeated(unable([("near", Ineligible::Loss(Loss::Exactly { bytes: 40, until: at(2, 100) })), ("far", Ineligible::Unasked)])?)
)]
#[case::writer_may_have_gone_on_and_no_loss_is_allowed(
    Failover { limit: 0, ..Failover::new(observed(1, 100), [("only", standby(at(1, 100), &[]))])? },
    Outcome::GivenUp(unable([("only", Ineligible::Loss(at_least(0, at(1, 100))))])?)
)]
#[case::promoted_member_lost_no_more_than_allowed(
    Failover { limit: 20, ..Failover::new(stopped(1, 120)?, [("promoted", writer(at(2, 500), &[(1, 100)])), ("ahead", changed(standby(at(1, 110), &[]), receiving))])? },
    Outcome::Elected("promoted".parse()?, Loss::Exactly { bytes: 20, until: at(1, 120) })
)]
#[case::promoted_member_lost_more(
    Failover { limit: 19, ..Failover::new(stopped(1, 120)?, [("promoted", writer(at(2, 500), &[(1, 100)])), ("ahead", changed(standby(at(1, 110), &[]), receiving))])? },
    Outcome::GivenUp(ElectionError::Promoted { member: "promoted".parse()?, loss: Loss::Exactly { bytes: 20, until: at(1, 120) } })
)]
#[case::two_members_were_promoted(
    Failover::new(observed(1, 200), [("near", writer(at(2, 210), &[(1, 190)])), ("far", writer(at(2, 220), &[(1, 200)]))])?,
    Outcome::GivenUp(ElectionError::Writing(names(["near", "far"])?.into()))
)]
#[tokio::test]
async fn the_loss_of_a_failover_follows_from_who_answered(#[case] failover: Failover, #[case] expected: Outcome) -> Result<(), Box<dyn Error>> {
    assert_eq!(failover.hold().await?, expected);
    Ok(())
}

#[rstest]
#[case::promotion_broke_off_before_its_new_timeline(writer(at(1, 200), &[]), Outcome::GivenUp(ElectionError::Writing(names(["other"])?.into())))]
#[case::standby_follows_a_writer_that_did_not_answer(standby(at(2, 190), &[(1, 180)]), Outcome::Repeated(ElectionError::Superseded { ended: 1, began: at(2, 180) }))]
#[case::standby_heard_of_that_writer(Member { successors: forks(&[(2, 180)]), ..standby(at(1, 200), &[]) }, Outcome::Repeated(ElectionError::Superseded { ended: 1, began: at(2, 180) }))]
#[case::promoted_member_followed_that_writer(writer(at(3, 210), &[(1, 180), (2, 195)]), Outcome::Repeated(ElectionError::Superseded { ended: 1, began: at(2, 180) }))]
#[case::last_writer_starts_again_and_holds_a_standby(Member { is_held: true, ..standby(at(1, 200), &[]) }, Outcome::Repeated(ElectionError::Held(names(["other"])?.into())))]
#[tokio::test]
async fn nobody_is_elected_while_another_member_can_write(#[case] other: Member, #[case] expected: Outcome) -> Result<(), Box<dyn Error>> {
    assert_eq!(Failover::new(observed(1, 200), [("whole", standby(at(1, 200), &[])), ("other", other)])?.hold().await?, expected);
    Ok(())
}

#[rstest]
#[case::other_cluster(Ok(standby(Position { system: 1, ..at(3, 100) }, &[])), Ineligible::System(1), Outcome::GivenUp)]
#[case::writer_of_a_former_timeline(Ok(writer(at(2, 40), &[])), Ineligible::Writing, Outcome::GivenUp)]
#[case::paused_replay(Ok(changed(standby(at(3, 100), &[]), |standby| Standby { is_paused: true, ..*standby })), Ineligible::Paused, Outcome::Repeated)]
#[case::unread_wal(Ok(changed(standby(at(3, 100), &[]), reading)), Ineligible::Unsettled, Outcome::Repeated)]
#[case::no_answer(Err(fmt::Error), Ineligible::Silent(fmt::Error.to_string()), Outcome::Repeated)]
#[case::end_at_the_recorded_fork(Ok(standby(at(2, 50), &[])), Ineligible::Loss(Loss::Exactly { bytes: 50, until: at(3, 100) }), Outcome::GivenUp)]
#[case::end_before_a_fork_it_heard_of(
    Ok(Member { successors: forks(&[(3, 45)]), ..standby(at(1, 40), &[]) }),
    Ineligible::Loss(Loss::Exactly { bytes: 60, until: at(3, 100) }),
    Outcome::GivenUp
)]
#[case::end_past_the_recorded_fork(Ok(standby(at(2, 51), &[])), Ineligible::Timeline(2), Outcome::GivenUp)]
#[case::end_on_a_timeline_nobody_places(Ok(standby(at(1, 40), &[])), Ineligible::Timeline(1), Outcome::GivenUp)]
#[tokio::test]
async fn a_member_that_cannot_take_over_is_named_with_its_reason_and_whether_that_can_pass(
    #[case] answer: Result<Member, fmt::Error>,
    #[case] reason: Ineligible,
    #[case] outcome: fn(ElectionError) -> Outcome,
) -> Result<(), Box<dyn Error>> {
    let answers = named([("main", Ok(standby(at(3, 100), &[]))), ("other", answer)])?;
    let failover = Failover { last: stopped(3, 100)?, ancestors: &[(2, 50)], limit: 49, answers, .. };
    assert_eq!(failover.hold().await?, outcome(unable([("other", reason)])?), "beside the fenced writer, which answers too");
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
        let routing = Routing::new(SYSTEM, 2, Duration::from_mins(1)).observe([(one.clone(), answer.clone()), (two.clone(), other)].into());
        assert_eq!((routing.writer(), routing.timeline()), (Writer::Serving(one), 2), "{reason}");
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

    let idle = (0..=50).fold(Routing::new(SYSTEM, 1, Duration::from_secs(10)), |routing, asked| round(routing, asked, [100, 100, 99]));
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

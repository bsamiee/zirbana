use core::{assert_matches, cell::RefCell, error::Error, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, PgConnection};
use zirbana_postgres::PostgresError;
use zirbana_postgres::replication::{
    Activity, Election, ElectionError, Former, Isolation, LastPosition, Loss, Lsn, Member, Policy, Position, Promotion, Quorum, Read, Reading, Unreached, archived_through, install, is_followed,
};
use zirbana_postgres::schema::backfill::{Backfill, Batch, Obstruction, Outcome};
use zirbana_postgres::schema::changes::Fill;
use zirbana_postgres::schema::{installation, versions};
use zirbana_postgres::statistics::{Sample, ServerSample};
use zirbana_postgres_tests::{eventually, login, replicated_server};

use crate::replication::{Stopped, names};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_mins(1);

const CRASH: &str = "COPY (SELECT) TO PROGRAM 'pg_ctl --pgdata=\"$PGDATA\" --mode=immediate --no-wait stop'";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Configure(String),
    Record(Policy),
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn servers() -> Result<[PgConnection; 3], Box<dyn Error>> {
    let ([main, standby], password) = (replicated_server()?, SecretString::from(""));
    let session = async |port| login(port, "postgres", &password, "postgres").await;
    let mut main = session(main).await?;
    install(&mut main).await?;
    Ok([main, session(standby).await?, session(standby).await?])
}

async fn execute(connection: &mut PgConnection, statement: &'static str) -> Result<(), sqlx::Error> { sqlx::raw_sql(statement).execute(connection).await.map(drop) }

async fn holds(connection: &mut PgConnection, condition: &'static str) -> Result<bool, sqlx::Error> { sqlx::query_scalar(condition).fetch_one(connection).await }

async fn pause_replay(standby: &mut PgConnection) -> Result<(), Box<dyn Error>> {
    execute(standby, "SELECT pg_wal_replay_pause()").await?;
    eventually(async || Ok(ServerSample::observe(standby).await?.standby.is_some_and(|standby| !standby.is_replaying()).ok_or("no sample says that the replay stands still"))).await
}

async fn rows_at(connection: &mut PgConnection, position: Position, within: Duration) -> Result<Result<i64, Unreached>, sqlx::Error> {
    match position.wait(connection, Isolation::RepeatableRead, within).await {
        Read::Here(mut transaction) => {
            let rows = sqlx::query_scalar("SELECT count(*) FROM written").fetch_one(&mut *transaction).await?;
            transaction.commit().await.map(|()| Ok(rows))
        }
        Read::OnWriter(reason) => Ok(Err(reason)),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_read_sees_the_write_before_it_or_goes_to_the_writer() -> Result<(), Box<dyn Error>> {
    let [mut main, mut standby, _] = servers().await?;
    execute(&mut main, "CREATE TABLE written (at timestamptz DEFAULT now())").await?;
    for rows in 1..=20 {
        execute(&mut main, "INSERT INTO written DEFAULT VALUES").await?;
        let position = Position::current(&mut main).await?;
        assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(count) if count == rows, "rows on the standby at {position}");
    }
    execute(&mut main, "SELECT pg_switch_wal()").await?;
    let position = Position::current(&mut main).await?;
    assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(20), "rows at {position}, where the next record would start");
    for connection in [&mut standby, &mut main] {
        for elsewhere in [Position { system: position.system ^ 1, ..position }, Position { timeline: position.timeline + 1, ..position }] {
            assert_matches!(rows_at(connection, elsewhere, PATIENCE).await?, Err(Unreached::History), "a position of another cluster or a later timeline");
        }
    }

    execute(&mut main, "CREATE ROLE app; GRANT SELECT ON written TO app; REVOKE USAGE ON SCHEMA wal_positions FROM PUBLIC").await?;
    install(&mut main).await?;
    let position = Position::current(&mut main).await?;
    assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(20), "rows once the standby has the role");
    execute(&mut standby, "SET ROLE app").await?;
    assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(20), "rows for a role without the rights of a monitor, after a repeated installation");
    execute(&mut standby, "RESET ROLE").await?;

    pause_replay(&mut standby).await?;
    execute(&mut main, "INSERT INTO written DEFAULT VALUES").await?;
    let position = Position::current(&mut main).await?;
    assert_matches!(rows_at(&mut standby, position, Duration::ZERO).await?, Err(Unreached::Timeout), "a standby that pauses its replay");
    assert_matches!((rows_at(&mut main, position, Duration::ZERO).await?, is_followed(&mut main, position.lsn).await?), (Ok(21), false), "rows on the writer, and whether all follow it");
    execute(&mut standby, "SELECT pg_wal_replay_resume()").await?;
    assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(21), "rows on the session whose earlier wait ended without an answer");
    eventually(async || Ok(is_followed(&mut main, position.lsn).await?.ok_or("the standby has not reported its replay"))).await
}

#[tokio::test]
async fn wal_that_a_standby_or_the_archive_lacks_is_not_followed() -> Result<(), Box<dyn Error>> {
    let [mut main, mut standby, _] = servers().await?;
    let written = async |main: &mut PgConnection| {
        execute(main, "SELECT pg_logical_emit_message(true, 'tests', 'written')").await?;
        Ok::<Lsn, Box<dyn Error>>(Position::current(main).await?.lsn)
    };
    drop(execute(&mut standby, "COPY (SELECT) TO PROGRAM 'pg_ctl --pgdata=/var/lib/postgresql/standby --mode=immediate --no-wait stop'").await);
    eventually(async || Ok(holds(&mut main, "SELECT NOT EXISTS (SELECT FROM pg_stat_replication)").await?.ok_or("the standby still streams"))).await?;
    let lsn = written(&mut main).await?;
    assert!(!is_followed(&mut main, lsn).await?, "the slot of a stopped standby keeps WAL from before {lsn}");
    execute(&mut main, "SELECT pg_drop_replication_slot('standby')").await?;
    eventually(async || Ok(is_followed(&mut main, lsn).await?.ok_or("a complete segment waits for the archive"))).await?;

    execute(&mut main, "COPY (SELECT) TO PROGRAM 'touch /tmp/unreachable'").await?;
    written(&mut main).await?;
    execute(&mut main, "SELECT pg_switch_wal()").await?;
    let completed = Timestamp::now();
    written(&mut main).await?;
    eventually(async || Ok(holds(&mut main, "SELECT failed_count > 0 FROM pg_stat_archiver").await?.ok_or("the archiver has not failed"))).await?;
    assert!(!is_followed(&mut main, lsn).await?, "the archiver fails");
    assert!(archived_through(&mut main).await?.is_none_or(|through| through <= completed), "the segment completed at {completed} waits");
    execute(&mut main, "COPY (SELECT) TO PROGRAM 'rm /tmp/unreachable'").await?;
    execute(&mut main, "CHECKPOINT").await?;
    execute(&mut main, "SELECT pg_switch_wal()").await?;
    eventually(async || {
        let asked = Timestamp::now();
        let through = archived_through(&mut main).await?;
        Ok((through >= Some(asked)).ok_or(through))
    })
    .await
}

#[tokio::test]
async fn a_backfill_writes_no_further_than_one_batch_ahead_of_a_standby() -> Result<(), Box<dyn Error>> {
    let filled = async |main: &mut PgConnection| sqlx::query_scalar::<_, i64>("SELECT count(remark) FROM written").fetch_one(main).await;
    let [mut main, mut standby, _] = servers().await?;
    execute(&mut main, "CREATE TABLE written (note int, remark int); INSERT INTO written SELECT n FROM generate_series(1, 10000) n").await?;
    installation::install(&mut main, &versions::SCHEMA).await?;
    pause_replay(&mut standby).await?;
    let columns = [Fill { column: "remark".to_owned(), expression: "note".to_owned() }];
    let mut backfill = Backfill::new("public.written", &columns, Duration::from_secs(5));
    assert_matches!(backfill.advance(&mut main).await?, Batch::Filled { rows: 1.., .. }, "first batch");
    let ahead = filled(&mut main).await?;
    for _ in 0..3 {
        assert_matches!(backfill.advance(&mut main).await?, Batch::Waiting(Obstruction::Replication(_)), "next batch while the standby stands still");
    }
    assert_eq!(filled(&mut main).await?, ahead, "rows filled while the standby stands still");
    execute(&mut standby, "SELECT pg_wal_replay_resume()").await?;
    assert_eq!((backfill.run(&mut main, PATIENCE, |_| ()).await?, filled(&mut main).await?), (Outcome::Complete, 10_000), "once the standby follows");
    Ok(())
}

#[tokio::test]
async fn a_quorum_is_recorded_before_it_weakens_and_after_it_holds() -> Result<(), Box<dyn Error>> {
    let ([port, _], password) = (replicated_server()?, SecretString::from(""));
    let session = async || login(port, "postgres", &password, "postgres").await;
    let (mut main, mut other, mut beside) = (session().await?, session().await?, session().await?);
    let of = |voters: &[&str], synchronous| Ok::<_, Box<dyn Error>>(Policy::new(voters.iter().map(|voter| voter.parse()).collect::<Result<_, _>>()?, synchronous)?);
    let ([none, one], [neither, either, all]) = ([0, 1].try_map(|synchronous| of(&["standby"], synchronous))?, [0, 1, 2].try_map(|synchronous| of(&["2nd", "standby"], synchronous))?);
    let mut change = async |policy: &Policy, recorded: Option<&Quorum>| {
        let steps = RefCell::new(Vec::new());
        let configure = async |names: &str| {
            steps.borrow_mut().push(Step::Configure(names.to_owned()));
            sqlx::raw_sql(AssertSqlSafe(format!("ALTER SYSTEM SET synchronous_standby_names = '{names}'"))).execute(&mut other).await?;
            Ok::<_, PostgresError>(execute(&mut other, "SELECT pg_reload_conf()").await?)
        };
        let record = async |quorum: &Quorum| {
            steps.borrow_mut().push(Step::Record(quorum.policy().clone()));
            Ok(())
        };
        let enforced = policy.clone().enforce(recorded, &mut main, Duration::from_secs(5), configure, record).await;
        (enforced, steps.into_inner())
    };
    let configured = |names: &str| Step::Configure(names.to_owned());

    let (first, steps) = change(&one, None).await;
    assert_eq!(steps, [Step::Record(none.clone()), configured(r#"ANY 1 ("standby")"#), Step::Record(one.clone())], "to the first quorum");
    let (joined, steps) = change(&either, Some(&first?)).await;
    assert_eq!(steps, [Step::Record(either), configured(r#"ANY 1 ("2nd", "standby")"#)], "for a voter that joins, which weakens the quorum");
    let (left, steps) = change(&one, Some(&joined?)).await;
    assert_eq!(steps, [configured(r#"ANY 1 ("standby")"#), Step::Record(one.clone())], "for a voter that leaves");
    execute(&mut beside, "ALTER SYSTEM SET synchronous_standby_names = ''").await?;
    execute(&mut beside, "SELECT pg_reload_conf()").await?;
    eventually(async || Ok(holds(&mut beside, "SELECT current_setting('synchronous_standby_names') = ''").await?.ok_or("commits still wait for a standby"))).await?;
    let (left, steps) = change(&one, Some(&left?)).await;
    assert_eq!(steps, [Step::Record(none.clone()), configured(r#"ANY 1 ("standby")"#), Step::Record(one)], "where the writer does not run with what was recorded");
    let (lowered, steps) = change(&none, Some(&left?)).await;
    assert_eq!(steps, [Step::Record(none), configured("")], "to no quorum");
    let (unreached, steps) = change(&all, Some(&lowered?)).await;
    assert_eq!(steps, [Step::Record(neither), configured(r#"ANY 2 ("2nd", "standby")"#)], "to a quorum that one absent standby prevents");
    assert_matches!(unreached, Err(PostgresError::Refused { .. }));

    let nobody = || Policy::new([].into(), 0);
    let nested = async |_: &str| {
        let second = nobody()?.enforce(None, &mut beside, PATIENCE, async |_: &str| Ok(()), async |_: &Quorum| Ok::<_, PostgresError>(())).await;
        assert_matches!(second, Err(PostgresError::Refused { .. }), "while another caller changes the quorum");
        execute(&mut other, "ALTER SYSTEM RESET synchronous_standby_names").await?;
        Ok(execute(&mut other, "SELECT pg_reload_conf()").await?)
    };
    nobody()?.enforce(None, &mut main, PATIENCE, nested, async |_: &Quorum| Ok::<_, Box<dyn Error>>(())).await?;
    nobody()?.enforce(None, &mut beside, PATIENCE, async |_: &str| Ok(()), async |_: &Quorum| Ok::<_, Box<dyn Error>>(())).await.map(drop)
}

#[tokio::test]
async fn a_promotion_needs_the_right_fence_and_ends_the_former_timeline_once() -> Result<(), Box<dyn Error>> {
    let [mut main, mut standby, mut router] = servers().await?;
    execute(&mut main, "CREATE TABLE written (at timestamptz DEFAULT now()); INSERT INTO written DEFAULT VALUES").await?;
    let before = Position::current(&mut main).await?;
    assert_matches!(rows_at(&mut standby, before, PATIENCE).await?, Ok(1), "rows on the standby at {before}");
    assert_eq!([Reading::observe(&mut main).await?.activity, Reading::observe(&mut standby).await?.activity], [Activity::Writing, Activity::Following]);
    let (heard, [lost, successor]) = (Member::observe(&mut main).await?, names(["main", "standby"])?);
    assert_eq!(heard.name.as_ref(), Some(&lost), "the writer names itself by its slot");
    execute(&mut main, "COPY (SELECT) TO PROGRAM 'touch /tmp/unreachable'").await?;
    drop(execute(&mut main, CRASH).await);

    let last = LastPosition::heard_by(&heard).ok_or("no position of the writer")?;
    let former = Former { last, quorum: None, ancestors: &BTreeMap::new() };
    let fence = Stopped(lost);
    let elect = async |connection: &mut PgConnection, limit, within| {
        let ask = async || BTreeMap::from([(successor.clone(), Member::observe(connection).await)]);
        Election::hold(&fence, former, limit, within, ask).await
    };
    let election = elect(&mut standby, 1, PATIENCE).await?;
    assert_matches!(election.loss(), Loss::AtLeast { .. }, "loss of a writer that fell silent");
    let refused = election.clone().promote(&Stopped(successor.clone()), &mut standby, PATIENCE, async |_: &Promotion| Ok::<_, PostgresError>(())).await;
    assert_matches!((refused, holds(&mut standby, "SELECT pg_is_in_recovery()").await?), (Err(PostgresError::Refused { .. }), true), "with the fence of another member");

    execute(&mut standby, "SELECT pg_promote(false)").await?;
    let mut activity = async || Ok::<_, PostgresError>(Reading::observe(&mut router).await?.activity);
    let (first, settling) = election.clone().promote(&fence, &mut standby, PATIENCE, async |_: &Promotion| activity().await).await?;
    assert_eq!((settling, activity().await?), (Activity::Leaving, Activity::Writing), "what routers read while the caller settles the promotion, and after it");
    assert_eq!((first.end.timeline, first.position.timeline, &first.member), (1, 2, &successor), "a promotion that somebody had begun");
    assert!(first.end.lsn >= before.lsn, "timeline 1 ends at {}, before the write at {before}", first.end);
    let failed = election.clone().promote(&fence, &mut standby, PATIENCE, async |_: &Promotion| Err::<(), Box<dyn Error>>("no login could be set".into())).await;
    assert_eq!(
        (failed.err().map(|failure| failure.to_string()).as_deref(), activity().await?),
        (Some("no login could be set"), Activity::Writing),
        "what routers read once a promotion that nobody could settle has failed"
    );
    let (again, settling) = election.promote(&fence, &mut standby, PATIENCE, async |_: &Promotion| activity().await).await?;
    assert_eq!((again.end, again.loss, settling), (first.end, first.loss, Activity::Leaving), "a repeated promotion while it settles");
    assert_matches!(elect(&mut standby, 0, Duration::ZERO).await, Err(PostgresError::Election(ElectionError::Promoted { .. })), "an election without loss, after a promotion that allowed one");

    assert_matches!(rows_at(&mut standby, before, PATIENCE).await?, Err(Unreached::History), "a position of the former timeline");
    let written = Timestamp::now();
    execute(&mut standby, "INSERT INTO written DEFAULT VALUES").await?;
    let position = Position::current(&mut standby).await?;
    assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(2), "rows on the new writer at {position}");
    assert!(archived_through(&mut standby).await?.is_none_or(|through| through <= written), "nothing written since {written} is archived");
    assert!(!is_followed(&mut standby, position.lsn).await?, "the archive lacks the history of timeline 2");
    Ok(())
}

#[tokio::test]
async fn a_member_that_never_heard_of_the_last_timeline_begins_one_that_nobody_has() -> Result<(), Box<dyn Error>> {
    let [mut main, mut standby, _] = servers().await?;
    let (Member { position, time, .. }, [lost, successor]) = (Member::observe(&mut main).await?, names(["main", "standby"])?);
    drop(execute(&mut main, CRASH).await);
    let (fence, fork) = (Stopped(lost), Lsn(position.lsn.0 + (1 << 24)));
    let last = LastPosition::observed(Position { timeline: 2, lsn: Lsn(fork.0 + 1), ..position }, time);
    let former = Former { last, quorum: None, ancestors: &BTreeMap::from([(1, fork)]) };
    let election = Election::hold(&fence, former, u64::MAX, PATIENCE, async || BTreeMap::from([(successor.clone(), Member::observe(&mut standby).await)])).await?;
    let (promotion, ()) = election.promote(&fence, &mut standby, PATIENCE, async |_: &Promotion| Ok::<_, PostgresError>(())).await?;
    assert_eq!((promotion.end.timeline, promotion.position.timeline), (1, 3), "timelines before and after a promotion beside a lost timeline 2");
    Ok(())
}

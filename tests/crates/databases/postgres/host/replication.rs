use core::{assert_matches, cell::RefCell, error::Error, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use secrecy::SecretString;
use serde_json::json;
use sqlx::{AssertSqlSafe, PgConnection};
use tokio::time::{sleep, timeout};
use zirbana_postgres::PostgresError;
use zirbana_postgres::replication::{
    Activity, Election, ElectionError, Fence, Former, Isolation, LastPosition, Loss, Lsn, Member, MemberName, Policy, Position, Promotion, Quorum, Read, Reading, Unreached, archived_through, install,
    is_followed,
};
use zirbana_postgres::schema::backfill::{Backfill, Batch, Obstruction, Outcome};
use zirbana_postgres::schema::changes::Fill;
use zirbana_postgres::schema::{installation, versions};
use zirbana_postgres::statistics::{Sample, ServerSample};
use zirbana_postgres_tests::{login, replicated_server};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_secs(5);

// --- [FIXTURES] ------------------------------------------------------------------------

struct Stopped(MemberName);

impl Fence for Stopped {
    fn member(&self) -> &MemberName { &self.0 }
}

async fn servers() -> Result<[PgConnection; 3], Box<dyn Error>> {
    let ([main, standby], password) = (replicated_server()?, SecretString::from(""));
    let [mut main, standby, router] =
        [login(main, "postgres", &password, "postgres").await?, login(standby, "postgres", &password, "postgres").await?, login(standby, "postgres", &password, "postgres").await?];
    install(&mut main).await?;
    Ok([main, standby, router])
}

async fn execute(connection: &mut PgConnection, statement: &'static str) -> Result<(), sqlx::Error> { sqlx::raw_sql(statement).execute(connection).await.map(drop) }

async fn rows_at(connection: &mut PgConnection, position: Position, within: Duration) -> Result<Result<i64, Unreached>, sqlx::Error> {
    match position.wait(connection, Isolation::RepeatableRead, within).await {
        Read::Here(mut transaction) => {
            let rows = sqlx::query_scalar("SELECT count(*) FROM written").fetch_one(&mut *transaction).await?;
            transaction.commit().await?;
            Ok(Ok(rows))
        }
        Read::OnWriter(reason) => Ok(Err(reason)),
    }
}

async fn until(what: &str, mut holds: impl AsyncFnMut() -> Result<bool, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let holding = async {
        while !holds().await? {
            sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    };
    timeout(Duration::from_secs(60), holding).await.map_err(|_elapsed| format!("still false: {what}"))?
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

    let (foreign, later) = (Position { system: position.system ^ 1, ..position }, Position { timeline: position.timeline + 1, ..position });
    for (server, connection) in [("standby", &mut standby), ("writer", &mut main)] {
        assert_matches!(rows_at(connection, foreign, PATIENCE).await?, Err(Unreached::History), "answer of the {server} for a position of another cluster");
        assert_matches!(rows_at(connection, later, PATIENCE).await?, Err(Unreached::History), "answer of the {server} for a position of a later timeline");
    }

    execute(&mut main, "CREATE ROLE app; GRANT SELECT ON written TO app; REVOKE USAGE ON SCHEMA wal_positions FROM PUBLIC").await?;
    install(&mut main).await?;
    let position = Position::current(&mut main).await?;
    assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(20), "rows once the standby has the role");
    execute(&mut standby, "SET ROLE app").await?;
    assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(20), "rows for a role without the rights of a monitor, after a repeated installation");
    execute(&mut standby, "RESET ROLE; SELECT pg_wal_replay_pause()").await?;
    execute(&mut main, "INSERT INTO written DEFAULT VALUES").await?;
    let position = Position::current(&mut main).await?;
    assert_matches!(rows_at(&mut standby, position, Duration::ZERO).await?, Err(Unreached::Timeout), "answer of a standby that pauses its replay");
    until("the sample of the standby says that its replay stands still", async || Ok(ServerSample::observe(&mut standby).await?.standby.is_some_and(|standby| !standby.is_replaying()))).await?;
    assert_matches!(rows_at(&mut main, position, Duration::ZERO).await?, Ok(21), "rows on the writer");
    assert!(!is_followed(&mut main, position.lsn).await?, "a standby has yet to replay {position}");
    execute(&mut standby, "SELECT pg_wal_replay_resume()").await?;
    assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(21), "rows on the session whose earlier wait ended without an answer");
    until("the standby reported its replay", async || Ok(is_followed(&mut main, position.lsn).await?)).await
}

#[tokio::test]
async fn wal_that_a_standby_or_the_archive_lacks_is_not_followed() -> Result<(), Box<dyn Error>> {
    let [mut main, mut standby, _] = servers().await?;
    let written = async |main: &mut PgConnection| {
        execute(main, "SELECT pg_logical_emit_message(true, 'tests', 'written')").await?;
        Ok::<Lsn, Box<dyn Error>>(Position::current(main).await?.lsn)
    };
    drop(execute(&mut standby, "COPY (SELECT) TO PROGRAM 'pg_ctl --pgdata=/var/lib/postgresql/standby --mode=immediate --no-wait stop'").await);
    until("the standby is gone", async || Ok(sqlx::query_scalar("SELECT NOT EXISTS (SELECT FROM pg_stat_replication)").fetch_one(&mut main).await?)).await?;
    let lsn = written(&mut main).await?;
    assert!(!is_followed(&mut main, lsn).await?, "the slot of a stopped standby keeps WAL from before {lsn}");
    execute(&mut main, "SELECT pg_drop_replication_slot('standby')").await?;
    until("every complete segment is archived", async || Ok(is_followed(&mut main, lsn).await?)).await?;

    execute(&mut main, "COPY (SELECT) TO PROGRAM 'touch /tmp/unreachable'").await?;
    written(&mut main).await?;
    execute(&mut main, "SELECT pg_switch_wal()").await?;
    let completed = Timestamp::now();
    written(&mut main).await?;
    until("the archiver failed", async || Ok(sqlx::query_scalar("SELECT failed_count > 0 FROM pg_stat_archiver").fetch_one(&mut main).await?)).await?;
    assert!(!is_followed(&mut main, lsn).await?, "the archiver fails");
    let through = archived_through(&mut main).await?;
    assert!(through.is_none_or(|through| through <= completed), "archived through {through:?}, although the segment completed at {completed} waits");

    execute(&mut main, "COPY (SELECT) TO PROGRAM 'rm /tmp/unreachable'").await?;
    execute(&mut main, "CHECKPOINT").await?;
    execute(&mut main, "SELECT pg_switch_wal()").await?;
    until("the archive has all that an idle server wrote until now", async || {
        let asked = Timestamp::now();
        Ok(archived_through(&mut main).await?.is_some_and(|through| through >= asked))
    })
    .await
}

#[tokio::test]
async fn a_backfill_writes_no_further_than_one_batch_ahead_of_a_standby() -> Result<(), Box<dyn Error>> {
    const ROWS: i64 = 10_000;
    let filled = async |main: &mut PgConnection| sqlx::query_scalar::<_, i64>("SELECT count(remark) FROM written").fetch_one(main).await;
    let [mut main, mut standby, _] = servers().await?;
    execute(&mut main, "CREATE TABLE written (note int, remark int); INSERT INTO written SELECT n FROM generate_series(1, 10000) n").await?;
    installation::install(&mut main, &versions::SCHEMA).await?;
    execute(&mut standby, "SELECT pg_wal_replay_pause()").await?;
    until("the replay stands still", async || Ok(ServerSample::observe(&mut standby).await?.standby.is_some_and(|standby| !standby.is_replaying()))).await?;

    let columns = [Fill { column: "remark".to_owned(), expression: "note".to_owned() }];
    let mut backfill = Backfill::new("public.written", &columns, PATIENCE);
    assert_matches!(backfill.advance(&mut main).await?, Batch::Filled { rows: 1.., .. }, "first batch");
    let ahead = filled(&mut main).await?;
    for _ in 0..3 {
        assert_matches!(backfill.advance(&mut main).await?, Batch::Waiting(Obstruction::Replication(_)), "next batch while the standby stands still");
    }
    assert_eq!(filled(&mut main).await?, ahead, "rows filled while the standby stands still");
    execute(&mut standby, "SELECT pg_wal_replay_resume()").await?;
    assert_eq!(backfill.run(&mut main, Duration::from_mins(1), |_| ()).await?, Outcome::Complete, "answer once the standby follows");
    assert_eq!(filled(&mut main).await?, ROWS, "rows filled in the end");
    Ok(())
}

#[tokio::test]
async fn a_quorum_is_recorded_before_it_weakens_and_after_it_holds() -> Result<(), Box<dyn Error>> {
    let ([port, _], password) = (replicated_server()?, SecretString::from(""));
    let [mut main, mut other, mut beside] =
        [login(port, "postgres", &password, "postgres").await?, login(port, "postgres", &password, "postgres").await?, login(port, "postgres", &password, "postgres").await?];
    let quorum = |voters: &[&str], synchronous: usize| json!({ "timeline": 1, "voters": voters, "synchronous": synchronous });
    let (both, one) = (["absent", "standby"], ["standby"]);
    let mut change = async |voters: &[&str], synchronous: usize, recorded: Option<&Quorum>| {
        let steps = RefCell::new(Vec::new());
        let configure = async |names: &str| {
            steps.borrow_mut().push(json!(names));
            sqlx::raw_sql(AssertSqlSafe(format!("ALTER SYSTEM SET synchronous_standby_names = '{names}'"))).execute(&mut other).await?;
            sqlx::raw_sql("SELECT pg_reload_conf()").execute(&mut other).await?;
            Ok::<_, PostgresError>(())
        };
        let record = async |quorum: &Quorum| {
            steps.borrow_mut().push(json!(quorum));
            Ok(())
        };
        let policy = Policy::new(voters.iter().map(|voter| voter.parse()).collect::<Result<_, _>>()?, synchronous)?;
        let enforced = policy.enforce(recorded, &mut main, PATIENCE, configure, record).await;
        Ok::<_, Box<dyn Error>>((enforced, steps.into_inner()))
    };

    let (first, steps) = change(&one, 1, None).await?;
    assert_eq!(steps, [quorum(&one, 0), json!(r#"ANY 1 ("standby")"#), quorum(&one, 1)], "steps to the first quorum");
    let (joined, steps) = change(&both, 1, Some(&first?)).await?;
    assert_eq!(steps, [quorum(&both, 1), json!(r#"ANY 1 ("absent", "standby")"#)], "steps for a voter that joins, which weakens the quorum");
    let (left, steps) = change(&one, 1, Some(&joined?)).await?;
    assert_eq!(steps, [json!(r#"ANY 1 ("standby")"#), quorum(&one, 1)], "steps for a voter that leaves");
    execute(&mut beside, "ALTER SYSTEM SET synchronous_standby_names = ''").await?;
    execute(&mut beside, "SELECT pg_reload_conf()").await?;
    until("the writer acknowledges commits alone", async || Ok(sqlx::query_scalar("SELECT current_setting('synchronous_standby_names') = ''").fetch_one(&mut beside).await?)).await?;
    let (left, steps) = change(&one, 1, Some(&left?)).await?;
    assert_eq!(steps, [quorum(&one, 0), json!(r#"ANY 1 ("standby")"#), quorum(&one, 1)], "steps where the writer does not run with what was recorded");
    let (lowered, steps) = change(&one, 0, Some(&left?)).await?;
    assert_eq!(steps, [quorum(&one, 0), json!("")], "steps to no quorum");
    let (unreached, steps) = change(&both, 2, Some(&lowered?)).await?;
    assert_eq!(steps, [quorum(&both, 0), json!(r#"ANY 2 ("absent", "standby")"#)], "steps to a quorum that one absent standby prevents");
    assert!(unreached.is_err(), "{unreached:?} without the absent standby");

    let nobody = || Policy::new([].into(), 0);
    let nested = async |_: &str| {
        let second = nobody()?.enforce(None, &mut beside, PATIENCE, async |_: &str| Ok(()), async |_: &Quorum| Ok::<_, Box<dyn Error>>(())).await;
        assert!(second.is_err(), "{second:?} while another caller changes the quorum");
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
    let activities = [Reading::observe(&mut main).await?.activity, Reading::observe(&mut standby).await?.activity];
    assert_eq!(activities, [Activity::Writing, Activity::Following], "readings of the writer and its standby");
    let last = Member::observe(&mut main).await?;
    let ([lost, successor], limits) = (["main", "standby"].map(str::parse::<MemberName>), last.limits.clone());
    let (lost, successor) = (lost?, successor?);
    assert_eq!(last.name.as_ref(), Some(&lost), "the writer names itself by its slot");

    execute(&mut main, "COPY (SELECT) TO PROGRAM 'touch /tmp/unreachable'").await?;
    drop(execute(&mut main, "COPY (SELECT) TO PROGRAM 'pg_ctl --pgdata=\"$PGDATA\" --mode=immediate --no-wait stop'").await);
    let last = LastPosition::heard_by(&last).ok_or("no position of the writer")?;
    let former = Former { last, quorum: None, ancestors: &BTreeMap::new(), limits: &limits };
    let ask = async || BTreeMap::from([(successor.clone(), Member::observe(&mut standby).await)]);
    let election = Election::hold(&Stopped(lost.clone()), former, 1, Duration::from_mins(1), ask).await?;
    assert_matches!(election.loss(), Loss::AtLeast { .. }, "loss of a writer that fell silent");

    let wrong = election.clone().promote(&Stopped(successor.clone()), &mut standby, PATIENCE, async |_: &Promotion| Ok::<_, PostgresError>(())).await;
    let is_waiting = sqlx::query_scalar::<_, bool>("SELECT pg_is_in_recovery()").fetch_one(&mut standby).await?;
    assert!(wrong.is_err() && is_waiting, "{wrong:?} with the fence of another member");
    execute(&mut standby, "SELECT pg_promote(false)").await?;

    let mut activity = async || Ok::<_, PostgresError>(Reading::observe(&mut router).await?.activity);
    let (first, settling) = election.clone().promote(&Stopped(lost.clone()), &mut standby, Duration::from_mins(1), async |_: &Promotion| activity().await).await?;
    assert_eq!((settling, activity().await?), (Activity::Leaving, Activity::Writing), "what routers read while the caller settles the promotion, and after it");
    assert_eq!((first.end.timeline, first.position.timeline, &first.member), (1, 2, &successor), "timelines of the former and the new writer, whose promotion had begun before");
    assert!(first.end.lsn >= before.lsn, "timeline 1 ends at {}, before the write at {before}", first.end);
    let failed = election.clone().promote(&Stopped(lost.clone()), &mut standby, Duration::from_mins(1), async |_: &Promotion| Err::<(), Box<dyn Error>>("no login could be set".into())).await;
    assert_eq!((failed.is_err(), activity().await?), (true, Activity::Writing), "what routers read once a promotion that nobody could settle has failed");
    let (again, settling) = election.promote(&Stopped(lost.clone()), &mut standby, Duration::from_mins(1), async |_: &Promotion| activity().await).await?;
    assert_eq!((again.end, again.loss, settling), (first.end, first.loss, Activity::Leaving), "end of timeline 1, what was lost and what routers read, while a repeated promotion settles");
    let ask = async || BTreeMap::from([(successor.clone(), Member::observe(&mut standby).await)]);
    let repeated = Election::hold(&Stopped(lost), former, 0, Duration::ZERO, ask).await;
    assert_matches!(repeated, Err(PostgresError::Election(ElectionError::Promoted { .. })), "an election without loss, after a promotion that allowed one");

    assert_matches!(rows_at(&mut standby, before, PATIENCE).await?, Err(Unreached::History), "answer of the new writer for a position of the former timeline");
    let written = Timestamp::now();
    execute(&mut standby, "INSERT INTO written DEFAULT VALUES").await?;
    let position = Position::current(&mut standby).await?;
    assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(2), "rows on the new writer at {position}");
    let through = archived_through(&mut standby).await?;
    assert!(through.is_none_or(|through| through <= written), "archived through {through:?}, although nothing written since {written} is");
    assert!(!is_followed(&mut standby, position.lsn).await?, "the archive lacks the history of timeline 2");
    Ok(())
}

#[tokio::test]
async fn a_member_that_never_heard_of_the_last_timeline_begins_one_that_nobody_has() -> Result<(), Box<dyn Error>> {
    let [mut main, mut standby, _] = servers().await?;
    let Member { position, limits, time, .. } = Member::observe(&mut main).await?;
    drop(execute(&mut main, "COPY (SELECT) TO PROGRAM 'pg_ctl --pgdata=\"$PGDATA\" --mode=immediate --no-wait stop'").await);
    let (lost, successor) = ("main".parse::<MemberName>()?, "standby".parse::<MemberName>()?);
    let fork = Lsn(position.lsn.0 + (1 << 24));
    let last = LastPosition::Observed { position: Position { timeline: 2, lsn: Lsn(fork.0 + 1), ..position }, at: time };
    let former = Former { last, quorum: None, ancestors: &BTreeMap::from([(1, fork)]), limits: &limits };
    let ask = async || BTreeMap::from([(successor.clone(), Member::observe(&mut standby).await)]);
    let election = Election::hold(&Stopped(lost.clone()), former, u64::MAX, Duration::from_mins(1), ask).await?;
    let (promotion, ()) = election.promote(&Stopped(lost), &mut standby, Duration::from_mins(1), async |_: &Promotion| Ok::<_, PostgresError>(())).await?;
    assert_eq!((promotion.end.timeline, promotion.position.timeline), (1, 3), "timelines before and after a promotion beside a lost timeline 2");
    Ok(())
}

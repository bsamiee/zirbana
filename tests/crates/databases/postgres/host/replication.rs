use core::{assert_matches, cell::RefCell, error::Error, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, PgConnection};
use zirbana_postgres::replication::{
    Activity, Election, ElectionError, Former, Isolation, LastPosition, Loss, Lsn, Member, Policy, Position, Promotion, Quorum, Reading, Unreached, archived_through, install, is_followed,
};
use zirbana_postgres::schema::backfill::{Backfill, Batch, Obstruction};
use zirbana_postgres::schema::changes::Fill;
use zirbana_postgres::schema::versions;
use zirbana_postgres::statistics::{Problem, Sample, ServerSample};
use zirbana_postgres::{Connection, Hosting, PostgresError, Server};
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

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn execute(connection: &mut PgConnection, statement: &'static str) -> Result<(), sqlx::Error> { sqlx::raw_sql(statement).execute(connection).await.map(drop) }
async fn holds(connection: &mut PgConnection, condition: &'static str) -> Result<bool, sqlx::Error> { sqlx::query_scalar(condition).fetch_one(connection).await }

async fn rows_at(connection: &mut PgConnection, position: Position, within: Duration) -> Result<Result<i64, Unreached>, sqlx::Error> {
    match position.wait(connection, Isolation::RepeatableRead, within).await {
        Ok(mut transaction) => {
            let rows = sqlx::query_scalar("SELECT count(*) FROM written").fetch_one(&mut *transaction).await?;
            transaction.commit().await.map(|()| Ok(rows))
        }
        Err(reason) => Ok(Err(reason)),
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const fn server(port: NonZero<u16>, password: &SecretString) -> Server<'_> {
    Server { administrator: Connection { port, password, .. }, hosting: Hosting::SelfHosted, owner: "tests", concurrency: NonZero::<usize>::MIN, .. }
}

async fn servers([main, standby]: [NonZero<u16>; 2]) -> Result<[PgConnection; 3], Box<dyn Error>> {
    let password = SecretString::from("");
    let session = async |port| login(port, "postgres", &password, "postgres").await;
    let mut main = session(main).await?;
    install(&mut main).await?;
    Ok([main, session(standby).await?, session(standby).await?])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_read_sees_the_write_before_it_or_goes_to_the_writer_and_a_backfill_waits_for_the_standby() -> Result<(), Box<dyn Error>> {
    let [mut main, mut standby, _] = servers(replicated_server()?).await?;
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

    let filled = async |main: &mut PgConnection| sqlx::query_scalar::<_, i64>("SELECT count(remark) FROM noted").fetch_one(main).await;
    execute(&mut main, "CREATE TABLE noted (note int, remark int); INSERT INTO noted SELECT n FROM generate_series(1, 10000) n").await?;
    versions::SCHEMA.install(&mut main).await?;
    execute(&mut standby, "SELECT pg_wal_replay_pause()").await?;
    eventually(async || Ok(ServerSample::observe(&mut standby).await?.problems.iter().any(|problem| matches!(problem, Problem::Replay { .. })).ok_or("no sample says that the replay stands still")))
        .await?;
    let columns = [Fill { column: "remark".to_owned(), expression: "note".to_owned() }];
    let mut backfill = Backfill::new("public.noted", &columns, Duration::from_secs(5));
    assert_matches!(backfill.advance(&mut main).await?, Some(Batch::Filled { rows: 1.., .. }), "first batch");
    let ahead = filled(&mut main).await?;
    for _ in 0..3 {
        assert_matches!(backfill.advance(&mut main).await?, Some(Batch::Waiting(Obstruction::Replication(_))), "next batch while the standby stands still");
    }
    assert_eq!(filled(&mut main).await?, ahead, "rows filled while the standby stands still");

    execute(&mut main, "INSERT INTO written DEFAULT VALUES").await?;
    let position = Position::current(&mut main).await?;
    assert_matches!(rows_at(&mut standby, position, Duration::ZERO).await?, Err(Unreached::Timeout), "a standby that pauses its replay");
    assert_matches!((rows_at(&mut main, position, Duration::ZERO).await?, is_followed(&mut main, position.lsn).await?), (Ok(21), false), "rows on the writer, and whether all follow it");
    execute(&mut standby, "SELECT pg_wal_replay_resume()").await?;
    assert_matches!(rows_at(&mut standby, position, PATIENCE).await?, Ok(21), "rows on the session whose earlier wait ended without an answer");
    eventually(async || Ok(is_followed(&mut main, position.lsn).await?.ok_or("the standby has not reported its replay"))).await?;
    backfill.run(&mut main, PATIENCE, |_| ()).await?;
    assert_eq!(filled(&mut main).await?, 10_000, "once the standby follows");
    Ok(())
}

#[tokio::test]
async fn wal_that_a_standby_or_the_archive_lacks_is_not_followed() -> Result<(), Box<dyn Error>> {
    let [mut main, mut standby, _] = servers(replicated_server()?).await?;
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
async fn a_quorum_is_recorded_before_it_weakens_and_after_it_holds() -> Result<(), Box<dyn Error>> {
    let ([port, _], password) = (replicated_server()?, SecretString::from(""));
    let (main, mut other) = (server(port, &password), login(port, "postgres", &password, "postgres").await?);
    let of = |voters: &[&str], synchronous| Ok::<_, Box<dyn Error>>(Policy::new(voters.iter().map(|voter| voter.parse()).collect::<Result<_, _>>()?, synchronous)?);
    let ([none, one], [either, all]) = ([0, 1].try_map(|synchronous| of(&["standby"], synchronous))?, [1, 2].try_map(|synchronous| of(&["2nd", "standby"], synchronous))?);
    let mut change = async |policy: &Policy, recorded: Option<&Policy>| {
        let steps = RefCell::new(Vec::new());
        let configure = async |names: &str| {
            steps.borrow_mut().push(Step::Configure(names.to_owned()));
            sqlx::raw_sql(AssertSqlSafe(format!("ALTER SYSTEM SET synchronous_standby_names = '{names}'"))).execute(&mut other).await?;
            Ok::<_, PostgresError>(execute(&mut other, "SELECT pg_reload_conf()").await?)
        };
        let record = async |quorum: &Quorum| {
            steps.borrow_mut().push(Step::Record(quorum.policy.clone()));
            Ok(())
        };
        let recorded = recorded.map(|policy| Quorum { timeline: 1, policy: policy.clone() });
        let enforced = main.enforce_quorum(policy.clone(), recorded.as_ref(), Duration::from_secs(5), configure, record).await;
        (enforced, steps.into_inner())
    };
    let (configured, record) = (|names: &str| Step::Configure(names.to_owned()), |policy: &Policy| Step::Record(policy.clone()));
    let changes = [
        ("to the first quorum", &one, None, vec![record(&none), configured(r#"ANY 1 ("standby")"#), record(&one)]),
        ("for a voter that joins, which weakens the quorum", &either, Some(&one), vec![record(&either), configured(r#"ANY 1 ("2nd", "standby")"#)]),
        ("for a voter that leaves", &one, Some(&either), vec![configured(r#"ANY 1 ("standby")"#), record(&one)]),
        ("to no quorum", &none, Some(&one), vec![record(&none), configured("")]),
        ("where the writer does not run with what was recorded", &one, Some(&one), vec![record(&none), configured(r#"ANY 1 ("standby")"#), record(&one)]),
    ];
    for (occasion, policy, recorded, expected) in changes {
        let (enforced, steps) = change(policy, recorded).await;
        assert_eq!((&enforced?.policy, steps), (policy, expected), "{occasion}");
    }
    let (unreached, steps) = change(&all, Some(&one)).await;
    assert_eq!(steps, [record(&either), configured(r#"ANY 2 ("2nd", "standby")"#)], "to a quorum that one absent standby prevents");
    assert_matches!(unreached, Err(PostgresError::Refused { .. }));

    let nested = async |_: &str| {
        let second = main.enforce_quorum(Policy::default(), None, PATIENCE, async |_: &str| Ok(()), async |_: &Quorum| Ok::<_, PostgresError>(())).await;
        assert_matches!(second, Err(PostgresError::Refused { .. }), "while another caller changes the quorum");
        execute(&mut other, "ALTER SYSTEM RESET synchronous_standby_names").await?;
        Ok(execute(&mut other, "SELECT pg_reload_conf()").await?)
    };
    main.enforce_quorum(Policy::default(), None, PATIENCE, nested, async |_: &Quorum| Ok::<_, Box<dyn Error>>(())).await?;
    main.enforce_quorum(Policy::default(), None, PATIENCE, async |_: &str| Ok(()), async |_: &Quorum| Ok::<_, Box<dyn Error>>(())).await.map(drop)
}

#[tokio::test]
async fn a_promotion_needs_the_right_fence_and_ends_the_former_timeline_once() -> Result<(), Box<dyn Error>> {
    let (ports @ [_, port], password) = (replicated_server()?, SecretString::from(""));
    let ([mut main, mut standby, mut router], member) = (servers(ports).await?, server(port, &password));
    execute(&mut main, "CREATE TABLE written (at timestamptz DEFAULT now()); INSERT INTO written DEFAULT VALUES").await?;
    let before = Position::current(&mut main).await?;
    assert_matches!(rows_at(&mut standby, before, PATIENCE).await?, Ok(1), "rows on the standby at {before}");
    assert_eq!([Reading::observe(&mut main).await?.activity, Reading::observe(&mut standby).await?.activity], [Activity::Writing, Activity::Following]);
    let (heard, [lost, successor]) = (Member::observe(&mut main).await?, names(["main", "standby"])?);
    assert_eq!(heard.name.as_ref(), Some(&lost), "the writer names itself by its slot");
    execute(&mut main, "COPY (SELECT) TO PROGRAM 'touch /tmp/unreachable'").await?;
    drop(execute(&mut main, CRASH).await);

    let last = LastPosition::latest(&heard.last_positions).ok_or("no position of the writer")?;
    let former = Former { last, quorum: None, ancestors: &BTreeMap::new() };
    let fence = Stopped(lost);
    let elect = async |connection: &mut PgConnection, limit, within| {
        let ask = async || BTreeMap::from([(successor.clone(), Member::observe(connection).await)]);
        Election::hold(&fence, former, limit, within, ask).await
    };
    let election = elect(&mut standby, 1, PATIENCE).await?;
    assert_matches!(election.loss(), Loss { observed: Some(_), .. }, "loss of a writer that fell silent");
    let refused = member.promote(&election, &Stopped(successor.clone()), PATIENCE, async |_: &Promotion| Ok::<_, PostgresError>(())).await;
    assert_matches!((refused, holds(&mut standby, "SELECT pg_is_in_recovery()").await?), (Err(PostgresError::Refused { .. }), true), "with the fence of another member");

    execute(&mut standby, "SELECT pg_promote(false)").await?;
    let mut activity = async || Ok::<_, PostgresError>(Reading::observe(&mut router).await?.activity);
    let (first, settling) = member.promote(&election, &fence, PATIENCE, async |_: &Promotion| activity().await).await?;
    assert_eq!((settling, activity().await?), (Activity::Leaving, Activity::Writing), "what routers read while the caller settles the promotion, and after it");
    assert_eq!((first.end.timeline, first.position.timeline, &first.member), (1, 2, &successor), "a promotion that somebody had begun");
    assert!(first.end.lsn >= before.lsn, "timeline 1 ends at {}, before the write at {before}", first.end);
    let failed = member.promote(&election, &fence, PATIENCE, async |_: &Promotion| Err::<(), Box<dyn Error>>("no login could be set".into())).await;
    assert_eq!(
        (failed.err().map(|failure| failure.to_string()).as_deref(), activity().await?),
        (Some("no login could be set"), Activity::Writing),
        "what routers read once a promotion that nobody could settle has failed"
    );
    let (again, settling) = member.promote(&election, &fence, PATIENCE, async |_: &Promotion| activity().await).await?;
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
    let (ports @ [_, port], password) = (replicated_server()?, SecretString::from(""));
    let [mut main, mut standby, _] = servers(ports).await?;
    let (Member { position, time, .. }, [lost, successor]) = (Member::observe(&mut main).await?, names(["main", "standby"])?);
    drop(execute(&mut main, CRASH).await);
    let (fence, fork) = (Stopped(lost), Lsn(position.lsn.0 + (1 << 24)));
    let last = LastPosition { position: Position { timeline: 2, lsn: Lsn(fork.0 + 1), ..position }, observed: Some(time) };
    let former = Former { last, quorum: None, ancestors: &BTreeMap::from([(1, fork)]) };
    let election = Election::hold(&fence, former, u64::MAX, PATIENCE, async || BTreeMap::from([(successor.clone(), Member::observe(&mut standby).await)])).await?;
    let (promotion, ()) = server(port, &password).promote(&election, &fence, PATIENCE, async |_: &Promotion| Ok::<_, PostgresError>(())).await?;
    assert_eq!((promotion.end.timeline, promotion.position.timeline), (1, 3), "timelines before and after a promotion beside a lost timeline 2");
    Ok(())
}

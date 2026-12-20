with position as materialized (
    select statement_timestamp() as sample_time, pg_is_in_recovery() as standby, pg_backend_pid() as observer,
           pg_has_role(current_user, 'pg_read_all_stats', 'USAGE') as complete_activity
), sessions as materialized (
    select pid, leader_pid, backend_type, state, wait_event_type, xact_start, query_start
    from pg_catalog.pg_stat_activity, position
    where pid <> observer
), clients as (
    select pid, state, wait_event_type, xact_start, query_start from sessions where backend_type = 'client backend'
), waiters as materialized (
    select sessions.pid, clients.pid as client
    from sessions join clients on clients.pid = coalesce(sessions.leader_pid, sessions.pid)
    where sessions.wait_event_type = 'Lock'
), activity as (
    select count(*) as clients,
           count(*) filter (where state = 'active') as active,
           count(*) filter (where state like 'idle in transaction%') as idle_in_transaction,
           min(xact_start) as oldest_transaction,
           min(query_start) filter (where state = 'active') as oldest_statement
    from clients
), waits as (
    select coalesce(jsonb_object_agg(wait_event_type, waiting), '{}'::jsonb) as wait_events
    from (select wait_event_type, count(*) as waiting from clients
          where state = 'active' and wait_event_type is not null group by wait_event_type) active_waits
), longest_wait as materialized (
    select locks.pid, locks.waitstart
    from pg_catalog.pg_locks locks join waiters on waiters.pid = locks.pid
    where not locks.granted and locks.waitstart is not null
    order by locks.waitstart, locks.pid limit 1
), blockers as (
    select count(distinct blocked_by.pid) filter (where blocked_by.pid > 0) as blocking_backends,
           coalesce(bool_or(blocked_by.pid = 0), false) as prepared_blocker,
           min(sessions.xact_start) as oldest_blocker_transaction
    from longest_wait
    cross join lateral unnest(pg_blocking_pids(longest_wait.pid)) blocked_by(pid)
    left join sessions on sessions.pid = blocked_by.pid
), slots as (
    select count(*) filter (where not active) as inactive_slots,
           count(*) filter (where invalidation_reason is not null or wal_status = 'lost') as invalid_slots,
           min(restart_lsn) filter (where invalidation_reason is null and wal_status in ('reserved', 'extended')) as oldest_retained_lsn,
           min(safe_wal_size) as safe_wal_bytes
    from pg_catalog.pg_replication_slots
), senders as (
    select count(*) as replicas, count(*) filter (where state = 'streaming') as streaming_replicas
    from pg_catalog.pg_stat_replication
), locks as (
    select coalesce(jsonb_object_agg(locktype, jsonb_build_object(
               'waits', waits, 'wait_microseconds', round(wait_time * 1000)::bigint, 'reset', stats_reset)), '{}'::jsonb) as lock_waits
    from pg_catalog.pg_stat_lock
), prepared as (
    select count(*) as count, min(prepared) as oldest
    from pg_catalog.pg_prepared_xacts
), maintenance as (
    select count(*) filter (where command in ('REPACK', 'CLUSTER')) as repacks,
           count(*) filter (where command = 'VACUUM FULL') + (select count(*) from pg_catalog.pg_stat_progress_vacuum) as vacuums
    from pg_catalog.pg_stat_progress_repack
), sample as (
    select sample_time as time, current_setting('server_version_num')::integer as version, complete_activity,
           current_setting('max_connections')::integer as max_connections,
           activity.clients, activity.active, activity.idle_in_transaction,
           (select count(distinct client) from waiters) as blocked,
           case when oldest_transaction is not null then greatest(0, extract(epoch from sample_time - oldest_transaction) * 1000)::bigint end as oldest_transaction_ms,
           case when oldest_statement is not null then greatest(0, extract(epoch from sample_time - oldest_statement) * 1000)::bigint end as oldest_statement_ms,
           waits.wait_events, locks.lock_waits,
           (select jsonb_build_object(
               'wait_ms', greatest(0, extract(epoch from sample_time - waitstart) * 1000)::bigint,
               'blocking_backends', blocking_backends,
               'prepared_blocker', prepared_blocker,
               'oldest_blocker_transaction_ms', case when oldest_blocker_transaction is not null
                   then greatest(0, extract(epoch from sample_time - oldest_blocker_transaction) * 1000)::bigint end
            ) from longest_wait, blockers) as oldest_lock_wait,
           standby,
           jsonb_build_object('count', prepared.count,
               'oldest_ms', case when prepared.oldest is not null
                   then greatest(0, extract(epoch from sample_time - prepared.oldest) * 1000)::bigint end
           ) as prepared,
           senders.replicas, senders.streaming_replicas,
           case when standby then (select status from pg_catalog.pg_stat_wal_receiver) end as wal_receiver,
           slots.inactive_slots, slots.invalid_slots,
           case when slots.safe_wal_bytes is not null then greatest(slots.safe_wal_bytes, 0) end as safe_wal_bytes,
           case when standby and pg_last_wal_receive_lsn() is not null and pg_last_wal_replay_lsn() is not null
                then greatest(0, pg_wal_lsn_diff(pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn()))::bigint end as replay_backlog_bytes,
           case when not standby and slots.oldest_retained_lsn is not null
                then greatest(0, pg_wal_lsn_diff(pg_current_wal_lsn(), slots.oldest_retained_lsn))::bigint end as retained_wal_bytes,
           maintenance.vacuums, maintenance.repacks,
           (select count(*) from pg_catalog.pg_stat_progress_create_index) as index_builds,
           (select count(*) from pg_catalog.pg_stat_progress_basebackup) as backups,
           (select count(*) from pg_catalog.pg_settings where pending_restart) as pending_restart
    from activity, position, waits, slots, senders, locks, prepared, maintenance
)
select row_to_json(sample) from sample

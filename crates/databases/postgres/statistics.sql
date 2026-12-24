with position as materialized (
    select statement_timestamp() as sample_time, pg_is_in_recovery() as standby, pg_backend_pid() as observer,
           case when not pg_is_in_recovery() then pg_current_wal_lsn() end as current_lsn,
           pg_has_role(current_user, 'pg_read_all_stats', 'USAGE') as has_monitor_privileges
), sessions as materialized (
    select pid, leader_pid, backend_type, datname, usename, state, wait_event_type, xact_start, query_start
    from pg_catalog.pg_stat_activity, position
    where pid <> observer
), clients as (
    select * from sessions where backend_type = 'client backend'
), activity as (
    select min(xact_start) as oldest_transaction, min(query_start) filter (where state = 'active') as oldest_statement from clients
), backends as (
    select coalesce(jsonb_agg(row_to_json(backend) order by database, role, kind, state, wait_event_type), '[]'::jsonb) as backends
    from (select datname as database, usename as role, coalesce(backend_type, 'unknown') as kind, coalesce(state, 'unknown') as state,
                 case when backend_type is null then 'unknown' else coalesce(wait_event_type, 'none') end as wait_event_type, count(*) as count
          from sessions where datname is not null group by 1, 2, 3, 4, 5) backend
), longest_wait as materialized (
    select locks.pid, locks.waitstart
    from pg_catalog.pg_locks locks
    join sessions on sessions.pid = locks.pid and sessions.wait_event_type = 'Lock'
    join clients on clients.pid = coalesce(sessions.leader_pid, sessions.pid)
    where not locks.granted and locks.waitstart is not null
    order by locks.waitstart, locks.pid limit 1
), blockers as (
    select count(distinct blocked_by.pid) filter (where blocked_by.pid > 0) as blocking_backends,
           coalesce(bool_or(blocked_by.pid = 0), false) as prepared_blocker,
           min(sessions.xact_start) as oldest_blocker_transaction
    from longest_wait
    cross join lateral unnest(pg_blocking_pids(longest_wait.pid)) blocked_by(pid)
    left join sessions on sessions.pid = blocked_by.pid
), locks as (
    select coalesce(jsonb_object_agg(locktype, jsonb_build_object(
               'waits', waits, 'wait_seconds', wait_time / 1000, 'fastpath_exceeded', fastpath_exceeded, 'reset', stats_reset)), '{}'::jsonb) as lock_waits
    from pg_catalog.pg_stat_lock
), slots as (
    select count(*) filter (where not active and invalidation_reason is null) as inactive_slots,
           count(*) filter (where invalidation_reason is not null) as invalid_slots,
           min(restart_lsn) filter (where invalidation_reason is null and wal_status in ('reserved', 'extended')) as oldest_retained_lsn,
           min(safe_wal_size) as safe_wal_size
    from pg_catalog.pg_replication_slots
), senders as (
    select coalesce(jsonb_agg(jsonb_build_object(
               'client', coalesce(cast(client_addr as varchar), 'unix'), 'application', application_name, 'pid', pid, 'state', state, 'sync_state', sync_state,
               'write_lag', extract(epoch from write_lag), 'flush_lag', extract(epoch from flush_lag), 'replay_lag', extract(epoch from replay_lag),
               'replay_lag_bytes', case when current_lsn is not null and replay_lsn is not null then greatest(pg_wal_lsn_diff(current_lsn, replay_lsn), 0) end
           ) order by application_name, pid), '[]'::jsonb) as senders
    from pg_catalog.pg_stat_replication, position
), databases as (
    select coalesce(jsonb_object_agg(stat.datname, jsonb_build_object(
               'commits', xact_commit, 'rollbacks', xact_rollback, 'blocks_read', blks_read, 'blocks_hit', blks_hit,
               'deadlocks', deadlocks, 'temp_bytes', temp_bytes, 'transaction_age', greatest(age(datfrozenxid), 0),
               'multixact_age', mxid_age(datminmxid), 'size_bytes', pg_database_size(db.oid), 'reset', stats_reset
           )), '{}'::jsonb) as databases
    from pg_catalog.pg_stat_database stat join pg_catalog.pg_database db on db.oid = stat.datid
    where not db.datistemplate
), sample as (
    select sample_time as time, current_setting('server_version_num')::integer as version, has_monitor_privileges, standby,
           current_setting('max_connections')::integer as max_connections,
           extract(epoch from sample_time - oldest_transaction) as oldest_transaction,
           extract(epoch from sample_time - oldest_statement) as oldest_statement,
           backends.backends, locks.lock_waits,
           (select jsonb_build_object(
               'waited', extract(epoch from sample_time - waitstart), 'blocking_backends', blocking_backends, 'prepared_blocker', prepared_blocker,
               'oldest_blocker_transaction', extract(epoch from sample_time - oldest_blocker_transaction)
            ) from longest_wait, blockers) as oldest_lock_wait,
           (select jsonb_build_object('count', count(*), 'oldest', extract(epoch from sample_time - min(prepared))) from pg_catalog.pg_prepared_xacts) as prepared,
           senders.senders, databases.databases,
           (select jsonb_build_object('records', wal_records, 'bytes', wal_bytes, 'full_page_images', wal_fpi, 'buffers_full', wal_buffers_full, 'reset', stats_reset)
            from pg_catalog.pg_stat_wal) as wal,
           (select jsonb_build_object('archived', archived_count, 'failed', failed_count, 'last_archive', last_archived_time,
                                      'last_failure', last_failed_time, 'reset', stats_reset) from pg_catalog.pg_stat_archiver) as archives,
           case when standby then (select status from pg_catalog.pg_stat_wal_receiver) end as wal_receiver,
           slots.inactive_slots, slots.invalid_slots,
           case when slots.safe_wal_size is not null then greatest(slots.safe_wal_size, 0) end as safe_wal_bytes,
           case when standby and pg_last_wal_receive_lsn() is not null and pg_last_wal_replay_lsn() is not null
                then greatest(pg_wal_lsn_diff(pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn()), 0) end as replay_backlog_bytes,
           case when slots.oldest_retained_lsn is not null and current_lsn is not null
                then greatest(pg_wal_lsn_diff(current_lsn, slots.oldest_retained_lsn), 0) end as retained_wal_bytes,
           (select jsonb_object_agg(command, count) from (
               select command, count(*) from pg_catalog.pg_stat_progress_repack group by command
               union all select concat('VACUUM ', mode, ' by ', started_by), count(*) from pg_catalog.pg_stat_progress_vacuum group by 1
               union all select 'ANALYZE', count(*) from pg_catalog.pg_stat_progress_analyze
               union all select 'CREATE INDEX', count(*) from pg_catalog.pg_stat_progress_create_index
               union all select 'BASE_BACKUP', count(*) from pg_catalog.pg_stat_progress_basebackup
            ) running) as maintenance,
           (select count(*) from pg_catalog.pg_settings where pending_restart) as pending_restart
    from activity, backends, position, slots, senders, locks, databases
)
select row_to_json(sample) from sample

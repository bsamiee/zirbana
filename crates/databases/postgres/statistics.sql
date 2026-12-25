with server as materialized (
    select statement_timestamp() as time, statement_timestamp() - current_setting('deadlock_timeout')::interval as deadlock_time,
           pg_is_in_recovery() as is_standby, pg_last_wal_replay_lsn() as replayed_lsn,
           case when pg_is_in_recovery() then greatest(pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn()) else pg_current_wal_lsn() end as current_lsn,
           pg_has_role('pg_read_all_stats', 'USAGE') as has_monitor_privileges
), sessions as materialized (
    select pid, coalesce(backend_type, 'unknown') as kind, datname as database, usename as role, application_name as application, coalesce(state, 'unknown') as state,
           case when backend_type is null then 'unknown' else coalesce(wait_event_type, 'none') end as wait_event_type,
           extract(epoch from time - xact_start) as transaction, case when state = 'active' then extract(epoch from time - query_start) end as statement
    from pg_catalog.pg_stat_activity, server where pid <> pg_backend_pid()
), clients as (
    select sessions.* from sessions, server where kind = 'client backend' and has_monitor_privileges
), waiting as materialized (
    select pid from sessions, server where kind in ('client backend', 'parallel worker') and wait_event_type = 'Lock' and statement > extract(epoch from time - deadlock_time)
), longest_wait as materialized (
    select pid, waitstart from pg_catalog.pg_locks
    where exists (select from waiting) and pid = any(array(select pid from waiting)) and waitstart < (select deadlock_time from server)
    order by waitstart limit 1
)
select row_to_json(sample) from (
    select time, current_setting('server_version_num')::integer as version, has_monitor_privileges, current_setting('max_connections')::integer as max_connections,
           current_setting('superuser_reserved_connections')::integer + current_setting('reserved_connections')::integer as reserved_connections,
           (select coalesce(jsonb_object_agg(rolname, rolconnlimit), '{}') from pg_catalog.pg_roles join (select role, count(*) from clients group by role) held on role = rolname
            where rolconnlimit between 0 and count and not rolsuper) as exhausted_roles,
           (select coalesce(jsonb_agg(row_to_json(held)), '[]') from (
                select database, role, kind, state, wait_event_type, count(*) from sessions where database is not null group by 1, 2, 3, 4, 5 order by 1, 2, 3, 4, 5) held) as backends,
           (select row_to_json(held) from (select * from clients where transaction > 0 order by transaction desc limit 1) held) as oldest_transaction,
           (select row_to_json(held) from (select * from clients where statement > 0 order by statement desc limit 1) held) as oldest_statement,
           (select jsonb_build_object('waited', extract(epoch from time - min(waitstart)), 'blocking_backends', count(distinct blocker) filter (where blocker > 0),
                                      'prepared_blocker', bool_or(blocker = 0), 'blocker', (array_agg(row_to_json(sessions) order by transaction desc nulls last))[1])
            from longest_wait cross join lateral unnest(pg_blocking_pids(longest_wait.pid)) blocker left join sessions on sessions.pid = blocker having count(*) > 0) as oldest_lock_wait,
           (select coalesce(jsonb_object_agg(locktype, jsonb_build_object('waits', waits, 'wait_seconds', wait_time / 1000, 'fastpath_exceeded', fastpath_exceeded, 'reset', stats_reset)), '{}')
            from pg_catalog.pg_stat_lock) as lock_waits,
           (select coalesce(jsonb_agg(jsonb_build_object('name', gid, 'database', database, 'transaction', extract(epoch from time - prepared)) order by prepared), '[]')
            from pg_catalog.pg_prepared_xacts) as prepared,
           (select coalesce(jsonb_agg(jsonb_build_object(
                'client', case when state is null then 'unknown' else coalesce(host(client_addr), 'unix') end, 'application', application_name, 'pid', pid, 'state', state, 'sync_state', sync_state,
                'write_lag', extract(epoch from write_lag), 'flush_lag', extract(epoch from flush_lag), 'replay_lag', extract(epoch from replay_lag),
                'replay_lag_bytes', pg_wal_lsn_diff(greatest(current_lsn, replay_lsn), replay_lsn)) order by application_name, pid), '[]')
            from pg_catalog.pg_stat_replication) as senders,
           case when is_standby then jsonb_build_object(
                'receiver', (select coalesce(status, 'unknown') from pg_catalog.pg_stat_wal_receiver), 'replay_backlog_bytes', pg_wal_lsn_diff(current_lsn, replayed_lsn),
                'replay_delay', case when pg_last_xact_replay_timestamp() > time or current_lsn = replayed_lsn and exists (select from pg_catalog.pg_stat_wal_receiver) then 0
                                     else extract(epoch from time - pg_last_xact_replay_timestamp()) end) end as standby,
           (select coalesce(jsonb_agg(jsonb_build_object(
                'name', slot_name, 'state', case when invalidation_reason is not null then 'invalid' when active then 'active' when synced then 'synced' else 'inactive' end,
                'invalidation_reason', invalidation_reason, 'inactive', extract(epoch from time - inactive_since), 'safe_wal_bytes', case when safe_wal_size is not null then greatest(safe_wal_size, 0) end,
                'retained_wal_bytes', case when wal_status <> 'lost' then pg_wal_lsn_diff(greatest(current_lsn, restart_lsn), restart_lsn) end) order by slot_name), '[]')
            from pg_catalog.pg_replication_slots) as slots,
           (select coalesce(jsonb_object_agg(command, count), '{}') from (select command, count(*) from (
                select coalesce(command, 'REPACK') from pg_catalog.pg_stat_progress_repack
                union all select concat_ws(' ', 'VACUUM', mode, 'by ' || started_by) from pg_catalog.pg_stat_progress_vacuum
                union all select 'ANALYZE' from pg_catalog.pg_stat_progress_analyze
                union all select 'CREATE INDEX' from pg_catalog.pg_stat_progress_create_index
                union all select 'BASE_BACKUP' from pg_catalog.pg_stat_progress_basebackup) running(command) group by command) running) as maintenance,
           (select coalesce(jsonb_agg(name order by name), '[]') from pg_catalog.pg_settings where pending_restart) as pending_restart,
           (select coalesce(jsonb_object_agg(datname, jsonb_build_object(
                'commits', xact_commit, 'rollbacks', xact_rollback, 'blocks_read', blks_read, 'blocks_hit', blks_hit, 'deadlocks', deadlocks, 'temp_bytes', temp_bytes,
                'transaction_age', transaction_age, 'multixact_age', multixact_age, 'nears_wraparound', nears_wraparound, 'reset', stats_reset)), '{}')
            from pg_catalog.pg_stat_database join pg_catalog.pg_database using (datname)
            cross join lateral (select greatest(age(datfrozenxid), 0) as transaction_age, mxid_age(datminmxid) as multixact_age) ages
            cross join lateral (select transaction_age > greatest(current_setting('vacuum_failsafe_age')::bigint, 1.05 * current_setting('autovacuum_freeze_max_age')::bigint)
                or multixact_age > greatest(current_setting('vacuum_multixact_failsafe_age')::bigint, 1.05 * current_setting('autovacuum_multixact_freeze_max_age')::bigint) as nears_wraparound) failsafe
            where not datistemplate or nears_wraparound) as databases,
           (select jsonb_build_object('failures', sum(checksum_failures), 'last_failure', max(checksum_last_failure),
                                      'databases', coalesce(jsonb_agg(coalesce(datname, 'shared catalogs') order by datname) filter (where checksum_failures > 0), '[]'))
            from pg_catalog.pg_stat_database having sum(checksum_failures) is not null) as checksums,
           (select jsonb_build_object('scheduled', num_timed, 'requested', num_requested, 'reset', stats_reset) from pg_catalog.pg_stat_checkpointer) as checkpoints,
           (select jsonb_build_object('records', wal_records, 'bytes', wal_bytes, 'full_page_images', wal_fpi, 'buffers_full', wal_buffers_full, 'reset', stats_reset)
            from pg_catalog.pg_stat_wal) as wal,
           (select jsonb_build_object('archived', archived_count, 'failed', failed_count, 'last_archive', last_archived_time, 'last_failure', last_failed_time, 'reset', stats_reset)
            from pg_catalog.pg_stat_archiver where current_setting('archive_mode') <> 'off') as archives
    from server
) sample

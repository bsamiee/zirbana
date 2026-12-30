, server as materialized (
    select statement_timestamp() as time, statement_timestamp() - current_setting('deadlock_timeout')::interval as deadlock_time,
           pg_has_role('pg_read_all_stats', 'USAGE') as has_monitor_privileges, pg_is_in_recovery() as is_standby, pg_last_wal_replay_lsn() as replay_lsn,
           case when pg_is_in_recovery() then greatest(pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn()) else pg_current_wal_lsn() end as current_lsn
), client as (
    select session.* from session, server where status ->> 'backend_type' = 'client backend' and has_monitor_privileges
), backend as (
    select database, role, status, count(*) from session where database is not null group by 1, 2, 3
), connection(role) as (
    select role from session where coalesce(status ->> 'backend_type' = 'client backend', role = session_user) union all select session_user
), exhausted_role as (
    select rolname, rolconnlimit from pg_catalog.pg_roles join connection on role = rolname where not rolsuper group by rolname, rolconnlimit having rolconnlimit between 0 and count(*)
), lock_wait as materialized (
    select pid, waitstart from pg_catalog.pg_locks
    where (not (select has_monitor_privileges from server)
           or exists (select from session, server where status ->> 'wait_event_type' = 'Lock' and statement_duration > extract(epoch from time - deadlock_time)))
    and waitstart < (select deadlock_time from server)
    order by waitstart limit 1
), wal_sender as (
    select pid, nullif(application_name, '') as application, case when state is not null then json_object(
               'client': coalesce(host(client_addr), 'unix'), 'state': state, 'sync_state': sync_state,
               'write_lag': extract(epoch from write_lag), 'flush_lag': extract(epoch from flush_lag), 'replay_lag': extract(epoch from replay_lag),
               'replay_lag_bytes': pg_wal_lsn_diff(greatest(current_lsn, sender.replay_lsn), sender.replay_lsn)) end as status
    from pg_catalog.pg_stat_replication sender, server
), maintenance(command) as (
    select coalesce(command, 'REPACK') from pg_catalog.pg_stat_progress_repack
    union all select concat_ws(' ', 'VACUUM', mode, 'by ' || started_by) from pg_catalog.pg_stat_progress_vacuum
    union all select 'ANALYZE' from pg_catalog.pg_stat_progress_analyze
    union all select 'CREATE INDEX' from pg_catalog.pg_stat_progress_create_index
    union all select 'BASE_BACKUP' from pg_catalog.pg_stat_progress_basebackup
), oldest as (
    select (select row_to_json(client) from client where transaction_duration > 0 order by transaction_duration desc limit 1) as transaction,
           (select row_to_json(client) from client where statement_duration > 0 order by statement_duration desc limit 1) as statement
    from server where has_monitor_privileges
), prepared_transaction as (
    select gid as name, database, extract(epoch from time - prepared) as duration from pg_catalog.pg_prepared_xacts, server
), standby as (
    select status as receiver, is_disconnected and not exists (select from pg_catalog.pg_settings where name = 'primary_conninfo' and setting = '') as is_disconnected,
           coalesce(case when pg_is_in_recovery() then pg_get_wal_replay_pause_state() = 'paused' end, false) as is_paused,
           pg_wal_lsn_diff(current_lsn, replay_lsn) as replay_backlog_bytes,
           case when commit_time > time or current_lsn = replay_lsn and not is_disconnected then 0 else extract(epoch from time - commit_time) end as replay_delay
    from server left join (select coalesce(status, 'unknown') as status from pg_catalog.pg_stat_wal_receiver) receiver on true
    cross join lateral (select coalesce(status in ('stopped', 'starting', 'connecting', 'stopping'), true) as is_disconnected, pg_last_xact_replay_timestamp() as commit_time) replay
    where is_standby
), replication_slot as (
    select slot_name as name,
           case when invalidation_reason is not null then json_object('invalid': invalidation_reason)
                else to_json(case when active then 'active' when synced and is_standby then 'synced' else 'inactive' end) end as state,
           case when not active then extract(epoch from time - inactive_since) end as inactive_duration,
           case when wal_status <> 'lost' then pg_wal_lsn_diff(greatest(current_lsn, restart_lsn), restart_lsn) end as retained_wal_bytes,
           case when safe_wal_size is not null then greatest(safe_wal_size, 0) end as safe_wal_bytes
    from pg_catalog.pg_replication_slots, server
), database as (
    select datname, stats_reset as reset, xact_commit as commits, xact_rollback as rollbacks, blks_read as blocks_read, blks_hit as blocks_hit, deadlocks, temp_bytes,
           transaction_age, multixact_age, nears_wraparound
    from pg_catalog.pg_stat_database join pg_catalog.pg_database using (datname)
    cross join lateral (select greatest(age(datfrozenxid), 0) as transaction_age, mxid_age(datminmxid) as multixact_age) ages
    cross join lateral (select transaction_age > greatest(current_setting('vacuum_failsafe_age')::bigint, 1.05 * current_setting('autovacuum_freeze_max_age')::bigint)
        or multixact_age > greatest(current_setting('vacuum_multixact_failsafe_age')::bigint, 1.05 * current_setting('autovacuum_multixact_freeze_max_age')::bigint) as nears_wraparound) failsafe
    where datconnlimit <> -2 and (not datistemplate or nears_wraparound)
)
select row_to_json(sample) from (
    select time, current_setting('server_version_num')::integer as version, current_setting('max_connections')::integer as max_connections,
           current_setting('superuser_reserved_connections')::integer + current_setting('reserved_connections')::integer as reserved_connections,
           array(select row_to_json(backend) from backend order by database, role, status) as backends,
           (select coalesce(json_object_agg(rolname, rolconnlimit), '{}') from exhausted_role) as exhausted_roles,
           (select row_to_json(oldest) from oldest) as oldest,
           (select json_object('duration': extract(epoch from time - min(waitstart)), 'blockers': count(distinct blocker), 'has_prepared_blocker': bool_or(blocker = 0),
                               'blocker': (array_agg(row_to_json(session) order by transaction_duration desc nulls last))[1])
            from lock_wait cross join lateral unnest(pg_blocking_pids(lock_wait.pid)) blocker left join session on session.pid = blocker having count(*) > 0) as oldest_lock_wait,
           array(select row_to_json(prepared_transaction) from prepared_transaction order by duration desc) as prepared_transactions,
           array(select row_to_json(wal_sender) from wal_sender order by application, pid) as wal_senders,
           (select row_to_json(standby) from standby) as standby,
           array(select row_to_json(replication_slot) from replication_slot order by name) as replication_slots,
           array(select command from maintenance order by command) as maintenance,
           array(select name from pg_catalog.pg_settings where pending_restart order by name) as pending_restart,
           (select coalesce(json_object_agg(datname, to_jsonb(database) - 'datname'), '{}') from database) as databases,
           (select json_object('failures': sum(checksum_failures), 'last_failure': max(checksum_last_failure),
                               'databases': coalesce(json_agg(coalesce(datname, 'shared catalogs') order by datname) filter (where checksum_failures > 0), '[]'))
            from pg_catalog.pg_stat_database having sum(checksum_failures) is not null) as checksums,
           (select coalesce(json_object_agg(locktype, json_object('waits': waits, 'wait_duration': wait_time / 1000, 'fastpath_exceeded': fastpath_exceeded, 'reset': stats_reset)), '{}')
            from pg_catalog.pg_stat_lock) as locks,
           (select json_object('scheduled': num_timed, 'requested': num_requested, 'reset': stats_reset) from pg_catalog.pg_stat_checkpointer) as checkpoints,
           (select json_object('records': wal_records, 'bytes': wal_bytes, 'full_page_images': wal_fpi, 'buffers_full': wal_buffers_full, 'reset': stats_reset) from pg_catalog.pg_stat_wal) as wal,
           (select json_object('archived': archived_count, 'failed': failed_count, 'last_archive': last_archived_time, 'last_failure': last_failed_time, 'reset': stats_reset)
            from pg_catalog.pg_stat_archiver where current_setting('archive_mode') <> 'off') as archiver
    from server
) sample

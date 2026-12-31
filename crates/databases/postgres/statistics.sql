server as materialized (
    select statement_timestamp() as time, statement_timestamp() - current_setting('deadlock_timeout')::interval as deadlock_time,
           current_setting('max_connections')::integer as max_connections,
           current_setting('superuser_reserved_connections')::integer + current_setting('reserved_connections')::integer as reserved_connections,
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
), awaited as materialized (
    select pid, waitstart from pg_catalog.pg_locks
    where (not (select has_monitor_privileges from server)
           or exists (select from session, server where status ->> 'wait_event_type' = 'Lock' and statement_duration > extract(epoch from time - deadlock_time)))
    and waitstart < (select deadlock_time from server)
    order by waitstart limit 1
), lock_wait as (
    select extract(epoch from time - waitstart) as duration, count(distinct blocking.pid) as blockers,
           (array_agg(row_to_json(session) order by transaction_duration desc nulls last))[1] as blocker
    from server, awaited cross join lateral unnest(pg_blocking_pids(awaited.pid)) blocking(pid) left join session on session.pid = blocking.pid group by time, waitstart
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
), known_maintenance(command) as (
    select unnest(array['ANALYZE', 'BASE_BACKUP', 'CLUSTER', 'CREATE INDEX', 'REPACK', 'VACUUM FULL']) from server where has_monitor_privileges
    union all select concat_ws(' ', 'VACUUM', mode, 'by', cause) from server, unnest(array['normal', 'aggressive', 'failsafe']) mode, unnest(array['manual', 'autovacuum', 'autovacuum_wraparound']) cause
    where has_monitor_privileges
), oldest as (
    select (select row_to_json(client) from client where transaction_duration > 0 order by transaction_duration desc limit 1) as transaction,
           (select row_to_json(client) from client where statement_duration > 0 order by statement_duration desc limit 1) as statement
    from server where has_monitor_privileges
), prepared_transaction as (
    select gid as name, database, extract(epoch from time - prepared) as duration from pg_catalog.pg_prepared_xacts, server
), standby as (
    select status as receiver, is_disconnected and not exists (select from pg_catalog.pg_settings where name = 'primary_conninfo' and setting = '') as is_disconnected,
           pg_get_wal_replay_pause_state() = 'paused' as is_paused, pg_wal_lsn_diff(current_lsn, replay_lsn) as replay_backlog_bytes,
           case when commit_time > time or current_lsn = replay_lsn and not is_disconnected then 0.0 else extract(epoch from time - commit_time) end as replay_delay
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
    select datname, transaction_age, multixact_age, nears_wraparound from pg_catalog.pg_database
    cross join lateral (select greatest(age(datfrozenxid), 0) as transaction_age, mxid_age(datminmxid) as multixact_age) ages
    cross join lateral (select transaction_age > greatest(current_setting('vacuum_failsafe_age')::bigint, 1.05 * current_setting('autovacuum_freeze_max_age')::bigint)
        or multixact_age > greatest(current_setting('vacuum_multixact_failsafe_age')::bigint, 1.05 * current_setting('autovacuum_multixact_freeze_max_age')::bigint) as nears_wraparound) failsafe
    where datconnlimit <> -2 and (not datistemplate or nears_wraparound)
), reading as (
    select counter.* from counter join database on attributes ->> 'db.namespace' = datname
    union all select null, jsonb_build_object('db.namespace', datname), metric.* from database cross join lateral (values
        ('postgresql.database.transaction_age', '{transaction}', 'gauge', transaction_age), ('postgresql.database.multixact_age', '{multixact}', 'gauge', multixact_age)) metric
    union all select null, '{}', metric.* from server left join lock_wait on true left join standby on true left join oldest on true cross join lateral (values
        ('postgresql.connection.max', '{connection}', 'gauge', max_connections::numeric),
        ('postgresql.connection.reserved', '{connection}', 'gauge', reserved_connections),
        ('postgresql.role.connection_limit_reached', '{role}', 'up_down_counter', (select count(*) from exhausted_role)),
        ('postgresql.lock.max_wait_duration', 's', 'gauge', coalesce(lock_wait.duration, 0.0)),
        ('postgresql.lock.blocker.count', '{backend}', 'up_down_counter', coalesce(blockers, 0)),
        ('postgresql.lock.blocker.max_transaction_duration', 's', 'gauge', case when has_monitor_privileges then coalesce((blocker ->> 'transaction_duration')::numeric, 0.0) end),
        ('postgresql.transaction.max_duration', 's', 'gauge', case when has_monitor_privileges then coalesce((transaction ->> 'transaction_duration')::numeric, 0.0) end),
        ('postgresql.statement.max_duration', 's', 'gauge', case when has_monitor_privileges then coalesce((statement ->> 'statement_duration')::numeric, 0.0) end),
        ('postgresql.prepared_transaction.count', '{transaction}', 'up_down_counter', (select count(*) from prepared_transaction)),
        ('postgresql.prepared_transaction.max_duration', 's', 'gauge', (select coalesce(max(duration), 0.0) from prepared_transaction)),
        ('postgresql.setting.pending_restart', '{setting}', 'up_down_counter', (select count(*) from pg_catalog.pg_settings where pending_restart)),
        ('postgresql.wal.replay_backlog', 'By', 'gauge', replay_backlog_bytes),
        ('postgresql.wal.replay_delay', 's', 'gauge', replay_delay),
        ('postgresql.wal.replay_paused', '1', 'gauge', is_paused::integer)) metric
    union all select null, jsonb_build_object('postgresql.replication.slot.name', slot.name), metric.* from replication_slot slot cross join lateral (values
        ('postgresql.replication.slot.retained_wal', 'By', 'gauge', retained_wal_bytes),
        ('postgresql.replication.slot.safe_wal', 'By', 'gauge', safe_wal_bytes),
        ('postgresql.replication.slot.inactive_duration', 's', 'gauge', case when state #>> '{}' = 'active' then 0.0 else inactive_duration end)) metric
    union all select null, consumer || delayed, metric.name, unit, 'gauge', value from (
        select distinct on (client, application) status, jsonb_strip_nulls(jsonb_build_object('replication_client', client, 'postgresql.application_name', application)) as consumer,
               (status ->> 'replay_lag_bytes')::numeric as bytes
        from wal_sender cross join lateral (select status ->> 'client') sender(client) where status is not null order by client, application, (status ->> 'replay_lag_bytes')::numeric desc nulls last
    ) sender cross join lateral (values ('{}'::jsonb, 'postgresql.replication.data_delay', 'By', bytes),
        ('{"operation": "write"}', 'postgresql.wal.delay', 's', coalesce((status ->> 'write_lag')::numeric, case bytes when 0 then 0.0 end)),
        ('{"operation": "flush"}', 'postgresql.wal.delay', 's', coalesce((status ->> 'flush_lag')::numeric, case bytes when 0 then 0.0 end)),
        ('{"operation": "replay"}', 'postgresql.wal.delay', 's', coalesce((status ->> 'replay_lag')::numeric, case bytes when 0 then 0.0 end))) metric(delayed, name, unit, value)
    union all select null, jsonb_build_object('postgresql.maintenance.command', command), 'postgresql.maintenance.count', '{operation}', 'up_down_counter', count(running)
    from known_maintenance full join (select command, true as running from maintenance) running using (command) group by command
    union all select stats_reset, '{}', metric.* from pg_catalog.pg_stat_wal cross join lateral (values
        ('postgresql.wal.records', '{record}', 'counter', wal_records), ('postgresql.wal.io', 'By', 'counter', wal_bytes),
        ('postgresql.wal.full_page_images', '{image}', 'counter', wal_fpi), ('postgresql.wal.buffers_full', '{event}', 'counter', wal_buffers_full)) metric
    union all select stats_reset, '{}', metric.* from server, pg_catalog.pg_stat_archiver cross join lateral (values
        ('postgresql.archiver.archived', '{segment}', 'counter', archived_count), ('postgresql.archiver.failed', '{attempt}', 'counter', failed_count),
        ('postgresql.archiver.last_failure.age', 's', 'gauge', extract(epoch from statement_timestamp() - last_failed_time))) metric where current_setting('archive_mode') <> 'off'
    union all select stats_reset, jsonb_build_object('type', type), 'postgresql.bgwriter.checkpoint.count', '{checkpoint}', 'counter', value
    from pg_catalog.pg_stat_checkpointer cross join lateral (values ('scheduled', num_timed), ('requested', num_requested)) checkpoint(type, value)
    union all select stats_reset, jsonb_build_object('lock_type', locktype), metric.* from pg_catalog.pg_stat_lock cross join lateral (values
        ('postgresql.lock.waits', '{wait}', 'counter', waits), ('postgresql.lock.wait_time', 's', 'counter', wait_time::numeric / 1000),
        ('postgresql.lock.fastpath_exceeded', '{lock}', 'counter', fastpath_exceeded)) metric
)
select row_to_json(sample) from (
    select time, current_setting('server_version_num')::integer as version, max_connections, reserved_connections,
           array(select row_to_json(backend) from backend order by database, role, status) as backends,
           (select coalesce(json_object_agg(rolname, rolconnlimit), '{}') from exhausted_role) as exhausted_roles,
           (select row_to_json(oldest) from oldest) as oldest,
           (select row_to_json(lock_wait) from lock_wait) as oldest_lock_wait,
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
           (select json_object('succeeded': last_archived_time, 'failed': last_failed_time) from pg_catalog.pg_stat_archiver where current_setting('archive_mode') <> 'off') as archiver,
           array(select row_to_json(reading) from reading where value is not null) as readings
    from server
) sample

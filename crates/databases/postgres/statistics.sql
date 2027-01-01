with server as materialized (
    select statement_timestamp() as time, settings.*, greatest(max_connections - reserved_connections, 0) as available_connections, pg_is_in_recovery() as is_standby,
           pg_last_wal_replay_lsn() as replay_lsn, case when pg_is_in_recovery() then greatest(pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn()) else pg_current_wal_lsn() end as current_lsn,
           case when pg_has_role('pg_read_all_stats', 'USAGE') then 0 end as zero
    from (select max(setting::integer) filter (where name = 'max_connections') as max_connections, sum(setting::integer) filter (where name like '%reserved_connections') as reserved_connections,
                 coalesce(array_agg(name order by name) filter (where pending_restart), '{}') as pending_restart, coalesce(bool_or(name = 'primary_conninfo' and setting = ''), false) as lacks_writer
          from pg_settings) settings
), backend as (
    select database, role, status, count(*) from session where database is not null group by database, role, status
), client as (
    select * from session where status ->> 'backend_type' = 'client backend'
), exhausted_role(role, "limit") as (
    select rolname, rolconnlimit from pg_roles join (select role from client union all select session_user) connection on role = rolname
    where not rolsuper group by rolname, rolconnlimit having rolconnlimit between 0 and count(*)
), oldest as (
    select (array_agg(row_to_json(client) order by transaction_duration desc) filter (where transaction_duration > 0))[1] as transaction,
           (array_agg(row_to_json(client) order by statement_duration desc) filter (where statement_duration > 0))[1] as statement
    from client having (select zero from server) = 0
), lock_wait as (
    select extract(epoch from time - waitstart) as duration, count(distinct blocking.pid) as blockers, (array_agg(row_to_json(session) order by transaction_duration desc nulls last))[1] as blocker
    from server cross join lateral (
        select pid, waitstart from pg_locks where waitstart < time - current_setting('deadlock_timeout')::interval
        and exists (select from session where status is null or status ->> 'wait_event_type' = 'Lock') order by waitstart limit 1
    ) awaited cross join lateral unnest(pg_blocking_pids(awaited.pid)) blocking(pid) left join session on session.pid = blocking.pid group by time, waitstart
), prepared_transaction as (
    select gid as name, database, extract(epoch from time - prepared) as duration from pg_prepared_xacts, server
), maintenance(command) as (
    select coalesce(command, 'REPACK') from pg_stat_progress_repack
    union all select concat_ws(' ', 'VACUUM', mode, 'by ' || started_by) from pg_stat_progress_vacuum
    union all select 'ANALYZE' from pg_stat_progress_analyze
    union all select 'CREATE INDEX' from pg_stat_progress_create_index
    union all select 'BASE_BACKUP' from pg_stat_progress_basebackup
), wal_sender as (
    select pid, nullif(application_name, '') as application, case when state is not null then coalesce(host(client_addr), 'unix') end as client, coalesce(state, 'unknown') as state, sync_state,
           replay_lag_bytes, coalesce(extract(epoch from write_lag), caught_up) as write_lag, coalesce(extract(epoch from flush_lag), caught_up) as flush_lag,
           coalesce(extract(epoch from replay_lag), caught_up) as replay_lag
    from server, pg_stat_replication sender cross join pg_wal_lsn_diff(greatest(current_lsn, sender.replay_lsn), sender.replay_lsn) replay_lag_bytes
    cross join lateral (select case replay_lag_bytes when 0 then 0.0 end) delay(caught_up)
), replication_slot as (
    select slot_name as name, kind, case kind when 'invalid' then json_object(kind: invalidation_reason) else to_json(kind) end as state,
           case when not active then extract(epoch from time - inactive_since) end as inactive_duration,
           case when wal_status <> 'lost' then pg_wal_lsn_diff(greatest(current_lsn, restart_lsn), restart_lsn) end as retained_wal_bytes,
           case when safe_wal_size is not null then greatest(safe_wal_size, 0) end as safe_wal_bytes
    from server, pg_replication_slots cross join lateral (
        select case when invalidation_reason is not null then 'invalid' when active then 'active' when synced and is_standby then 'synced' else 'inactive' end) observed(kind)
), standby as (
    select status as receiver, pg_get_wal_replay_pause_state() = 'paused' as is_paused, is_disconnected, pg_wal_lsn_diff(current_lsn, replay_lsn) as replay_backlog_bytes,
           case when commit_time > time or current_lsn = replay_lsn and not is_disconnected then 0 else extract(epoch from time - commit_time) end as replay_delay
    from server cross join pg_last_xact_replay_timestamp() commit_time left join (select coalesce(status, 'unknown') as status from pg_stat_wal_receiver) receiver on true
    cross join lateral (select coalesce(status in ('stopped', 'starting', 'connecting', 'stopping'), not lacks_writer)) connection(is_disconnected) where is_standby
), database as (
    select datname as database, transaction_age, multixact_age, nears_wraparound from pg_database
    cross join lateral (select greatest(age(datfrozenxid), 0) as transaction_age, mxid_age(datminmxid) as multixact_age) ages
    cross join lateral (select transaction_age > greatest(current_setting('vacuum_failsafe_age')::bigint, 1.05 * current_setting('autovacuum_freeze_max_age')::bigint)
        or multixact_age > greatest(current_setting('vacuum_multixact_failsafe_age')::bigint, 1.05 * current_setting('autovacuum_multixact_freeze_max_age')::bigint) as nears_wraparound) failsafe
    where datconnlimit <> -2 and (not datistemplate or nears_wraparound)
), problem(place, size, kind, detail) as (
    select 1, null::numeric, 'damaged_pages', json_object('failures': sum(checksum_failures), 'databases': json_arrayagg(coalesce(datname, 'shared catalogs') order by datname))
    from pg_stat_database where checksum_failures > 0 having count(*) > 0
    union all select 2, transaction_age, 'wraparound', row_to_json(aged) from database aged where nears_wraparound
    union all (select 3, count, 'connection_limit', json_object('role': role, 'state': status ->> 'state', 'count': count) from server, backend
               where status ->> 'backend_type' = 'client backend' and available_connections <= (select count(*) from client) order by count desc limit 1)
    union all select 4, null, 'role_connection_limit', row_to_json(exhausted_role) from exhausted_role
    union all select 5, null, 'lock_wait', row_to_json(lock_wait) from lock_wait
    union all select 6, null, 'archiving', json_object('failed': last_failed_time, 'succeeded': last_archived_time) from pg_stat_archiver
    where current_setting('archive_mode') <> 'off' and last_failed_time > coalesce(last_archived_time, '-infinity')
    union all select 7, null, 'replay', row_to_json(standby) from standby where is_disconnected or is_paused
    union all select 8, retained_wal_bytes, 'replication_slot', row_to_json(slot) from replication_slot slot where kind in ('inactive', 'invalid') or safe_wal_bytes = 0
), reading as (
    select database_reading.* from database_reading join database on attributes ->> 'db.namespace' = database
    union all select null, jsonb_build_object('db.namespace', database.database, key, state), name, '{process}', 'up_down_counter', coalesce(sum(count), zero)::numeric
    from server cross join database cross join (values ('postgresql.backends', 'postgresql.backend.state', 'state',
            array['starting', 'active', 'idle', 'idle in transaction', 'idle in transaction (aborted)', 'fastpath function call', 'disabled', 'unknown']),
        ('postgresql.backend.waits', 'postgresql.backend.wait_event.type', 'wait_event_type', array['none', 'unknown'] || array(select distinct type from pg_wait_events))
    ) metric(name, key, field, states) cross join lateral unnest(states) state
    left join backend on backend.database = database.database and coalesce(status ->> field, case when status is null then 'unknown' else 'none' end) = state
    group by database.database, name, key, state, zero
    union all select null, jsonb_build_object('postgresql.wal_sender.state', known.state), 'postgresql.wal_sender.count', '{process}', 'up_down_counter', coalesce(nullif(count(pid), 0), zero)
    from server cross join unnest(array['startup', 'backup', 'catchup', 'streaming', 'stopping', 'unknown']) known(state) left join wal_sender using (state) group by known.state, zero
    union all select null, jsonb_build_object('postgresql.wal_receiver.state', state), 'postgresql.wal_receiver.count', '{process}', 'up_down_counter', (receiver is not distinct from state)::integer
    from standby cross join unnest(array['starting', 'connecting', 'streaming', 'waiting', 'restarting', 'stopping', 'stopped', 'unknown']) state
    union all select null, jsonb_build_object('postgresql.replication.slot.state', known.kind), 'postgresql.replication.slot.count', '{slot}', 'up_down_counter', count(name)
    from unnest(array['active', 'synced', 'inactive', 'invalid']) known(kind) left join replication_slot using (kind) group by known.kind
    union all select null, jsonb_build_object('postgresql.maintenance.command', command), 'postgresql.maintenance.count', '{operation}', 'up_down_counter', count(running) from (
        select unnest(array['ANALYZE', 'BASE_BACKUP', 'CLUSTER', 'CREATE INDEX', 'REPACK', 'VACUUM FULL'] || array(select concat_ws(' ', 'VACUUM', mode, 'by', started_by)
            from unnest(array['normal', 'aggressive', 'failsafe']) mode, unnest(array['manual', 'autovacuum', 'autovacuum_wraparound']) started_by)) from server where zero = 0
    ) known(command) full join (select command, true as running from maintenance) running using (command) group by command
    union all select null, '{}', metric.* from server left join lock_wait on true left join standby on true left join oldest on true cross join lateral (values
        ('postgresql.connection.max', '{connection}', 'gauge', max_connections::numeric),
        ('postgresql.connection.reserved', '{connection}', 'gauge', reserved_connections),
        ('postgresql.role.connection_limit_reached', '{role}', 'up_down_counter', (select count(*) from exhausted_role)),
        ('postgresql.lock.max_wait_duration', 's', 'gauge', coalesce(lock_wait.duration, 0)),
        ('postgresql.lock.blocker.count', '{backend}', 'up_down_counter', coalesce(blockers, 0)),
        ('postgresql.lock.blocker.max_transaction_duration', 's', 'gauge', coalesce((blocker ->> 'transaction_duration')::numeric, zero)),
        ('postgresql.transaction.max_duration', 's', 'gauge', coalesce((transaction ->> 'transaction_duration')::numeric, zero)),
        ('postgresql.statement.max_duration', 's', 'gauge', coalesce((statement ->> 'statement_duration')::numeric, zero)),
        ('postgresql.prepared_transaction.count', '{transaction}', 'up_down_counter', (select count(*) from prepared_transaction)),
        ('postgresql.prepared_transaction.max_duration', 's', 'gauge', (select coalesce(max(duration), 0) from prepared_transaction)),
        ('postgresql.setting.pending_restart', '{setting}', 'up_down_counter', cardinality(pending_restart)),
        ('postgresql.wal.replay_backlog', 'By', 'gauge', replay_backlog_bytes),
        ('postgresql.wal.replay_delay', 's', 'gauge', replay_delay),
        ('postgresql.wal.replay_paused', '1', 'gauge', is_paused::integer)) metric
    union all select null, jsonb_build_object('postgresql.replication.slot.name', slot.name), metric.* from replication_slot slot cross join lateral (values
        ('postgresql.replication.slot.retained_wal', 'By', 'gauge', retained_wal_bytes), ('postgresql.replication.slot.safe_wal', 'By', 'gauge', safe_wal_bytes),
        ('postgresql.replication.slot.inactive_duration', 's', 'gauge', case kind when 'active' then 0 else inactive_duration end)) metric
    union all select null, jsonb_strip_nulls(jsonb_build_object('replication_client', client, 'postgresql.application_name', application, 'operation', operation)), name, unit, 'gauge', max(value)
    from wal_sender cross join lateral (values (null, 'postgresql.replication.data_delay', 'By', replay_lag_bytes), ('write', 'postgresql.wal.delay', 's', write_lag),
        ('flush', 'postgresql.wal.delay', 's', flush_lag), ('replay', 'postgresql.wal.delay', 's', replay_lag)) metric(operation, name, unit, value)
    where client is not null group by client, application, operation, name, unit
    union all select stats_reset, '{}', metric.* from pg_stat_wal cross join lateral (values
        ('postgresql.wal.records', '{record}', 'counter', wal_records), ('postgresql.wal.io', 'By', 'counter', wal_bytes),
        ('postgresql.wal.full_page_images', '{image}', 'counter', wal_fpi), ('postgresql.wal.buffers_full', '{event}', 'counter', wal_buffers_full)) metric
    union all select stats_reset, '{}', metric.* from pg_stat_archiver cross join lateral (values
        ('postgresql.archiver.archived', '{segment}', 'counter', archived_count), ('postgresql.archiver.failed', '{attempt}', 'counter', failed_count),
        ('postgresql.archiver.last_failure.age', 's', 'gauge', extract(epoch from statement_timestamp() - last_failed_time))) metric where current_setting('archive_mode') <> 'off'
    union all select stats_reset, jsonb_build_object('type', type), 'postgresql.bgwriter.checkpoint.count', '{checkpoint}', 'counter', value
    from pg_stat_checkpointer cross join lateral (values ('scheduled', num_timed), ('requested', num_requested)) checkpoint(type, value)
    union all select stats_reset, jsonb_build_object('lock_type', locktype), metric.* from pg_stat_lock cross join lateral (values
        ('postgresql.lock.waits', '{wait}', 'counter', waits), ('postgresql.lock.wait_time', 's', 'counter', wait_time::numeric / 1000),
        ('postgresql.lock.fastpath_exceeded', '{lock}', 'counter', fastpath_exceeded)) metric
)
select json_object('time': time, 'version': current_setting('server_version_num')::integer, 'available_connections': available_connections, 'pending_restart': pending_restart,
    'backends': array(select row_to_json(backend) from backend order by database, role, status),
    'oldest': (select row_to_json(oldest) from oldest),
    'prepared_transactions': array(select row_to_json(prepared_transaction) from prepared_transaction order by duration desc),
    'wal_senders': array(select json_object('pid': pid, 'application': application, 'status': case when client is not null then row_to_json(wal_sender) end) from wal_sender order by application, pid),
    'standby': (select row_to_json(standby) from standby),
    'maintenance': (select coalesce(json_object_agg(command, count), '{}') from (select command, count(*) from maintenance group by command) running),
    'problems': array(select json_object(kind: detail) from problem order by place, size desc nulls last),
    'readings': array(select row_to_json(reading) from reading where value is not null))
from server

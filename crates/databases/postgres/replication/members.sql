with startup as materialized (
    select exists (select from pg_catalog.pg_stat_activity where backend_type = 'startup' and wait_event in ('RecoveryWalStream', 'RecoveryRetrieveRetryInterval')) as awaits_wal
), receiver as materialized (
    select awaits_wal, status, received_tli, latest_end_lsn,
           case when last_msg_send_time <> last_msg_receipt_time then latest_end_time else pg_last_xact_replay_timestamp() end as latest_end_time,
           case when status = 'streaming' and last_msg_receipt_time > statement_timestamp() - 2 * current_setting('wal_receiver_timeout')::interval then statement_timestamp()
                else (pg_stat_file('last_position.json', true)).modification end as heard_at
    from startup left join pg_catalog.pg_stat_wal_receiver on true
), receiving as materialized (
    select receiver.*, pg_last_wal_receive_lsn() as received_lsn, case when not pg_is_in_recovery() then pg_current_wal_flush_lsn() end as flushed_lsn from receiver
), wal as materialized (
    select receiving.*, last_replayed_end_lsn as replayed_lsn, pause_state <> 'not paused' as is_paused,
           coalesce(greatest(received_tli, last_replayed_tli), (pg_split_walfile_name(pg_walfile_name(flushed_lsn))).timeline_id) as timeline
    from receiving left join pg_catalog.pg_stat_recovery on true
), history as materialized (
    select newest, fork[1]::bigint as ended, fork[2]::pg_lsn as lsn, lead(fork[1]::bigint, 1, newest) over (partition by newest order by fork[1]::bigint) as successor
    from pg_ls_waldir() file cross join lateral (select ('0x' || left(file.name, 8))::bigint as newest where file.name ~ '^[0-9A-F]{8}\.history$') named
    cross join lateral regexp_matches(pg_read_file('pg_wal/' || file.name, true), '^\s*(\d+)\t([0-9A-F]+/[0-9A-F]+)', 'gn') fork
), lineage as materialized (
    select history.* from history, wal where newest = (select max(newest) from history where timeline in (newest, ended))
)
select jsonb_build_object(
    'time', statement_timestamp(),
    'name', nullif(current_setting('primary_slot_name'), ''),
    'position', concat_ws('-', system_identifier, timeline,
        case when replayed_lsn is null then flushed_lsn when awaits_wal then replayed_lsn
             else greatest(replayed_lsn, least(received_lsn, (select lsn from lineage where ended = timeline))) end),
    'ancestors', (select coalesce(jsonb_object_agg(ended, lsn), '{}') from lineage where ended < timeline),
    'successors', (select coalesce(jsonb_object_agg(successor, lsn), '{}') from lineage where ended >= timeline),
    'limits', (select jsonb_object_agg(name, setting::bigint) from pg_catalog.pg_settings
               where name in ('max_connections', 'max_locks_per_transaction', 'max_prepared_transactions', 'max_wal_senders', 'max_worker_processes')),
    'is_held', exists (select from pg_catalog.pg_locks where locktype = 'advisory' and objsubid = 1 and pid <> pg_backend_pid() and granted
                       and database = (select oid from pg_catalog.pg_database where datname = current_database())
                       and classid::bigint << 32 | objid::bigint = hashtextextended('writer', 0)),
    'last_positions', (select coalesce(jsonb_agg(jsonb_build_object('position', position, 'observed', observed)), '[]') from (
        select concat_ws('-', system_identifier, timeline, coalesce(flushed_lsn, latest_end_lsn)), case when replayed_lsn is null then statement_timestamp() else latest_end_time end
        union all select saved ->> 'position', (saved ->> 'observed')::timestamptz
        from pg_read_file('last_position.json', true) content cross join lateral (select content::jsonb where pg_input_is_valid(content, 'jsonb')) valid(saved)
    ) known(position, observed) where position ~ '/' and observed is not null),
    'role', case when replayed_lsn is not null then jsonb_build_object('standby', jsonb_build_object(
        'receiver', status, 'received', received_lsn, 'replayed', replayed_lsn, 'awaits_wal', awaits_wal, 'is_paused', is_paused, 'heard_at', heard_at))
    else jsonb_build_object('writer', jsonb_build_object(
        'archived', case when current_setting('archive_mode') <> 'off' then least(flushed_lsn, (select restart_lsn from pg_catalog.pg_replication_slots where slot_name = 'unarchived_wal'),
            (select min((substr(name, 9, 8) || '/' || substr(name, 23, 2) || '000000')::pg_lsn) from pg_ls_archive_statusdir() where name ~ '^[0-9A-F]{24}\.ready$')) end,
        'oldest', (select min((substr(name, 9, 8) || '/' || substr(name, 23, 2) || '000000')::pg_lsn) from pg_ls_waldir() where name ~ '^[0-9A-F]{24}$'),
        'slots', (select coalesce(jsonb_object_agg(slot_name, case when invalidation_reason is null then restart_lsn end), '{}') from pg_catalog.pg_replication_slots where slot_type = 'physical'))) end)
from wal, pg_control_system()

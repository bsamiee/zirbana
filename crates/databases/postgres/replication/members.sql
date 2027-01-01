with startup as materialized (
    select exists (select from pg_stat_activity where backend_type = 'startup' and wait_event in ('RecoveryWalStream', 'RecoveryRetrieveRetryInterval')) as awaits_wal
), receiver as materialized (
    select awaits_wal, status, received_tli, latest_end_lsn, case when last_msg_send_time <> last_msg_receipt_time then latest_end_time else pg_last_xact_replay_timestamp() end as latest_end_time,
           case when status = 'streaming' and last_msg_receipt_time > statement_timestamp() - 2 * current_setting('wal_receiver_timeout')::interval then statement_timestamp()
                else (pg_stat_file('last_position.json', true)).modification end as heard_at,
           pg_last_wal_receive_lsn() as received_lsn, case when not pg_is_in_recovery() then pg_current_wal_flush_lsn() end as flushed_lsn
    from startup left join pg_stat_wal_receiver on true
), wal as materialized (
    select receiver.*, last_replayed_end_lsn as replayed_lsn, pause_state <> 'not paused' as is_paused,
           coalesce(greatest(received_tli, last_replayed_tli), (pg_split_walfile_name(pg_walfile_name(flushed_lsn))).timeline_id) as timeline
    from receiver left join pg_stat_recovery on true
), history as materialized (
    select newest, fork[1]::bigint as ended, lead(fork[1]::bigint, 1, newest) over (partition by newest order by fork[1]::bigint) as successor, fork[2]::pg_lsn as lsn
    from pg_ls_waldir() file cross join lateral (select ('0x' || left(file.name, 8))::bigint where file.name ~ '^[0-9A-F]{8}\.history$') named(newest)
    cross join regexp_matches(pg_read_file('pg_wal/' || file.name, true), '^\s*(\d+)\t([0-9A-F]+/[0-9A-F]+)', 'gn') fork
), fork as materialized (
    select ended, successor, lsn, ended < timeline as is_ancestor from history, wal where newest = (select max(newest) from history where timeline in (newest, ended))
)
select json_object(
    'time': statement_timestamp(),
    'name': nullif(current_setting('primary_slot_name'), ''),
    'position': concat_ws('-', system_identifier, timeline, case when replayed_lsn is null then flushed_lsn when awaits_wal then replayed_lsn
                                                                 else greatest(replayed_lsn, least(received_lsn, (select lsn from fork where ended = timeline))) end),
    'ancestors': (select coalesce(json_object_agg(ended, lsn) filter (where is_ancestor), '{}') from fork),
    'successors': (select coalesce(json_object_agg(successor, lsn) filter (where not is_ancestor), '{}') from fork),
    'limits': (select json_objectagg(name: current_setting(name)::bigint)
               from unnest(array['max_connections', 'max_locks_per_transaction', 'max_prepared_transactions', 'max_wal_senders', 'max_worker_processes']) name),
    'is_held': exists (select from pg_locks where locktype = 'advisory' and objsubid = 1 and pid <> pg_backend_pid() and granted
                       and database = current_database()::regdatabase and classid::bigint << 32 | objid::bigint = hashtextextended('writer', 0)),
    'last_positions': array(select json_object('position': position, 'observed': observed) from (
        select concat_ws('-', system_identifier, timeline, coalesce(flushed_lsn, latest_end_lsn)), case when replayed_lsn is null then statement_timestamp() else latest_end_time end
        union all select saved ->> 'position', (saved ->> 'observed')::timestamptz
        from pg_read_file('last_position.json', true) content cross join lateral (select content::jsonb where content is json) valid(saved)
    ) known(position, observed) where position ~ '/' and observed is not null),
    'role': case when replayed_lsn is not null then json_object('standby': json_object(
        'receiver': status, 'received': received_lsn, 'replayed': replayed_lsn, 'awaits_wal': awaits_wal, 'is_paused': is_paused, 'heard_at': heard_at))
    else json_object('writer': json_object(
        'archived': case when current_setting('archive_mode') <> 'off' then least(flushed_lsn, (select restart_lsn from pg_replication_slots where slot_name = 'unarchived_wal'),
            (select '0/0'::pg_lsn + min(segment_number) * bytes from pg_ls_archive_statusdir(), pg_split_walfile_name(left(name, 24)) where name ~ '^[0-9A-F]{24}\.ready$')) end,
        'oldest': (select '0/0'::pg_lsn + min(segment_number) * bytes from pg_ls_waldir(), pg_split_walfile_name(name) where name ~ '^[0-9A-F]{24}$'),
        'slots': coalesce((select json_objectagg(slot_name: case when invalidation_reason is null then restart_lsn end) from pg_replication_slots where slot_type = 'physical'), '{}'))) end)
from wal, pg_control_system(), pg_size_bytes(current_setting('wal_segment_size')) segment(bytes)

with wal as materialized (
    select pg_current_wal_flush_lsn() as flushed, pg_current_wal_insert_lsn() as inserted where not pg_is_in_recovery()
), writing as materialized (
    select split.*, file_name, pg_walfile_name(flushed) = file_name
           and (file_offset <= 40 or checkpoint_lsn < inserted - file_offset and concat_ws(':', next_xid, oldest_active_xid) = format('%s:%s:%2$s', xid >> 32, xid & 4294967295)) as is_unused
    from wal, pg_walfile_name_offset(inserted), pg_split_walfile_name(file_name) split, cast(pg_snapshot_xmax(pg_current_snapshot())::text as bigint) xid, pg_control_checkpoint()
), status as materialized (
    select split.*, left(name, 24) as segment, name like '%.ready' as is_waiting, modification as completed
    from pg_ls_archive_statusdir() cross join lateral pg_split_walfile_name(left(name, 24)) split where name ~ '^[0-9A-F]{24}\.(ready|done)$'
), missing as materialized (
    select segment_number, timeline_id, completed from status where is_waiting union all select segment_number, timeline_id, statement_timestamp() from writing where not is_unused
    order by segment_number limit 1
)
select json_object(
    'time': statement_timestamp(), 'version': (current_setting('server_version_num')::integer / 10000)::text, 'system': system_identifier, 'timeline': (select timeline_id from writing),
    'archived': (select max(segment) from status join writing using (timeline_id) where not is_waiting),
    'archived_through': case
        when pg_is_in_recovery() or current_setting('archive_mode') = 'off' then null
        when not exists (select from missing) then statement_timestamp()
        else greatest(
            (select max(status.completed) from status, missing where status.segment_number < missing.segment_number),
            (select modification from pg_ls_waldir(), missing join writing using (timeline_id) where name = left(file_name, 8) || '.history'),
            (select completed - nullif(current_setting('archive_timeout')::interval, '0') from missing)) end
    returning jsonb)
from pg_control_system()

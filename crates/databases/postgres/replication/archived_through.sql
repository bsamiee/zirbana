with wal as materialized (
    select pg_current_wal_flush_lsn() as flushed, pg_current_wal_insert_lsn() as inserted
), writing as materialized (
    select left(file_name, 8) as timeline, substr(file_name, 9) collate "C" as segment,
           pg_walfile_name(flushed) = file_name
           and (file_offset <= 40 or checkpoint_lsn < inserted - file_offset and concat_ws(':', next_xid, oldest_active_xid) = format('%s:%s:%2$s', xid >> 32, xid & 4294967295)) as is_unused
    from wal, pg_walfile_name_offset(inserted), cast(pg_snapshot_xmax(pg_current_snapshot())::text as bigint) xid, pg_control_checkpoint()
), status as materialized (
    select left(name, 8) as timeline, substr(name, 9, 16) collate "C" as segment, name like '%.ready' as is_waiting, modification as completed
    from pg_ls_archive_statusdir() where name ~ '^[0-9A-F]{24}\.(ready|done)$'
), missing as materialized (
    select timeline, segment, completed from status where is_waiting
    union all select timeline, segment, statement_timestamp() from writing where not is_unused
    order by segment limit 1
)
select to_json(case
    when current_setting('archive_mode') = 'off' then null
    when not exists (select from missing) then statement_timestamp()
    else greatest(
        (select max(status.completed) from status, missing where status.segment < missing.segment),
        (select modification from pg_ls_waldir(), missing join writing using (timeline) where name = timeline || '.history'),
        (select completed - nullif(current_setting('archive_timeout')::interval, '0') from missing)) end)

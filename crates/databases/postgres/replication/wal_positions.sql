-- --- [OPERATIONS] ----------------------------------------------------------------------

create function wal_positions.current() returns text begin atomic
    select concat_ws('-', system_identifier, timeline_id, lsn - case
        when mod(lsn - '0/0', pg_size_bytes(current_setting('wal_segment_size'))) = 40 then 40
        when mod(lsn - '0/0', current_setting('wal_block_size')::integer) = 24 then 24
        else 0 end)
    from pg_control_system(), pg_current_wal_insert_lsn() lsn, pg_split_walfile_name(pg_walfile_name(lsn));
end;

create function wal_positions.is_reached("position" text) returns boolean security definer begin atomic
    select exists (
        select from pg_control_system(), (
            select last_replayed_end_lsn, last_replayed_tli from pg_stat_recovery
            union all select lsn, timeline_id from (select pg_current_wal_insert_lsn() where not pg_is_in_recovery()) inserted(lsn), pg_split_walfile_name(pg_walfile_name(lsn))
        ) wal(lsn, timeline)
        where starts_with("position", concat_ws('-', system_identifier, timeline, '')) and lsn >= split_part("position", '-', 3)::pg_lsn);
end;

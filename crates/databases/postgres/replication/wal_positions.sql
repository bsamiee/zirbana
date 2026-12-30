create function wal_positions.current() returns text language sql volatile set search_path = '' as $$
    select concat_ws('-', system_identifier, (pg_split_walfile_name(pg_walfile_name(lsn))).timeline_id, lsn - case
        when mod(lsn - '0/0', pg_size_bytes(current_setting('wal_segment_size'))) = 40 then 40
        when mod(lsn - '0/0', current_setting('wal_block_size')::pg_catalog.int8) = 24 then 24
        else 0 end)
    from pg_control_system(), pg_current_wal_insert_lsn() lsn
$$;

create function wal_positions.is_reached("position" text) returns boolean language sql volatile security definer set search_path = '' as $$
    select exists (
        select from pg_control_system(), (
            select last_replayed_end_lsn, last_replayed_tli::pg_catalog.int8 from pg_catalog.pg_stat_recovery
            union all select lsn, (pg_split_walfile_name(pg_walfile_name(lsn))).timeline_id from (select pg_current_wal_insert_lsn() where not pg_is_in_recovery()) inserted(lsn)
        ) wal(lsn, timeline)
        where concat_ws('-', system_identifier, timeline) = concat_ws('-', split_part($1, '-', 1), split_part($1, '-', 2)) and lsn >= split_part($1, '-', 3)::pg_catalog.pg_lsn)
$$;

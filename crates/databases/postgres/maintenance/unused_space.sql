select jsonb_build_object(
    'action', jsonb_build_object('repack', jsonb_build_object('unusedBytes', unused)), 'relation', jsonb_build_object('schema', n.nspname, 'name', c.relname),
    'statements', array[format('REPACK (CONCURRENTLY, ANALYZE) %s', c.oid::regclass)], 'needs', '[]'::jsonb, 'needed_bytes', 2 * greatest(pg_total_relation_size(c.oid) - unused, 0),
    'obstacle', case
        when not exists (select from pg_index where indrelid = c.oid and indisvalid and indimmediate and case c.relreplident when 'd' then indisprimary when 'i' then indisreplident end) then to_jsonb('missing_index'::text)
        when exists (select from schema_versions.backfill where relation = c.oid) then to_jsonb('open_backfill'::text)
        else (
            select jsonb_build_object('invalid_index', jsonb_build_object('index', min(indexrelid::regclass::text), 'is_building', exists (
                select from pg_stat_progress_create_index where datname = current_database() and relid = c.oid)))
            from pg_index where indrelid = c.oid and not indisvalid having count(*) > 0) end)
from pg_class c join pg_namespace n on n.oid = c.relnamespace join pg_am m on m.oid = c.relam cross join pg_size_bytes(current_setting('wal_segment_size')) segment(bytes)
cross join lateral (select coalesce(max(option_value::int) filter (where option_name = 'fillfactor'), 100) from pg_options_to_table(c.reloptions)) options(fillfactor)
cross join lateral (
    select sum(table_len), sum(greatest(table_len - dead_tuple_len - block * coalesce(ceil(approx_tuple_count / greatest(floor(block * fill * approx_tuple_count / (100 * nullif(approx_tuple_len, 0))), 1)), 0), 0))::bigint
    from (values (c.oid, fillfactor::numeric), (nullif(c.reltoastrelid, 0), 100)) files(oid, fill) cross join lateral pgstattuple_approx(files.oid)
    cross join lateral cast(current_setting('block_size') as bigint) block where files.oid is not null
) space(length, unused)
where c.relkind = 'r' and c.relpersistence = 'p' and m.amname = 'heap' and n.nspname <> 'information_schema' and not starts_with(n.nspname, 'pg_')
  and pg_table_size(c.oid) >= segment.bytes and unused >= segment.bytes and unused > length * $1 order by unused desc, c.oid

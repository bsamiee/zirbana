select json_object(
    'action': json_object('repack': json_object('unusedBytes': unused)), 'relation': name, 'statements': json_array('REPACK (CONCURRENTLY, ANALYZE) ' || name), 'needs': json_array(),
    'needed_bytes': 2 * greatest(pg_total_relation_size(c.oid) - unused, 0), 'obstacle': case
        when not exists (select from pg_index where indrelid = c.oid and indisvalid and indimmediate and case relreplident when 'd' then indisprimary when 'i' then indisreplident end)
            then to_json('missing_index'::text)
        when exists (select from schema_versions.backfill where relation = c.oid) then to_json('open_backfill'::text)
        else (select json_object('invalid_index': json_object('index': min(indexrelid::regclass::text), 'is_building': exists (
                  select from pg_stat_progress_create_index where datid = current_database()::regdatabase and relid = c.oid)))
              from pg_index where indrelid = c.oid and not indisvalid having count(*) > 0) end)
from pg_class c join pg_am m on m.oid = relam cross join format('%s.%I', relnamespace::regnamespace, relname) name
cross join pg_size_bytes(current_setting('wal_segment_size')) segment cross join pg_size_bytes(current_setting('block_size')) block cross join lateral (
    select sum(table_len), sum(greatest(table_len - dead_tuple_len - block * coalesce(ceil(rows / greatest(floor(block * fill * rows / (100 * nullif(approx_tuple_len, 0))), 1)), 0), 0))::bigint
    from (values (c.oid, coalesce((select option_value::numeric from pg_options_to_table(reloptions) where option_name = 'fillfactor'), 100)), (nullif(reltoastrelid, 0), 100)) files(file, fill)
    cross join pgstattuple_approx(file) cross join coalesce(approx_tuple_count) rows where file is not null
) space(length, unused)
where relkind = 'r' and relpersistence = 'p' and amname = 'heap' and c.oid >= 16384
    and pg_table_size(c.oid) >= pg_size_bytes(current_setting('wal_segment_size')) and unused >= segment and unused > length * $1
    and not exists (select from pg_options_to_table(reloptions) where option_name = 'user_catalog_table' and option_value::boolean)
order by unused desc, c.oid

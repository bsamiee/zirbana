with parent as (
    select c.oid, schema, relname, concat(schema, '.', quote_ident(relname)) as name, quote_ident(attname) as key, typname as key_type, is_timed, span.*, epoch,
           coalesce(partdefid <> 0, false) as has_default,
           case when is_timed then typname in ('timestamp', 'timestamptz', 'uuid') or typname = 'date' and extract(hour from span.every) % 24 = 0 else typname ~ '^int[248]$' end as is_divisible,
           concat_ws(' ', 'USING ' || quote_ident(amname), 'TABLESPACE ' || quote_ident(spcname)) as storage,
           (select epoch + (coalesce(pg_sequence_last_value(seqrelid), seqstart) || ' us')::interval from pg_sequence
            where seqrelid = pg_get_serial_sequence($1 ->> 'table', attname)::regclass) as next
    from jsonb_to_record($1::jsonb -> 'partitioning') declared(every text, keep text, ahead text)
    cross join lateral (select timestamptz '2001-01-01', jsonb_typeof($1 #> '{partitioning,every}') = 'string') calendar(epoch, is_timed)
    cross join lateral (select case when is_timed then '' else ' us' end) kind(unit)
    cross join lateral (select (declared.every || unit)::interval, (declared.keep || unit)::interval, (declared.ahead || unit)::interval) span(every, keep, ahead)
    left join pg_class c on c.oid = to_regclass($1 ->> 'table') cross join cast(relnamespace as regnamespace) schema
    left join pg_am m on m.oid = relam left join pg_tablespace s on s.oid = reltablespace
    left join pg_partitioned_table on partrelid = c.oid and partstrat = 'r' and partnatts = 1 left join pg_attribute on attrelid = c.oid and attnum = partattrs[0]
    left join pg_type k on k.oid = pg_basetype(atttypid)
), partition as (
    select format('%s.%I', relnamespace::regnamespace, r.relname) as name, tstzrange(bounds[1], bounds[2]) as covered, expression, inhdetachpending as is_pending,
           case when description is json object then description::jsonb ? 'retired_from' else false end as is_marked, relkind = 'p' or coalesce(pg_relation_size(r.oid) > 0, false) as has_rows
    from parent p join pg_inherits on inhparent = p.oid join pg_class r on r.oid = inhrelid cross join obj_description(r.oid, 'pg_class') description
    cross join pg_get_expr(relpartbound, r.oid) expression cross join regexp_match(expression, '^FOR VALUES FROM \((.*)\) TO \((.*)\)$') bound cross join lateral (
        select array_agg(case when value ~ 'MINVALUE|MAXVALUE|infinity' then null when key_type = 'uuid' then to_timestamp(('0x' || left(replace(value, '-', ''), 12))::bigint / 1000.0)
            when is_timed then value::timestamptz when value::numeric between -2e17 and 9.2e18 then epoch + (value || ' us')::interval end order by place)
        from unnest(bound) with ordinality text(text, place) cross join trim(text, '''') value
    ) positions(bounds) where bound is not null and is_divisible
), clock as (
    select newest, greatest(newest, next, epoch) as now from parent cross join lateral (select case when is_timed then statement_timestamp() else (
        select epoch + (highest || ' us')::interval from (select name from partition where has_rows order by covered desc) filled
        cross join substring(query_to_xml(format('SELECT max(%s)::bigint FROM %s', key, filled.name), false, true, '')::text from '>(-?\d+)<') highest
        where highest is not null limit 1) end) observed(newest)
), extent as (
    select parent.*, clock.*, expiry, first, needed, available, is_excessive, advance,
           case months when 0 then date_bin(every, at, epoch) else epoch + every * floor(((extract(year from at) - 2001) * 12 + extract(month from at) - 1) / months) end as start
    from parent cross join clock cross join lateral (select (extract(year from every) * 12 + extract(month from every))::integer) calendar(months)
    cross join lateral (
        select greatest(now + every + every + every + every, case when is_timed then now + '48 hours' end), case when keep < now - '4713-01-01 BC' then now - keep end) spans(ordinary, expiry)
    cross join lateral (select min(bound) from partition, unnest(array[lower(covered), upper(covered)]) bound where bound <= now) edge(first)
    cross join lateral (select current_setting('max_locks_per_transaction')::bigint * (current_setting('max_connections')::bigint + current_setting('max_prepared_transactions')::bigint),
        least((1 + (select count(*) from pg_index where indrelid = parent.oid)) * greatest((select count(*) from partition),
            1 + trunc(extract(epoch from coalesce(now + ahead, ordinary) - coalesce(expiry, now)) / extract(epoch from now + every - now))), 9223372036854775807)::bigint) locks(available, needed)
    cross join lateral (select needed > available, case when needed > available then ordinary else coalesce(now + ahead, ordinary) end) reach(is_excessive, advance)
    cross join greatest(coalesce(first, now), expiry, case when keep is null or is_excessive then now - (advance - now) end) at
), creation as (
    select bounds, made.name, format(
           'CREATE TABLE %1$s (LIKE %2$s INCLUDING ALL EXCLUDING IDENTITY EXCLUDING INDEXES EXCLUDING STATISTICS) %3$s; ALTER TABLE ONLY %2$s ATTACH PARTITION %1$s FOR VALUES FROM (%4$L) TO (%5$s)',
           made.name, extent.name, storage, literals[1], coalesce(quote_literal(literals[2]), 'MAXVALUE')) as statement
    from extent cross join lateral (
        select tstzrange(first, start) where first < start and (keep is null or is_excessive) union all select tstzrange(at, at + every) from generate_series(start, advance, every) at
    ) grid(cell) cross join lateral unnest(tstzmultirange(cell * tstzrange(first, null)) - coalesce((select range_agg(covered) from partition), '{}')) bounds
    cross join lateral (
        select array_agg(case when key_type = 'uuid' then (lpad(to_hex((extract(epoch from at) * 1000)::bigint), 12, '0') || '70008000000000000000')::uuid::text
            when is_timed then to_jsonb(at) #>> '{}' when number <= case key_type when 'int2' then 32767 when 'int4' then 2147483647 else 9223372036854775807 end then number::text end order by place),
            min(case when is_timed then to_char(at, case at when date_trunc('day', at) then 'YYYYMMDD' else 'YYYYMMDD_HH24MISS' end) else number::text end) filter (where place = 1)
        from unnest(array[lower(bounds), upper(bounds)]) with ordinality bound(at, place) cross join trunc(extract(epoch from at - epoch) * 1000000) number
    ) texts(literals, suffix) cross join lateral format('%s.%I', schema, concat_ws('_', case
        when octet_length(relname) + octet_length(suffix) < 63 then relname else left(encode(sha256(convert_to(relname, 'UTF8')), 'hex'), 32) end, suffix)) made(name)
    where literals[1] is not null and lower(bounds) <= advance
), retirement as (
    select is_pending, covered, is_expired, json_object('action': case when is_expired then 'detach' else 'retain' end, 'relation': partition.name, 'statements': array_remove(array[
               format('COMMENT ON TABLE %s IS %L', partition.name, case when is_expired then jsonb_build_object('retired_from', extent.name, 'refreshed', '[]'::jsonb) end),
               case when is_expired or is_pending then format('ALTER TABLE %s DETACH PARTITION %s %s', extent.name, partition.name, case when is_pending then 'FINALIZE' else 'CONCURRENTLY' end) end,
               case when is_pending and not is_expired then format('ALTER TABLE ONLY %s ATTACH PARTITION %s %s', extent.name, partition.name, expression) end], null),
               'needs': case when is_expired then array_remove(array[lag(partition.name) over (partition by is_expired order by not is_pending, covered)], null) else '{}' end) as work
    from extent cross join partition cross join coalesce(upper(covered) <= expiry - (now - newest), false) is_expired where is_expired or is_marked or is_pending
)
select case when oid is null then json_object('Err': 'absent') when key is null then json_object('Err': 'unpartitioned')
    when not is_divisible then json_object('Err': json_object('key': json_object('data_type': key_type)))
    when has_default and keep is not null then json_object('Err': 'default_partition')
    else json_object('Ok': json_object('name': name, 'excess': case when is_excessive then json_object('locks': json_object('needed': needed, 'available': available)) end,
        'missing': array(select json_object('name': name, 'statement': statement) from creation order by upper(bounds) <= now, case when upper(bounds) > now then bounds end, bounds desc),
        'retirement': array(select work from retirement order by is_expired, not is_pending, covered))) end
from extent

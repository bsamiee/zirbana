with parent as (
    select c.oid, n.nspname, c.relname, format('%I.%I', n.nspname, c.relname) as path, quote_ident(a.attname) as key, k.name as key_type, is_timed, every, keep, ahead, newest, epoch,
           concat_ws(' ', 'USING ' || quote_ident(m.amname), 'TABLESPACE ' || quote_ident(s.spcname)) as storage, coalesce(p.partdefid <> 0, false) as has_default,
           greatest(newest, epoch + (coalesce((
               select coalesce(pg_sequence_last_value(seqrelid), seqstart) from pg_sequence join pg_depend d on d.classid = 'pg_class'::regclass and d.objid = seqrelid
               where d.refclassid = 'pg_class'::regclass and d.refobjid = c.oid and d.refobjsubid = a.attnum and d.deptype in ('a', 'i')), 0) || ' us')::interval) as now
    from (values ($1::jsonb -> 'partitioning', '2001-01-01'::timestamp)) declared(spans, epoch) cross join lateral (select jsonb_typeof(spans -> 'every') = 'string') kind(is_timed)
    cross join lateral (select case when is_timed then '' else ' us' end) units(unit) cross join lateral (
        select (spans ->> 'every' || unit)::interval, (spans ->> 'keep' || unit)::interval, (spans ->> 'ahead' || unit)::interval,
               case when is_timed then statement_timestamp() at time zone 'UTC' else epoch + ($1 ->> 'highest' || unit)::interval end) stated(every, keep, ahead, newest)
    join pg_class c on c.oid = to_regclass($1 ->> 'table') join pg_namespace n on n.oid = c.relnamespace left join pg_am m on m.oid = c.relam left join pg_tablespace s on s.oid = c.reltablespace
    left join pg_partitioned_table p on p.partrelid = c.oid and p.partstrat = 'r' and p.partnatts = 1 left join pg_attribute a on a.attrelid = c.oid and a.attnum = p.partattrs[0]
    left join lateral (
        with recursive bases(oid) as (select a.atttypid union all select typbasetype from bases join pg_type using (oid) where typbasetype <> 0)
        select typname from bases join pg_type using (oid) where typbasetype = 0
    ) k(name) on true
), partition as (
    select jsonb_build_object('schema', n.nspname, 'name', r.relname) as name, format('%I.%I', n.nspname, r.relname) as path, tsrange(bounds[1], bounds[2]) as covered, expression, i.inhdetachpending as is_pending,
           coalesce(case when d.description is json object then d.description::jsonb ? 'retired_from' end, false) as is_marked, r.relkind = 'p' or coalesce(pg_relation_size(r.oid) > 0, false) as has_rows
    from parent p join pg_inherits i on i.inhparent = p.oid join pg_class r on r.oid = i.inhrelid join pg_namespace n on n.oid = r.relnamespace
    left join pg_description d on d.classoid = 'pg_class'::regclass and d.objoid = r.oid and d.objsubid = 0
    cross join lateral pg_get_expr(r.relpartbound, r.oid) expression cross join lateral regexp_match(expression, '^FOR VALUES FROM \((.*)\) TO \((.*)\)$') bound cross join lateral (
        select array_agg(case when value in ('MINVALUE', 'MAXVALUE', '-infinity', 'infinity') then null
            when key_type in ('int2', 'int4', 'int8') then case when value::numeric between -2e17 and 9.2e18 then epoch + (value || ' us')::interval end
            when key_type = 'uuid' then to_timestamp(('x' || left(replace(value, '-', ''), 12))::bit(48)::bigint / 1000.0) at time zone 'UTC'
            when key_type = 'timestamptz' then value::timestamptz at time zone 'UTC' when key_type in ('timestamp', 'date') then value::timestamp end order by place)
        from unnest(bound) with ordinality text(text, place) cross join lateral trim(text, '''') value
    ) positions(bounds) where bound is not null
), reach as (
    select *, case when needed > available then ordinary else coalesce(now + ahead, ordinary) end as advance
    from parent cross join lateral (select greatest(now + every + every + every + every, case when is_timed then now + '48 hours' end), case when keep < now - '4713-01-01 BC' then now - keep end) spans(ordinary, expiry)
    cross join (select min(bound) from partition, parent, unnest(array[lower(covered), upper(covered)]) bound where bound <= now) edge(first)
    cross join lateral (select current_setting('max_locks_per_transaction')::bigint * (current_setting('max_connections')::bigint + current_setting('max_prepared_transactions')::bigint),
        least((1 + (select count(*) from pg_index where indrelid = parent.oid)) * greatest((select count(*) from partition),
            1 + trunc(extract(epoch from coalesce(now + ahead, ordinary) - coalesce(expiry, now)) / extract(epoch from now + every - now))), 9223372036854775807)::bigint) locks(available, needed)
), extent as (
    select reach.*, starts[3] as start, o.oldest, greatest(o.oldest, starts[3]) as regular
    from reach cross join lateral (
        select array_agg(case months when 0 then date_bin(every, at, epoch) else date_trunc('month', at) - make_interval(months => ((extract(year from at) - 1) * 12 + extract(month from at) - 1)::integer % months) end order by place)
        from unnest(array[now, expiry, case when first is null then now else greatest(first, expiry, case when keep is null or needed > available then now - (advance - now) end) end]) with ordinality moment(at, place)
        cross join lateral (select (extract(year from every) * 12 + extract(month from every))::integer) calendar(months)
    ) cells(starts) cross join lateral (select greatest(coalesce(first, starts[1]), starts[2])) o(oldest)
), missing as (
    select gap * cell as bounds from extent cross join lateral unnest(tsmultirange(tsrange(oldest, null)) - coalesce((select range_agg(covered) from partition), '{}')) gap
    join lateral (select tsrange(oldest, regular) where oldest < regular union all select tsrange(at, at + every) from generate_series(start, advance, every) at) grid(cell) on gap && cell
    where lower(gap * cell) <= advance
), creation as (
    select upper(bounds) <= now as is_past, case when upper(bounds) <= now then now - lower(bounds) else lower(bounds) - now end as distance, jsonb_build_object('schema', nspname, 'name', label) as name,
           format('CREATE TABLE %1$I.%2$I (LIKE %3$s INCLUDING ALL EXCLUDING IDENTITY EXCLUDING INDEXES EXCLUDING STATISTICS) %4$s; ALTER TABLE ONLY %3$s ATTACH PARTITION %1$I.%2$I FOR VALUES FROM (%5$L) TO (%6$s)',
                  nspname, label, path, storage, literals[1], coalesce(quote_literal(literals[2]), 'MAXVALUE')) as statement
    from extent cross join missing cross join lateral (
        select array_agg(case when key_type = 'uuid' then regexp_replace(lpad(to_hex((extract(epoch from at) * 1000)::bigint), 12, '0'), '(.{8})(.{4})', '\1-\2-7000-8000-000000000000')
            when key_type = 'date' then to_char(at, 'YYYY-MM-DD') when is_timed then concat(to_jsonb(at) #>> '{}', case key_type when 'timestamptz' then '+00' end) when number <= greatest then number::text end order by place),
            min(case when not is_timed then number::text else to_char(at, case at when date_trunc('day', at) then 'YYYYMMDD' else 'YYYYMMDD_HH24MISS' end) end) filter (where place = 1)
        from unnest(array[lower(bounds), upper(bounds)]) with ordinality bound(at, place) cross join lateral (select trunc(extract(epoch from at - epoch) * 1000000), case key_type when 'int2' then 32767 when 'int4' then 2147483647 else 9223372036854775807 end) counted(number, greatest)
    ) texts(literals, suffix) cross join lateral (select case when octet_length(relname) + octet_length(suffix) < 63 then relname::text else left(encode(sha256(convert_to(relname, 'UTF8')), 'hex'), 32) end || '_' || suffix) names(label)
    where literals[1] is not null
), retirement as (
    select is_pending, covered, is_expired, jsonb_build_object('action', case when is_expired then 'detach' else 'retain' end, 'relation', partition.name, 'statements', array_remove(array[
               format('COMMENT ON TABLE %s IS %s', partition.path, case when is_expired then quote_literal(jsonb_build_object('retired_from', jsonb_build_object('schema', nspname, 'name', relname))) else 'NULL' end),
               case when is_expired or is_pending then format('ALTER TABLE %s DETACH PARTITION %s %s', extent.path, partition.path, case when is_pending then 'FINALIZE' else 'CONCURRENTLY' end) end,
               case when is_pending and not is_expired then format('ALTER TABLE ONLY %s ATTACH PARTITION %s %s', extent.path, partition.path, expression) end], null),
               'needs', case when is_expired then array_remove(array[lag(partition.name) over (partition by is_expired order by not is_pending, covered)], null) else '{}' end) as work
    from extent cross join partition cross join lateral (select coalesce(upper(covered) <= expiry - (now - newest), false) as is_expired) age where is_expired or is_marked or is_pending
)
select case when key is null then '{"Err": "unpartitioned"}'
    when not (case when is_timed then key_type in ('timestamp', 'timestamptz', 'uuid') or key_type = 'date' and extract(hour from every)::integer % 24 = 0 else key_type in ('int2', 'int4', 'int8') end)
        then jsonb_build_object('Err', jsonb_build_object('key', jsonb_build_object('data_type', key_type)))
    when has_default and keep is not null then '{"Err": "default_partition"}'
    else jsonb_build_object('Ok', jsonb_build_object('name', jsonb_build_object('schema', nspname, 'name', relname), 'excess', case when needed > available then jsonb_build_object('locks', jsonb_build_object('needed', needed, 'available', available)) end,
        'missing', (select coalesce(jsonb_agg(jsonb_build_object('name', name, 'statement', statement) order by is_past, distance), '[]') from creation),
        'retirement', (select coalesce(jsonb_agg(work order by is_expired, not is_pending, covered), '[]') from retirement),
        'uncounted', array(select format('SELECT max(%s)::bigint FROM %s', key, partition.path) from partition where newest is null and has_rows order by covered desc))) end
from extent

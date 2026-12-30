select jsonb_build_object(
    'owner', pg_get_userbyid(c.relowner), 'storage', concat_ws(' ', 'USING ' || quote_ident(m.amname), 'TABLESPACE ' || quote_ident(s.spcname)), 'has_default', coalesce(p.partdefid <> 0, false), 'key', k.name, 'column', quote_ident(a.attname),
    'next', case when k.name not in ('int2', 'int4', 'int8') then (extract(epoch from statement_timestamp()) * 1000000)::bigint else coalesce((
        select coalesce(pg_sequence_last_value(seqrelid), seqstart) from pg_sequence join pg_depend d on d.classid = 'pg_class'::regclass and d.objid = seqrelid
        where d.refclassid = 'pg_class'::regclass and d.refobjid = c.oid and d.refobjsubid = a.attnum and d.deptype in ('a', 'i')), 0) end,
    'locks_per_partition', 1 + (select count(*) from pg_index where indrelid = c.oid),
    'available_locks', current_setting('max_locks_per_transaction')::bigint * (current_setting('max_connections')::bigint + current_setting('max_prepared_transactions')::bigint),
    'partitions', (
        select coalesce(jsonb_agg(jsonb_build_object(
            'name', jsonb_build_object('schema', n.nspname, 'name', r.relname), 'lower', bounds[1], 'upper', bounds[2], 'stage', case when i.inhdetachpending then 'detaching' else 'attached' end,
            'is_retired', coalesce(case when d.description is json object then d.description::jsonb ? 'retired_from' end, false), 'has_storage', r.relkind = 'p' or coalesce(pg_relation_size(r.oid) > 0, false)
        ) order by bounds[1] nulls first), '[]')
        from pg_inherits i join pg_class r on r.oid = i.inhrelid join pg_namespace n on n.oid = r.relnamespace
        left join pg_description d on d.classoid = 'pg_class'::regclass and d.objoid = r.oid and d.objsubid = 0
        cross join lateral regexp_match(pg_get_expr(r.relpartbound, r.oid), '^FOR VALUES FROM \((.*)\) TO \((.*)\)$') expressions
        cross join lateral (
            select array_agg(case
                when value in ('MINVALUE', 'MAXVALUE', '-infinity', 'infinity') then null
                when k.name in ('int2', 'int4', 'int8') then value::bigint
                when k.name = 'timestamptz' then (extract(epoch from value::timestamptz) * 1000000)::bigint
                when k.name in ('timestamp', 'date') then (extract(epoch from value::timestamp at time zone 'UTC') * 1000000)::bigint
                when k.name = 'uuid' then ('x' || lpad(left(replace(value, '-', ''), 12), 16, '0'))::bit(64)::bigint * 1000
            end order by place) from unnest(expressions) with ordinality expression(text, place) cross join lateral trim(text, '''') value
        ) positions(bounds) where i.inhparent = c.oid and expressions is not null))
from pg_class c left join pg_am m on m.oid = c.relam left join pg_tablespace s on s.oid = c.reltablespace
left join pg_partitioned_table p on p.partrelid = c.oid and p.partstrat = 'r' and p.partnatts = 1
left join pg_attribute a on a.attrelid = c.oid and a.attnum = p.partattrs[0] left join lateral (
    with recursive bases(oid) as (select a.atttypid union all select typbasetype from bases join pg_type using (oid) where typbasetype <> 0)
    select typname from bases join pg_type using (oid) where typbasetype = 0
) k(name) on true
where c.oid = to_regclass($1)

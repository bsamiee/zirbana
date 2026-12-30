with recursive retired(name, parent, refreshed) as (
    select jsonb_build_object('schema', n.nspname, 'name', c.relname), mark -> 'retired_from', coalesce(mark -> 'refreshed', '[]')
    from pg_description d join pg_class c on d.classoid = 'pg_class'::regclass and c.oid = d.objoid and d.objsubid = 0 join pg_namespace n on n.oid = c.relnamespace
    cross join lateral (select case when d.description is json object then d.description::jsonb end) comment(mark) where mark ? 'retired_from' and not c.relispartition
), retiring(parent) as (
    select jsonb_array_elements($1) union select parent from retired
), readers(parent, relation, depth) as (
    select parent, to_regclass(format('%I.%I', parent ->> 'schema', parent ->> 'name'))::oid, 0 from retiring
    union
    select r.parent, v.oid, r.depth + 1 from readers r
    join pg_depend d on d.classid = 'pg_rewrite'::regclass and d.refclassid = 'pg_class'::regclass and d.refobjid = r.relation
    join pg_rewrite w on w.oid = d.objid join pg_class v on v.oid = w.ev_class and v.oid <> r.relation and v.relkind in ('v', 'm')
)
select jsonb_build_object('name', view, 'tables', jsonb_agg(distinct r.parent), 'partitions', coalesce(jsonb_agg(distinct t.name) filter (where t.name is not null), '[]'), 'is_identified', exists (
    select from pg_index where indrelid = c.oid and indisunique and indimmediate and indisvalid and indpred is null and 0 <> all(indkey::int2[])))
from readers r join pg_class c on c.oid = r.relation join pg_namespace n on n.oid = c.relnamespace cross join lateral jsonb_build_object('schema', n.nspname, 'name', c.relname) view
left join retired t on t.parent = r.parent and not t.refreshed @> jsonb_build_array(view)
where c.relkind = 'm' and c.relispopulated group by c.oid, view order by max(depth), c.oid

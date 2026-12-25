with targets(oid) as (
    select distinct coalesce(tree.relid, named.oid)
    from unnest($1::text[]::regclass[]) named(oid) left join lateral pg_partition_tree(named.oid) tree on tree.isleaf
), leftovers(oid) as (
    select distinct l.indexrelid
    from targets t join pg_class held using (oid) join pg_index i on i.indexrelid = held.oid
    join pg_index l on l.indrelid = i.indrelid and not l.indisvalid and l.indexrelid not in (select oid from targets)
    join pg_class c on c.oid = l.indexrelid and c.relname ~ '_cc(new|old)[0-9]*$' and starts_with(held.relname::text, regexp_replace(c.relname::text, '_cc(new|old)[0-9]*$', ''))
    where replace(pg_get_indexdef(l.indexrelid), quote_ident(c.relname), quote_ident(held.relname)) = pg_get_indexdef(held.oid)
), statements(step, statement) as (
    values (2, 'SET lock_timeout = 0'), (5, 'RESET lock_timeout')
    union all select case when i.indisexclusion then 1 else 4 end, concat('REINDEX INDEX ', case when not i.indisexclusion then 'CONCURRENTLY ' end, t.oid::regclass)
    from targets t left join pg_index i on i.indexrelid = t.oid
    union all select 3, format('DROP INDEX CONCURRENTLY %s', oid::regclass) from leftovers
)
select statement from statements order by step, statement

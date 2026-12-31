select statement from (
    select distinct coalesce(leaf.relid, stated.oid)::oid from unnest($1::text[]::regclass[]) stated(oid) left join lateral pg_partition_tree(stated.oid) leaf on leaf.isleaf
) target(oid) join pg_class held using (oid) left join pg_index i on i.indexrelid = held.oid cross join lateral (
    select 1, 'SET lock_timeout = 0' where i.indisexclusion is not true
    union all select 2, format('DROP INDEX CONCURRENTLY IF EXISTS %s', l.indexrelid::regclass) from pg_index l join pg_class c on c.oid = l.indexrelid
    where l.indrelid = i.indrelid and l.indexrelid <> held.oid and not l.indisvalid
      and c.relname ~ '_cc(new|old)[0-9]*$' and starts_with(held.relname::text, regexp_replace(c.relname::text, '_cc(new|old)[0-9]*$', ''))
      and replace(pg_get_indexdef(l.indexrelid), quote_ident(c.relname), quote_ident(held.relname)) = pg_get_indexdef(held.oid)
    union all select 3, concat('REINDEX INDEX ', case when i.indisexclusion is not true then 'CONCURRENTLY ' end, held.oid::regclass)
    union all select 4, 'RESET lock_timeout'
) steps(step, statement) order by i.indisexclusion is true desc, held.oid, step

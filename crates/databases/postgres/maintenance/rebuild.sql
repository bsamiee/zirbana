select statement from pg_class held left join pg_index i on i.indexrelid = held.oid cross join lateral (
    select 1, 'SET lock_timeout = 0' where i.indisexclusion is not true
    union all select 2, format('DROP INDEX CONCURRENTLY IF EXISTS %s', l.indexrelid::regclass) from pg_index l join pg_class c on c.oid = l.indexrelid
    where l.indrelid = i.indrelid and l.indexrelid <> held.oid and not l.indisvalid
      and c.relname ~ '_cc(new|old)[0-9]*$' and starts_with(held.relname::text, regexp_replace(c.relname::text, '_cc(new|old)[0-9]*$', ''))
      and replace(pg_get_indexdef(l.indexrelid), quote_ident(c.relname), quote_ident(held.relname)) = pg_get_indexdef(held.oid)
    union all select 3, concat('REINDEX INDEX ', case when i.indisexclusion is not true then 'CONCURRENTLY ' end, held.oid::regclass)
    union all select 4, 'RESET lock_timeout'
) steps(step, statement) where held.oid = $1 order by step

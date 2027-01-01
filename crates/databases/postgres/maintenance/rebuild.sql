select statement from (
    select distinct coalesce(relid, stated)::oid from unnest($1::text[]::regclass[]) stated left join lateral pg_partition_tree(stated) on isleaf
) target(oid) left join pg_index i on indexrelid = oid cross join lateral (
    select 1, 'SET lock_timeout = 0' where indisexclusion is not true
    union all select 2, format('DROP INDEX CONCURRENTLY IF EXISTS %s', l.indexrelid::regclass) from pg_index l join pg_class c on c.oid = l.indexrelid
    where l.indrelid = i.indrelid and l.indexrelid <> i.indexrelid and not l.indisvalid and relname ~ '_cc(new|old)[0-9]*$'
    union all select 3, concat('REINDEX INDEX ', case when indisexclusion is not true then 'CONCURRENTLY ' end, target.oid::regclass)
    union all select 4, 'RESET lock_timeout'
) steps(step, statement) order by indisexclusion is true desc, oid, step

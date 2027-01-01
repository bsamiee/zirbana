select concat('REPACK (CONCURRENTLY, ANALYZE) ', target, ' USING INDEX ' || quote_ident(coalesce((
    select relname from pg_index i join pg_class c on c.oid = indexrelid where i.indrelid = target and exists (
        select from pg_partition_ancestors(i.indexrelid) join pg_index o on o.indexrelid = relid join pg_class a on a.oid = relid where o.indrelid = $1::text::regclass and a.relname = $2)
), $2::text)))
from (select $1::text::regclass) stated(oid) left join lateral pg_partition_tree(stated.oid) on isleaf cross join lateral coalesce(relid, stated.oid) target order by target::oid

with tables(oid) as (
    select coalesce(leaf.relid, stated.oid::oid) from (select $1::text::regclass) stated(oid) left join lateral pg_partition_tree(stated.oid) leaf on leaf.isleaf
), indexes(oid) as (
    select coalesce(leaf.relid, x.indexrelid) from pg_index x join pg_class c on c.oid = x.indexrelid left join lateral pg_partition_tree(x.indexrelid) leaf on leaf.isleaf
    where x.indrelid = $1::text::regclass and c.relname = $2::text
)
select concat('REPACK (CONCURRENTLY, ANALYZE) ', t.oid::regclass, ' USING INDEX ' || quote_ident(coalesce(c.relname, $2::text)))
from tables t left join (indexes i join pg_index x on x.indexrelid = i.oid join pg_class c on c.oid = i.oid) on x.indrelid = t.oid order by t.oid

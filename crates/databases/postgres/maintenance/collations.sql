with outdated(oid) as (
    select oid from pg_collation where collversion <> pg_collation_actual_version(oid)
    union all select 'pg_catalog."default"'::regcollation from pg_database
    where datname = current_database() and datcollversion <> pg_database_collation_actual_version(oid)
), statements(step, statement) as (
    select 0, format('REINDEX INDEX %s %s', case when not i.indisexclusion then 'CONCURRENTLY' end, i.indexrelid::regclass)
    from pg_index i join pg_class c on c.oid = i.indexrelid
    where c.relkind = 'i' and c.relpersistence <> 't' and exists (select from unnest(i.indcollation) k(oid) join outdated using (oid))
    union all select 1, format('ALTER COLLATION %s REFRESH VERSION', oid::regcollation) from outdated where oid <> 'pg_catalog."default"'::regcollation
    union all select 2, format('ALTER DATABASE %I REFRESH COLLATION VERSION', current_database())
)
select statement from statements order by step, statement

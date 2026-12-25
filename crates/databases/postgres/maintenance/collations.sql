with outdated(oid) as (
    select oid from pg_collation where collversion <> pg_collation_actual_version(oid)
    union all select 'pg_catalog."default"'::regcollation from pg_database
    where datname = current_database() and datcollversion <> pg_database_collation_actual_version(oid)
), indexes(name, is_exclusion, is_leftover) as (
    select i.indexrelid::regclass, i.indisexclusion, not i.indisvalid and c.relname ~ '_cc(new|old)[0-9]*$'
    from pg_index i join pg_class c on c.oid = i.indexrelid
    where c.relkind = 'i' and c.relpersistence <> 't' and exists (select from unnest(i.indcollation) k(oid) join outdated using (oid))
), statements(step, statement) as (
    values (0, 'SET lock_timeout = 0'), (3, 'RESET lock_timeout'), (6, format('ALTER DATABASE %I REFRESH COLLATION VERSION', current_database()))
    union all select 1, format('DROP INDEX CONCURRENTLY %s', name) from indexes where is_leftover
    union all select 2, format('REINDEX INDEX CONCURRENTLY %s', name) from indexes where not is_leftover and not is_exclusion
    union all select 4, format('REINDEX INDEX %s', name) from indexes where not is_leftover and is_exclusion
    union all select 5, format('ALTER COLLATION %s REFRESH VERSION', oid::regcollation) from outdated where oid <> 'pg_catalog."default"'::regcollation
)
select statement from statements order by step, statement

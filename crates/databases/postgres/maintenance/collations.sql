with outdated(oid, refresh) as materialized (
    select oid, format('ALTER COLLATION %s REFRESH VERSION', oid::regcollation) from pg_collation
    where (oid < 12000 or oid in (select refobjid from pg_depend where refclassid = 'pg_collation'::regclass)) and collversion <> pg_collation_actual_version(oid) and pg_has_role(collowner, 'USAGE')
    union all select 'pg_catalog."default"'::regcollation, format('ALTER DATABASE %I REFRESH COLLATION VERSION', datname)
    from pg_database where datname = current_database() and datcollversion <> pg_database_collation_actual_version(oid)
)
select array(
    select distinct indexrelid::regclass::text from outdated cross join pg_index join pg_class c on c.oid = indexrelid join pg_attribute on attrelid = indexrelid
    join pg_type t on t.oid = pg_basetype(atttypid) left join pg_type element on element.oid = pg_basetype(t.typelem) left join pg_range on coalesce(element.oid, t.oid) in (rngtypid, rngmultitypid)
    where indisvalid and relkind = 'i' and relpersistence <> 't'
        and (outdated.oid in (attcollation, rngcollation) or coalesce(element.typtype, t.typtype) = 'c' or strpos(concat(indexprs, indpred), format(':inputcollid %s ', outdated.oid)) > 0)
) as indexes, (select coalesce(string_agg(refresh, '; '), '') from outdated) as refresh

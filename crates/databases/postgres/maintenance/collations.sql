with outdated(oid, refresh) as (
    select oid, format('ALTER COLLATION %s REFRESH VERSION', oid::regcollation)
    from pg_collation where collversion <> pg_collation_actual_version(oid) and pg_has_role(collowner, 'USAGE')
    union all select 'pg_catalog."default"'::regcollation, format('ALTER DATABASE %I REFRESH COLLATION VERSION', datname)
    from pg_database where datname = current_database() and datcollversion <> pg_database_collation_actual_version(oid)
), collated(index, ordered_by) as (
    select indexrelid, unnest(indcollation) from pg_index
    union all select indexrelid, unnest(regexp_matches(concat(indexprs, indpred), ':inputcollid (\d+)', 'g'))::oid
    from pg_index where indexprs is not null or indpred is not null
    union all select a.attrelid, r.rngcollation from pg_attribute a join pg_range r on a.atttypid in (r.rngtypid, r.rngmultitypid)
    union all select a.attrelid, f.attcollation from pg_attribute a join pg_type t on t.oid = a.atttypid join pg_attribute f on f.attrelid = t.typrelid
)
select array(select i.indexrelid::regclass::text from pg_index i join pg_class c on c.oid = i.indexrelid
             where i.indisvalid and c.relkind = 'i' and c.relpersistence <> 't'
               and i.indexrelid in (select index from collated join outdated on oid = ordered_by)) as indexes,
       (select coalesce(string_agg(refresh, '; '), '') from outdated) as refresh

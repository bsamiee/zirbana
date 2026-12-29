with recursive outdated(oid, refresh) as (
    select oid, format('ALTER COLLATION %s REFRESH VERSION', oid::regcollation)
    from pg_collation where collversion <> pg_collation_actual_version(oid) and pg_has_role(collowner, 'USAGE')
    union all select 'pg_catalog."default"'::regcollation, format('ALTER DATABASE %I REFRESH COLLATION VERSION', datname)
    from pg_database where datname = current_database() and datcollversion <> pg_database_collation_actual_version(oid)
), parts(index, type, ordered_by) as (
    select a.attrelid, a.atttypid, a.attcollation from pg_index i join pg_attribute a on a.attrelid = i.indexrelid
    union
    select p.index, n.type, n.ordered_by from parts p cross join lateral (
        select typelem, typcollation from pg_type where oid = p.type and typelem <> 0
        union all select typbasetype, typcollation from pg_type where oid = p.type and typbasetype <> 0
        union all select rngsubtype, rngcollation from pg_range where p.type in (rngtypid, rngmultitypid)
        union all select f.atttypid, f.attcollation from pg_type t join pg_attribute f on f.attrelid = t.typrelid and f.attnum > 0 and not f.attisdropped where t.oid = p.type
    ) n(type, ordered_by)
), collated(index, ordered_by) as (
    select index, ordered_by from parts
    union all select indexrelid, unnest(regexp_matches(concat(indexprs, indpred), ':inputcollid (\d+)', 'g'))::oid
    from pg_index where indexprs is not null or indpred is not null
)
select array(select i.indexrelid::regclass::text from pg_index i join pg_class c on c.oid = i.indexrelid
             where i.indisvalid and c.relkind = 'i' and c.relpersistence <> 't'
               and i.indexrelid in (select index from collated join outdated on oid = ordered_by)) as indexes,
       (select coalesce(string_agg(refresh, '; '), '') from outdated) as refresh

with recursive extension_members(classid, oid) as (
    select d.classid, d.objid from pg_depend d where d.refclassid = 'pg_extension'::regclass and d.deptype = 'e'
    union
    select d.classid, d.objid from extension_members e join pg_depend d on d.refclassid = e.classid and d.refobjid = e.oid
    where d.deptype = 'i'
), objects(classid, oid, namespace) as (
    select 'pg_class'::regclass, oid, relnamespace from pg_class where relkind in ('r', 'p', 'v', 'm', 'f', 'S') and relpersistence <> 't'
    union all select 'pg_proc'::regclass, oid, pronamespace from pg_proc
    union all select 'pg_type'::regclass, oid, typnamespace from pg_type where typtype in ('d', 'e', 'r')
        or (typtype = 'c' and exists (select from pg_class r where r.oid = typrelid and r.relkind = 'c'))
), collations(oid, version) as materialized (
    select oid, collversion from pg_collation where pg_has_role(collowner, 'USAGE') and oid in (
        select attcollation from pg_attribute union select rngcollation from pg_range
        union select unnest(regexp_matches(concat(indexprs, indpred), ':inputcollid (\d+)', 'g'))::oid from pg_index where indexprs is not null or indpred is not null)
)
select array(select distinct case observed.value when '-1' then -1
                                  else (pg_catalog.pg_size_bytes(observed.value) / pg_catalog.pg_size_bytes('1kB'))::int end
             from unnest($1) name left join pg_roles r on r.rolname = name
             left join lateral (
                 select pg_catalog.set_config('temp_file_limit', substring(setting from strpos(setting, '=') + 1), true) as value
                 from pg_db_role_setting s, unnest(s.setconfig) setting
                 where s.setdatabase = d.oid and s.setrole = r.oid and starts_with(setting, 'temp_file_limit=')
             ) observed on true) as temp_file_limits,
       (select coalesce(jsonb_object_agg(extname, extversion), '{}') from pg_extension) as extensions,
       coalesce(case when d.datcollversion <> pg_database_collation_actual_version(d.oid) then d.datcollversion end,
                (select min(version) from collations where version <> pg_collation_actual_version(oid))) as outdated_collation,
       exists (select from objects o join pg_namespace s on s.oid = o.namespace
               where not starts_with(s.nspname, 'pg_') and s.nspname <> 'information_schema' and s.nspname <> all($2)
                 and not exists (select from extension_members e where e.classid = o.classid and e.oid = o.oid)) as has_objects
from pg_database d where d.datname = current_database()

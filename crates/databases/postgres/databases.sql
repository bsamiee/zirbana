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
)
select pg_get_userbyid(d.datdba)::text as owner, shobj_description(d.oid, 'pg_database') as comment,
       array(select distinct (select substring(setting from '^temp_file_limit=(-?[0-9]+)$')::int from pg_db_role_setting s, unnest(s.setconfig) setting
                              where s.setdatabase = d.oid and s.setrole = r.oid and starts_with(setting, 'temp_file_limit='))
             from unnest($1) name left join pg_roles r on r.rolname = name) as temp_file_limits,
       exists (select from objects o join pg_namespace s on s.oid = o.namespace
               where not starts_with(s.nspname, 'pg_') and s.nspname <> 'information_schema' and s.nspname <> all($2)
                 and not exists (select from extension_members e where e.classid = o.classid and e.oid = o.oid)) as has_objects
from pg_database d where d.datname = current_database()

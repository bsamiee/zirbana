with recursive bounds as (
    select s.setrole, c from pg_db_role_setting s cross join lateral unnest(s.setconfig) c
    where s.setdatabase = (select oid from pg_database where datname = current_database())
      and s.setrole in (select oid from pg_roles where rolname::text = any($1))
), extension_members(classid, oid) as (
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
       (select min(kibibytes) from (select substring(c from '^temp_file_limit=([0-9]+)$')::int as kibibytes, c from bounds) settings
        having count(kibibytes) = cardinality($1) and min(kibibytes) = max(kibibytes) and (count(*) filter (where c = $2) = cardinality($1) or exists (
            select from pg_db_role_setting defaults cross join lateral unnest(defaults.setconfig) entry
            where defaults.setdatabase = d.oid and defaults.setrole = 0 and starts_with(entry, 'idle_in_transaction_session_timeout=')
        ))) as temp_file_limit,
       exists (select from objects o join pg_namespace s on s.oid = o.namespace
               where not starts_with(s.nspname, 'pg_') and s.nspname <> 'information_schema' and s.nspname <> all($3)
                 and not exists (select from extension_members e where e.classid = o.classid and e.oid = o.oid)) as has_objects
from pg_database d where d.datname = current_database()

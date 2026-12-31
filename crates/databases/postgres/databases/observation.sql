with recursive extension_members(classid, oid) as (
    select classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union
    select d.classid, d.objid from extension_members e join pg_depend d on d.refclassid = e.classid and d.refobjid = e.oid
    where d.deptype = 'i'
), objects(classid, oid, namespace) as (
    select 'pg_class'::regclass, oid, relnamespace from pg_class where relkind in ('r', 'p', 'v', 'm', 'f', 'S', 'c') and relpersistence <> 't'
    union all select 'pg_proc'::regclass, oid, pronamespace from pg_proc
    union all select 'pg_type'::regclass, oid, typnamespace from pg_type where typtype in ('d', 'e', 'r')
), collations(oid, version) as materialized (
    select oid, collversion from pg_collation
    where pg_has_role(collowner, 'USAGE') and (oid < 12000 or oid in (select refobjid from pg_depend where refclassid = 'pg_collation'::regclass))
)
select jsonb_build_object(
    'temp_file_limit', (
        select case when count(*) > 1 then '"Other"' when min(value) is null then '"Unset"' when pg_input_is_valid(min(value), 'int4') then jsonb_build_object('Kibibytes', min(value)::int4) else '"Other"' end
        from (select distinct (select option_value from pg_db_role_setting, pg_options_to_table(setconfig)
                               where setdatabase = d.oid and pg_get_userbyid(setrole)::text = name and option_name = 'temp_file_limit') from unnest($1) name) limits(value)),
    'settings', (select coalesce(jsonb_object_agg(lower(option_name), option_value), '{}')
                 from pg_db_role_setting, pg_options_to_table(setconfig) where setdatabase = d.oid and setrole = 0),
    'extensions', (select coalesce(jsonb_object_agg(extname, extversion), '{}') from pg_extension),
    'outdated_collation', coalesce(case when d.datcollversion <> pg_database_collation_actual_version(d.oid) then d.datcollversion end,
                (select min(version) from collations where version <> pg_collation_actual_version(oid))),
    'schema', case when exists (
        select from objects o join pg_namespace s on s.oid = o.namespace
        where not starts_with(s.nspname, 'pg_') and s.nspname <> 'information_schema' and s.nspname <> all($2)
          and not exists (select from extension_members e where e.classid = o.classid and e.oid = o.oid)) then 'Unmanaged' else 'Empty' end,
    'owners', (select coalesce(jsonb_object_agg(rolname, pg_has_role(r.oid, 'USAGE') and pg_has_role(r.oid, 'SET') or pg_has_role(r.oid, 'MEMBER WITH ADMIN OPTION')), '{}')
               from pg_roles r where r.oid = d.datdba or not starts_with(rolname, 'pg_') and (not rolsuper or pg_has_role(r.oid, 'USAGE'))
                 and exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = r.oid and deptype = 'o' and dbid = d.oid)))
from pg_database d where d.datname = current_database()

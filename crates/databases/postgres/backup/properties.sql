with recursive target as (
    select * from pg_catalog.pg_database where datname = current_database()
), settings as (
    select s.setdatabase, s.setrole, name, case when name in ('local_preload_libraries', 'search_path', 'session_preload_libraries', 'temp_tablespaces') and value <> '' then value else quote_literal(value) end as value
    from pg_catalog.pg_db_role_setting s cross join unnest(s.setconfig) entry cross join lateral (values (split_part(entry, '=', 1), substr(entry, strpos(entry, '=') + 1))) stated(name, value)
), members(classid, objid) as (
    select classid, objid from pg_catalog.pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
), requirements(extension, required) as (
    select objid, refobjid from pg_catalog.pg_depend where classid = 'pg_extension'::regclass and refclassid = 'pg_extension'::regclass and deptype = 'n'
    union select r.extension, d.refobjid from requirements r join pg_catalog.pg_depend d on d.objid = r.required
    where d.classid = 'pg_extension'::regclass and d.refclassid = 'pg_extension'::regclass and d.deptype = 'n'
), statements(step, statement) as (
    select 0, format('COMMENT ON DATABASE :"target" IS %L', shobj_description(oid, 'pg_database')) from target
    union all
    select 1, format('ALTER %s SET %I TO %s', case setrole when 0 then 'DATABASE :"target"' else format('ROLE %I IN DATABASE :"target"', pg_get_userbyid(setrole)) end, name, value)
    from settings join target on oid = setdatabase
    union all
    select 2, 'REVOKE ALL ON DATABASE :"target" FROM PUBLIC' from target where datacl is not null
    union all
    select 3, format('GRANT %s ON DATABASE :"target" TO %s%s', privilege_type, case grantee when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(grantee)) end, case when is_grantable then ' WITH GRANT OPTION' end)
    from target cross join aclexplode(datacl) where grantee <> datdba
    union all
    select 4, format('CREATE SCHEMA IF NOT EXISTS %1$I; ALTER SCHEMA %1$I OWNER TO %2$I', nspname, pg_get_userbyid(nspowner)) from pg_catalog.pg_namespace n
    where nspname <> 'information_schema' and not starts_with(nspname, 'pg_') and not exists (select from members where classid = 'pg_namespace'::regclass and objid = n.oid)
    union all
    select 5 + (select count(*) from requirements r where r.extension = e.oid), format(
        E'SELECT format(\'CREATE EXTENSION IF NOT EXISTS %%I WITH SCHEMA %%I%%s\', %1$L, %2$L, (SELECT format(\' VERSION %%L\', version) FROM pg_catalog.pg_available_extension_versions WHERE name = %1$L AND version = %3$L)) \\gexec',
        e.extname, n.nspname, e.extversion)
    from pg_catalog.pg_extension e join pg_catalog.pg_namespace n on n.oid = e.extnamespace where e.extname <> 'plpgsql'
)
select statement || case when step < 5 then ';' else '' end from statements order by step, statement;

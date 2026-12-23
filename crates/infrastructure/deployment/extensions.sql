with recursive prerequisites(object, requirement) as (
    select objid, refobjid from pg_depend
    where classid = 'pg_extension'::regclass and refclassid = 'pg_extension'::regclass and deptype = 'n'
    union
    select p.object, d.refobjid from prerequisites p join pg_depend d on d.objid = p.requirement
    where d.classid = 'pg_extension'::regclass and d.refclassid = 'pg_extension'::regclass and d.deptype = 'n'
), installed as (
    select e.oid, e.extname, e.extversion, e.extnamespace,
           (select count(*) from prerequisites p where p.object = e.oid) as depth
    from pg_extension e where e.extname <> 'plpgsql'
), namespaces as (
    select extnamespace as oid from installed
    union
    select d.objid from pg_depend d join installed e on e.oid = d.refobjid
    where d.classid = 'pg_namespace'::regclass and d.refclassid = 'pg_extension'::regclass and d.deptype = 'e'
), actor as (
    select datdba as oid, pg_get_userbyid(datdba)::text as name from pg_database where datname = current_database()
), statements as (
    select 0 as phase, e.depth, e.extname::text as name,
           concat_ws(' ', case when n.nspname not in ('public', 'information_schema') and not starts_with(n.nspname, 'pg_')
                               then format('CREATE SCHEMA IF NOT EXISTS %I;', n.nspname) end,
                     format('CREATE EXTENSION %I WITH SCHEMA %I VERSION %L;', e.extname, n.nspname, e.extversion)) as sql
    from installed e join pg_namespace n on n.oid = e.extnamespace
    union all
    select -1, 0, setting,
           format('SET %I TO %L;', setting, current_setting(setting))
    from unnest(ARRAY['extension_control_path', 'dynamic_library_path']) as names(setting)
    where exists (select from installed)
    union all
    select 1, 0, n.nspname,
           case when n.nspowner = a.oid then format('ALTER SCHEMA %I OWNER TO %I;', n.nspname, a.name)
                when has_schema_privilege(a.oid, n.oid, 'USAGE') and has_schema_privilege(a.oid, n.oid, 'CREATE')
                    then format('GRANT USAGE, CREATE ON SCHEMA %I TO %I;', n.nspname, a.name)
                when has_schema_privilege(a.oid, n.oid, 'USAGE') then format('GRANT USAGE ON SCHEMA %I TO %I;', n.nspname, a.name)
                when has_schema_privilege(a.oid, n.oid, 'CREATE') then format('GRANT CREATE ON SCHEMA %I TO %I;', n.nspname, a.name)
           end
    from namespaces s join pg_namespace n on n.oid = s.oid cross join actor a
    where n.nspname <> 'public' and not pg_catalog.starts_with(n.nspname, 'pg_') and n.nspname <> 'information_schema'
)
select sql from statements where sql is not null order by phase, depth, name

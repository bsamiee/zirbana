with database as (
    select * from pg_database where datname = current_database()
), settings(role, name, value) as (
    select setrole, lower(option_name), option_value from database join pg_db_role_setting on setdatabase = oid cross join pg_options_to_table(setconfig)
), collations(oid, version) as materialized (
    select oid, collversion from pg_collation where pg_has_role(collowner, 'USAGE') and (oid < 12000 or oid in (select refobjid from pg_depend where refclassid = 'pg_collation'::regclass))
)
select json_object(
    'temp_file_limit': (
        select case when count(*) = 1 and pg_input_is_valid(min(value), 'int4') then json_object('Kibibytes': min(value)::int4) when count(value) > 0 then to_json('Other'::text) end
        from (select distinct value from unnest($1) login left join settings on role = to_regrole(quote_ident(login)) and name = 'temp_file_limit') limits),
    'settings': coalesce((select json_objectagg(name: value) from settings where role = 0), '{}'),
    'extensions': (select json_objectagg(extname: extversion) from pg_extension),
    'outdated_collation': coalesce(case when datcollversion <> pg_database_collation_actual_version(oid) then datcollversion end,
        (select min(version) from collations where version <> pg_collation_actual_version(oid))),
    'schema': case when exists (
        select from pg_depend d join pg_namespace n on n.oid = refobjid
        where refclassid = 'pg_namespace'::regclass and deptype = 'n' and classid in ('pg_class'::regclass, 'pg_proc'::regclass, 'pg_type'::regclass)
            and not starts_with(nspname, 'pg_') and nspname <> 'information_schema' and nspname <> all($2)
            and not exists (select from pg_depend m where (m.classid, m.objid) = (d.classid, d.objid) and m.deptype in ('e', 'i'))) then 'Unmanaged' end,
    'owners': (
        select json_objectagg(rolname: pg_has_role(r.oid, 'USAGE') and pg_has_role(r.oid, 'SET') or pg_has_role(r.oid, 'MEMBER WITH ADMIN OPTION'))
        from pg_roles r where r.oid = datdba or not starts_with(rolname, 'pg_') and (not rolsuper or pg_has_role(r.oid, 'USAGE'))
            and exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = r.oid and deptype = 'o' and dbid = database.oid))
absent on null) from database

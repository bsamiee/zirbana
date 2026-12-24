with recursive target as (
    select * from pg_database where datname = current_database()
), members(classid, objid) as (
    select classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
), requirements(extension, required) as (
    select objid, refobjid from pg_depend where classid = 'pg_extension'::regclass and refclassid = 'pg_extension'::regclass and deptype = 'n'
    union select r.extension, d.refobjid from requirements r join pg_depend d on d.objid = r.required and d.classid = 'pg_extension'::regclass and d.refclassid = 'pg_extension'::regclass and d.deptype = 'n'
), needed(oid) as (
    select refobjid from target join pg_shdepend s on s.refclassid = 'pg_authid'::regclass and (s.dbid = target.oid or s.classid = 'pg_database'::regclass and s.objid = target.oid)
    union select datdba from target union select setrole from target join pg_db_role_setting on setdatabase = target.oid where setrole <> 0
    union select m.roleid from needed n join pg_auth_members m on m.member = n.oid
), roles as (
    select r.*, quote_ident(r.rolname) as name, shobj_description(r.oid, 'pg_authid') as comment from pg_roles r join needed using (oid) where r.oid >= 16384
), settings as (
    select s.setdatabase, s.setrole, lower(split_part(entry, '=', 1)) as name, substr(entry, strpos(entry, '=') + 1) as value, lower(split_part(entry, '=', 1)) in (select name from pg_settings where context in ('backend', 'superuser-backend')) as is_startup
    from pg_db_role_setting s cross join unnest(s.setconfig) entry
), configured(role, statement) as (
    select case s.setdatabase when 0 then s.setrole end, format('DO %L', format('BEGIN %sEXECUTE format(%L, current_database()); END', case when not is_startup then format('PERFORM pg_catalog.set_config(%L, %L, true); ', s.name, value) end,
               format('ALTER %s SET %I ', subject, s.name) || case when is_startup then replace(format('TO %L', value), '%', '%%') else 'FROM CURRENT' end))
    from settings s left join roles r on r.oid = s.setrole
    cross join lateral (values (case when s.setrole = 0 then 'DATABASE %I' when s.setdatabase = 0 then 'ROLE ' || r.name else format('ROLE %s IN DATABASE %%I', quote_ident(pg_get_userbyid(s.setrole))) end)) o(subject)
    where s.setdatabase = (select oid from target) or s.setdatabase = 0 and r.oid is not null
), schemas as (
    select oid, nspname, nspowner from pg_namespace where oid in (select extnamespace from pg_extension) and nspname <> 'public' and not starts_with(nspname, 'pg_') and oid not in (select objid from members where classid = 'pg_namespace'::regclass)
), prepared(step, statement) as (
    select 0, statement from configured where role is null
    union all select step, format('DO %L', format('BEGIN EXECUTE format(%L, current_database()); END', statement)) from target cross join lateral (
        select 1, format('COMMENT ON DATABASE %%I IS %s', replace(quote_literal(shobj_description(oid, 'pg_database')), '%', '%%')) where shobj_description(oid, 'pg_database') is not null
        union all select 1, 'REVOKE ALL ON DATABASE %I FROM PUBLIC' where datacl is not null
        union all select 2, format('GRANT %s ON DATABASE %%I TO %s%s', string_agg(privilege_type, ', ' order by privilege_type), case grantee when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(grantee)) end, case when is_grantable then ' WITH GRANT OPTION' end)
            from aclexplode(datacl) where grantee <> datdba group by grantee, is_grantable) a(step, statement)
    union all select 3, format('CREATE SCHEMA IF NOT EXISTS %1$I; ALTER SCHEMA %1$I OWNER TO %2$I', nspname, pg_get_userbyid(nspowner)) from schemas
    union all select 4 + (select count(*) from requirements r where r.extension = e.oid), format(
            'DO %L', format('BEGIN EXECUTE concat(%L, (SELECT format('' VERSION %%L'', version) FROM pg_catalog.pg_available_extension_versions WHERE name = %L AND version = %L)); END',
                            format('CREATE EXTENSION IF NOT EXISTS %I WITH SCHEMA %I', e.extname, n.nspname), e.extname, e.extversion))
        from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname <> 'plpgsql'
)
select jsonb_build_object(
    'roles', (select coalesce(jsonb_object_agg(r.rolname, jsonb_build_object('comment', r.comment,
        'create', format('CREATE ROLE %s %s CONNECTION LIMIT %s%s', r.name, concat_ws(' ', case when rolsuper then 'SUPERUSER' end, case when rolcreatedb then 'CREATEDB' end, case when rolcreaterole then 'CREATEROLE' end,
                         case when rolreplication then 'REPLICATION' end, case when rolbypassrls then 'BYPASSRLS' end, case when not rolinherit then 'NOINHERIT' end, case when rolcanlogin then 'LOGIN' end), rolconnlimit, ' VALID UNTIL ' || quote_literal(rolvaliduntil)),
        'finish', array(
            select format('COMMENT ON ROLE %s IS %L', r.name, r.comment) where r.comment is not null
            union all select format('GRANT %I TO %s WITH ADMIN %s, INHERIT %s, SET %s', pg_get_userbyid(m.roleid), r.name, admin_option::text, inherit_option::text, set_option::text) from pg_auth_members m where m.member = r.oid
            union all select statement from configured where role = r.oid
        ))), '{}') from roles r),
    'create', (select concat('CREATE DATABASE %I TEMPLATE template0', replace(concat(format(' OWNER %I ENCODING %L LOCALE_PROVIDER %s LC_COLLATE %L LC_CTYPE %L CONNECTION LIMIT %s', pg_get_userbyid(datdba), pg_encoding_to_char(encoding),
                          case datlocprovider when 'b' then 'builtin' when 'i' then 'icu' else 'libc' end, datcollate, datctype, datconnlimit),
                          case datlocprovider when 'b' then ' BUILTIN_LOCALE ' when 'i' then ' ICU_LOCALE ' end || quote_literal(datlocale), ' ICU_RULES ' || quote_literal(daticurules)), '%', '%%')) from target),
    'schemas', array(select oid::bigint from schemas),
    'prepare', array(select statement from prepared order by step, statement)
)

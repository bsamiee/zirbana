with recursive target as (
    select * from pg_database where datname = current_database()
), requirements(extension, required) as (
    select oid, oid from pg_extension
    union select r.extension, d.refobjid from requirements r join pg_depend d on d.objid = r.required and d.classid = 'pg_extension'::regclass and d.refclassid = 'pg_extension'::regclass and d.deptype = 'n'
), needed(oid) as (
    select refobjid from target join pg_shdepend s on s.refclassid = 'pg_authid'::regclass and (s.dbid = target.oid or s.classid = 'pg_database'::regclass and s.objid = target.oid)
    union select datdba from target union select setrole from target join pg_db_role_setting on setdatabase = target.oid where setrole <> 0
    union select m.roleid from needed n join pg_auth_members m on m.member = n.oid
), roles as (
    select r.*, quote_ident(r.rolname) as name, shobj_description(r.oid, 'pg_authid') as comment from pg_roles r join needed using (oid) where r.oid >= 16384
), configured(role, is_local, statement) as (
    select s.setrole, s.setdatabase <> 0,
           case when o.name in ('dynamic_library_path', 'extension_control_path')
                then format('SELECT pg_catalog.set_config(%1$L, %2$L, false); ALTER %3$s SET %1$I FROM CURRENT', o.name, o.value, o.subject)
                when o.name in ('local_preload_libraries', 'output_plugin_libraries', 'search_path', 'session_preload_libraries', 'temp_tablespaces')
                then format('ALTER %s SET %I TO %s', o.subject, o.name, (select coalesce(string_agg(quote_literal(coalesce(replace(item[1], '""', '"'), item[2])), ', ' order by position), '''''')
                    from regexp_matches(o.value, '"((?:[^"]|"")*)"|([^\s,]+)', 'g') with ordinality items(item, position)))
                else format('ALTER %s SET %I TO %L', o.subject, o.name, o.value) end
    from pg_db_role_setting s cross join unnest(s.setconfig) entry cross join lateral (values (split_part(entry, '=', 1), substr(entry, strpos(entry, '=') + 1),
        concat_ws(' IN ', 'ROLE ' || quote_ident(pg_get_userbyid(nullif(s.setrole, 0))), case when s.setdatabase <> 0 then 'DATABASE :"DBNAME"' end))) o(name, value, subject)
    where s.setdatabase = 0 or not $1 and s.setdatabase = (select oid from target)
), schemas as (
    select oid, nspname, nspowner from pg_namespace n where oid in (select extnamespace from pg_extension) and nspname <> 'public' and not starts_with(nspname, 'pg_')
        and not exists (select from pg_depend where classid = 'pg_namespace'::regclass and objid = n.oid and deptype = 'e')
), prepared(step, statement) as (
    select 0, format('REVOKE ALL ON DATABASE :"DBNAME" FROM PUBLIC, %I', pg_get_userbyid(datdba)) from target where datacl is not null
    union all select 1, format('GRANT %s ON DATABASE :"DBNAME" TO %s%s', string_agg(distinct privilege_type, ', '), case grantee when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(grantee)) end, case when is_grantable then ' WITH GRANT OPTION' end)
        from target cross join aclexplode(datacl) group by grantee, is_grantable
    union all select case when role in (0, datdba) then 3 else 2 end, statement from configured cross join target where is_local
    union all select 4, format('CREATE SCHEMA IF NOT EXISTS %1$I; ALTER SCHEMA %1$I OWNER TO %2$I', nspname, pg_get_userbyid(nspowner)) from schemas
    union all select 4 + (select count(*) from requirements r where r.extension = e.oid), format(
            'DO %L', format('BEGIN EXECUTE concat(%L, (SELECT format('' VERSION %%L'', version) FROM pg_catalog.pg_available_extension_versions WHERE name = %L AND version = %L)); END',
                            format('CREATE EXTENSION IF NOT EXISTS %I WITH SCHEMA %I', e.extname, n.nspname), e.extname, e.extversion))
        from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname <> 'plpgsql'
)
select jsonb_build_object(
    'roles', (select coalesce(jsonb_object_agg(r.rolname, jsonb_build_object('comment', r.comment,
        'create', format('CREATE ROLE %s %s CONNECTION LIMIT %s%s', r.name, concat_ws(' ', case when rolsuper then 'SUPERUSER' end, case when rolcreatedb then 'CREATEDB' end, case when rolcreaterole then 'CREATEROLE' end,
                         case when rolreplication then 'REPLICATION' end, case when rolbypassrls then 'BYPASSRLS' end, case when not rolinherit then 'NOINHERIT' end, case when rolcanlogin then 'LOGIN' end), rolconnlimit,
                         ' VALID UNTIL ' || quote_literal(to_jsonb(rolvaliduntil) #>> '{}')),
        'finish', array(
            select format('COMMENT ON ROLE %s IS %L', r.name, r.comment) where r.comment is not null
            union all select format('GRANT %I TO %s WITH ADMIN %s, INHERIT %s, SET %s', pg_get_userbyid(m.roleid), r.name, bool_or(admin_option)::text, bool_or(inherit_option)::text, bool_or(set_option)::text)
                from pg_auth_members m where m.member = r.oid group by m.roleid
            union all select statement from configured where role = r.oid and not is_local order by 1
        ))), '{}') from roles r),
    'create', (select concat('CREATE DATABASE %I TEMPLATE template0', replace(concat(format(' OWNER %I ENCODING %L LOCALE_PROVIDER %s LC_COLLATE %L LC_CTYPE %L CONNECTION LIMIT %s', pg_get_userbyid(datdba), pg_encoding_to_char(encoding),
                          case datlocprovider when 'b' then 'builtin' when 'i' then 'icu' else 'libc' end, datcollate, datctype, case when $1 then -1 else datconnlimit end),
                          case datlocprovider when 'b' then ' BUILTIN_LOCALE ' when 'i' then ' ICU_LOCALE ' end || quote_literal(datlocale), ' ICU_RULES ' || quote_literal(daticurules)), '%', '%%')) from target),
    'comment', (select shobj_description(oid, 'pg_database') from target),
    'schemas', array(select oid::bigint from schemas),
    'prepare', array(select statement from prepared where step > 2 order by step, statement),
    'access', array(select statement from prepared where step < 3 and not $1 order by step, statement)
)

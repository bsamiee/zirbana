with recursive target as (
    select * from pg_catalog.pg_database where datname = current_database()
), needed(oid) as (
    select refobjid from target join pg_catalog.pg_shdepend s on s.dbid = target.oid or s.classid = 'pg_database'::regclass and s.objid = target.oid
    where s.refclassid = 'pg_authid'::regclass
    union select datdba from target
    union select setrole from target join pg_catalog.pg_db_role_setting on setdatabase = target.oid where setrole <> 0
    union select m.roleid from needed n join pg_catalog.pg_auth_members m on m.member = n.oid
), roles as (
    select r.*, shobj_description(r.oid, 'pg_authid') as comment from pg_catalog.pg_roles r join needed using (oid) where r.oid >= 16384
), settings as (
    select s.setdatabase, s.setrole, name, case when name in ('local_preload_libraries', 'search_path', 'session_preload_libraries', 'temp_tablespaces') and value <> '' then value else quote_literal(value) end as value
    from pg_catalog.pg_db_role_setting s cross join unnest(s.setconfig) entry cross join lateral (values (split_part(entry, '=', 1), substr(entry, strpos(entry, '=') + 1))) stated(name, value)
), statements(step, statement) as (
    select 0, format(E'SELECT %L WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = %L) \\gexec', concat_ws('; ',
        format('CREATE ROLE %I %s CONNECTION LIMIT %s%s', rolname, concat_ws(' ',
            case when rolsuper then 'SUPERUSER' end, case when rolcreatedb then 'CREATEDB' end, case when rolcreaterole then 'CREATEROLE' end, case when rolreplication then 'REPLICATION' end,
            case when rolbypassrls then 'BYPASSRLS' end, case when not rolinherit then 'NOINHERIT' end, case when rolcanlogin then 'LOGIN' end), rolconnlimit, ' VALID UNTIL ' || quote_literal(rolvaliduntil)),
        format('COMMENT ON ROLE %I IS %L', rolname, comment),
        (select string_agg(format('ALTER ROLE %I SET %I TO %s', rolname, name, value), '; ') from settings where setdatabase = 0 and setrole = roles.oid)
    ), rolname) from roles
    union all
    select 1, format(E'SELECT %L WHERE NOT pg_catalog.pg_has_role(%L, %L, ''MEMBER'') \\gexec',
                     format('GRANT %I TO %I WITH ADMIN %s, INHERIT %s, SET %s', g.rolname, r.rolname, admin_option::text, inherit_option::text, set_option::text), r.rolname, g.rolname)
    from pg_catalog.pg_auth_members m join roles r on r.oid = m.member join pg_catalog.pg_roles g on g.oid = m.roleid
    union all
    select 2, format('CREATE DATABASE :"target" TEMPLATE template0 OWNER %I ENCODING %L LOCALE_PROVIDER %s LC_COLLATE %L LC_CTYPE %L CONNECTION LIMIT %s', pg_get_userbyid(datdba), pg_encoding_to_char(encoding),
                     case datlocprovider when 'b' then 'builtin' when 'i' then 'icu' else 'libc' end, datcollate, datctype, datconnlimit)
              || case datlocprovider when 'b' then format(' BUILTIN_LOCALE %L', datlocale) when 'i' then format(' ICU_LOCALE %L', datlocale) else '' end || coalesce(' ICU_RULES ' || quote_literal(daticurules), '') from target
)
select statement || case step when 2 then ';' else '' end from statements order by step, statement;

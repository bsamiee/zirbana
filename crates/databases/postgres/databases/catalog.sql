with marks(classid, oid, claim, adopted_from, is_pending) as (
    select classoid, objoid, case mark ->> 'owner' when $1 then 'own' else 'another' end, mark ->> 'adopted_from', (mark ->> 'settings_pending')::boolean
    from pg_shdescription cross join lateral (select case when description is json object then description::jsonb end) m(mark) where mark ->> 'owner' is not null
), accounts as (
    select a.*, r.*, to_regrole(quote_ident(principal))::oid as principal_oid, rolsuper and rolname <> current_user as is_superuser
    from pg_roles a left join jsonb_to_recordset($3) r(name text, principal text, is_assumed boolean, databases text[]) on name = rolname
    where name is not null or $4 and not starts_with(rolname, 'pg_') and rolname <> current_user
), memberships as (
    select member, roleid::regrole::name as role, m.grantor, (roleid = principal_oid and inherit_option and not admin_option and set_option = is_assumed) is true as is_principal
    from pg_auth_members m join accounts on accounts.oid = member where rolname <> current_user
), settings(role, database, name, value) as materialized (
    select setrole, setdatabase, option_name, option_value from pg_db_role_setting cross join pg_options_to_table(setconfig) where setrole <> 0
), holdings(role, use, database) as (
    select refobjid, case deptype when 'o' then 'owner' else 'grantee' end, datname::text
    from pg_shdepend join pg_database d on d.oid = case classid when 'pg_database'::regclass then objid else dbid end
    where refclassid = 'pg_authid'::regclass and (deptype = 'o' or deptype = 'a' and datallowconn and classid <> 'pg_default_acl'::regclass and (current_setting('is_superuser')::boolean
        or classid = 'pg_database'::regclass and exists (select from aclexplode(datacl) where grantee = refobjid and pg_has_role(grantor, 'USAGE'))))
    union select datdba, 'owner', datname from pg_database
)
select json_object(
    'major': current_setting('server_version_num')::int / 10000,
    'max_connections': current_setting('max_connections')::int,
    'reserved_connections': current_setting('superuser_reserved_connections')::int + current_setting('reserved_connections')::int,
    'library_paths': (select json_objectagg(name: setting) from pg_settings where name = any($5)),
    'databases': (
        select json_objectagg(datname: json_object('owner': pg_get_userbyid(datdba), 'adopted_from': adopted_from, 'claim': claim, 'settings_drifted': is_pending absent on null))
        from pg_database d left join marks m on (m.classid, m.oid) = ('pg_database'::regclass, d.oid) where datname = any($2)),
    'roles': (
        select json_objectagg(rolname: json_object(
            'claim': claim,
            'login': case
                when not rolcanlogin and exists (select from pg_stat_activity where usesysid = a.oid) then 'drifted'
                when not rolcanlogin or principal is not null and rolconnlimit = 0 then 'disabled'
                when principal is not null and not exists (select from memberships where member = a.oid and is_principal) then 'membership_mismatch' else 'active' end,
            'password': case when rolpassword is null or rolvaliduntil <> 'infinity' then to_json('missing'::text)
                when starts_with(rolpassword, 'SCRAM-SHA-256$') then json_object('scram': rolpassword) else to_json('hidden'::text) end,
            'connection_limit': nullif(rolconnlimit, -1),
            'excess': array(
                select json_object('attribute': attribute) from (values
                    (is_superuser, 'SUPERUSER'), (rolcreatedb, 'CREATEDB'), (rolcreaterole, 'CREATEROLE'), (rolreplication, 'REPLICATION'), (rolbypassrls, 'BYPASSRLS')) attributes(is_set, attribute)
                where is_set and rolname <> current_user
                union all select json_object('membership': json_object('role': m.role, 'grantor': pg_get_userbyid(grantor), 'is_revocable': pg_has_role(grantor, 'USAGE')))
                from memberships m where member = a.oid and not is_principal),
            'settings_drifted': is_pending is true or principal_oid is not null and exists (
                select from (select database, name, value from settings where role = principal_oid and name <> 'role' union all select 0, 'role', principal where is_assumed) expected
                full join (select database, name, value from settings where role = a.oid) observed using (database, name) where expected.value is distinct from observed.value),
            'undeclared_databases': array(select database from holdings where role = a.oid and use = 'grantee' and (database = any(databases)) is not true order by 1),
            'uses': array(
                select to_json(use) from (values (is_superuser, 'superuser'), (not pg_has_role(a.oid, 'MEMBER WITH ADMIN OPTION'), 'unadministered')) uses(is_use, use) where is_use
                union all select json_object(use: database) from holdings where role = a.oid and (database = any(databases)) is not true)
        absent on null)) from accounts a left join marks m on (m.classid, m.oid) = ('pg_authid'::regclass, a.oid))
absent on null)

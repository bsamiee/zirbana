settings as materialized (
    select rolname::text as login, setdatabase, option_name as name, option_value as value
    from pg_catalog.pg_db_role_setting join pg_catalog.pg_roles on oid = setrole
    cross join lateral pg_catalog.pg_options_to_table(setconfig) where rolname::text in ($1, $2)
), wanted as (
    select setdatabase, name, value from settings where login = $1 and name <> 'role'
    union all select 0::oid, 'role', $1
), changes as (
    select format('GRANT %I TO %I WITH INHERIT TRUE, SET TRUE', $1, $2) as statement
    where not exists (
        select from pg_catalog.pg_auth_members
        where member = to_regrole(quote_ident($2)) and roleid = to_regrole(quote_ident($1)) and inherit_option and set_option
    )
    union all select distinct format(template, quote_ident(pg_get_userbyid(grantor)), format('REVOKE ALL ON DATABASE %I FROM %I', datname, $2))
    from pg_catalog.pg_database cross join aclexplode(datacl) cross join revoking
    where grantee = to_regrole(quote_ident($2)) and grantee <> datdba and pg_has_role(grantor, 'USAGE')
    union all select format('ALTER ROLE %I CONNECTION LIMIT %s', $2, $3::int) from pg_catalog.pg_roles where rolname::text = $2 and rolconnlimit <> $3
    union all select case
        when w.value is null then format('ALTER ROLE %I%s RESET %I', $2, scope, name)
        when p.vartype = 'string' and name <> 'role' then format('SELECT pg_catalog.set_config(%3$L, %4$L, true); ALTER ROLE %1$I%2$s SET %3$I FROM CURRENT', $2, scope, name, w.value)
        else format('ALTER ROLE %I%s SET %I TO %L', $2, scope, name, w.value) end
    from wanted w full join (select * from settings where login = $2) held using (setdatabase, name)
    left join pg_catalog.pg_settings p using (name)
    left join pg_catalog.pg_database d on d.oid = setdatabase
    cross join lateral (values (' IN DATABASE ' || quote_ident(d.datname))) database_scope(scope)
    where w.value is distinct from held.value
)
select string_agg(statement, '; ') from changes having count(*) > 0

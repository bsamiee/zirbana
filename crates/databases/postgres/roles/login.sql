with settings as materialized (
    select rolname::text as login, setdatabase, option_name as name, option_value as value
    from pg_catalog.pg_db_role_setting join pg_catalog.pg_roles on oid = setrole
    cross join lateral pg_catalog.pg_options_to_table(setconfig) where rolname::text in ($1, $2)
), desired as (
    select setdatabase, name, value from settings where login = $1 and name <> 'role'
    union all select 0::oid, 'role', $1 where $4
), observed as (
    select setdatabase, name, value from settings where login = $2
), changes as (
    select format('GRANT %I TO %I WITH INHERIT TRUE, SET %s', $1, $2, $4::text) as statement
    where not exists (
        select from pg_catalog.pg_auth_members
        where member = to_regrole(quote_ident($2)) and roleid = to_regrole(quote_ident($1)) and inherit_option and set_option = $4
    )
    union all select format('ALTER ROLE %I CONNECTION LIMIT %s', $2, $3::int) from pg_catalog.pg_roles where rolname::text = $2 and rolconnlimit <> $3
    union all select case
        when d.value is null then format('ALTER ROLE %I%s RESET %I', $2, scope, name)
        when s.vartype = 'string' and name <> 'role' then format('SELECT pg_catalog.set_config(%3$L, %4$L, true); ALTER ROLE %1$I%2$s SET %3$I FROM CURRENT', $2, scope, name, d.value)
        else format('ALTER ROLE %I%s SET %I TO %L', $2, scope, name, d.value) end
    from desired d full join observed o using (setdatabase, name)
    left join pg_catalog.pg_settings s using (name)
    left join pg_catalog.pg_database on oid = setdatabase
    cross join lateral (values (' IN DATABASE ' || quote_ident(datname))) database_scope(scope)
    where d.value is distinct from o.value
)
select string_agg(statement, '; ') from changes having count(*) > 0

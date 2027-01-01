with settings(role, database, name, value) as materialized (
    select rolname::text, setdatabase, option_name, option_value from pg_db_role_setting join pg_roles on oid = setrole cross join pg_options_to_table(setconfig) where rolname::text in ($1, $2)
), changes(statement) as (
    select format('GRANT %I TO %I WITH ADMIN FALSE, INHERIT TRUE, SET %s', $1, $2, $3::text) where not exists (
        select from pg_auth_members where member = to_regrole(quote_ident($2)) and roleid = to_regrole(quote_ident($1)) and inherit_option and not admin_option and set_option = $3)
    union all
    select case
        when d.value is null then format('ALTER ROLE %I%s RESET %I', $2, scope, name)
        when vartype = 'string' and name <> 'role' then format('SELECT pg_catalog.set_config(%3$L, %4$L, true); ALTER ROLE %1$I%2$s SET %3$I FROM CURRENT', $2, scope, name, d.value)
        else format('ALTER ROLE %I%s SET %I TO %L', $2, scope, name, d.value) end
    from (select database, name, value from settings where role = $1 and name <> 'role' union all select 0::oid, 'role', $1 where $3) d
    full join (select database, name, value from settings where role = $2) o using (database, name)
    left join pg_settings s using (name) left join pg_database on oid = database cross join concat(' IN DATABASE ' || quote_ident(datname)) scope
    where d.value is distinct from o.value
)
select string_agg(statement, '; ') from changes having count(*) > 0

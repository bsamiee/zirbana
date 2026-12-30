, access_lists(classid, oid, holder, command, columns, category, routine, is_open, owner, successor, acl) as (
    select classid, oid, oid, '', columns, category, routine, columns = '', owner, owner, acl from objects where schema = quote_ident($2)::regnamespace
), grantees as (
    select *, true as is_exact from granted_roles
    union all
    select oid, rolname::text, quote_ident(rolname), null, null, null, true from pg_roles cross join lateral shobj_description(oid, 'pg_authid') comment
    where case when comment is json object then comment::jsonb ->> 'owner' end = $3 and rolname::text not in (select role from granted_roles)
    union all select 0, null, 'PUBLIC', null, null, null, true
), other_changes(rank, classid, holder, step, statement) as (
    select 0, 0::oid, oid, 0, format('GRANT CONNECT ON DATABASE %I TO %s', current_database(), name) from granted_roles where not has_database_privilege(oid, current_database(), 'CONNECT')
)

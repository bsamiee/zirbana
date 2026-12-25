restrictions(role, action) as (
    select rolname, format('ALTER ROLE %I %s', rolname, attributes)
    from pg_roles cross join concat_ws(' ', case when rolsuper then 'NOSUPERUSER' end, case when rolcreatedb then 'NOCREATEDB' end, case when rolcreaterole then 'NOCREATEROLE' end,
                                       case when rolreplication then 'NOREPLICATION' end, case when rolbypassrls then 'NOBYPASSRLS' end) attributes where attributes <> ''
    union all
    select pg_get_userbyid(member), format('REVOKE %I FROM %I GRANTED BY %I CASCADE', pg_get_userbyid(roleid), pg_get_userbyid(member), pg_get_userbyid(grantor))
    from pg_auth_members where pg_has_role(grantor, 'USAGE')
)

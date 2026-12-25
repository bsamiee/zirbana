with recursive target as (
    select oid, nspowner as owner, nspacl as acl from pg_namespace where nspname = $1
), stated(role, tables, sequences, routines) as (
    select key, array(select jsonb_array_elements_text(value -> 'tables')), array(select jsonb_array_elements_text(value -> 'sequences')),
           case jsonb_typeof(value -> 'routines') when 'array' then array(select jsonb_array_elements_text(value -> 'routines')) end
    from jsonb_each($3)
), roles(oid, role, name, is_granted, tables, sequences, routines) as (
    select r.oid, rolname::text, quote_ident(rolname), role is not null, tables, sequences, routines
    from pg_roles r cross join target t left join stated on role = rolname
    where r.oid <> t.owner and (role is not null or shobj_description(r.oid, 'pg_authid') = $2 and exists (select from aclexplode(t.acl) where grantee = r.oid))
), granted(classid, oid, holder, command, kind, columns, wish, owner, successor, acl) as (
    select classid, oid, oid, '', kind, '', wish, owner, owner, coalesce(acl, acldefault(type, owner)) from (
        select 'pg_namespace'::regclass::oid, oid, 'n'::"char", 'SCHEMA', '', owner, acl from target
        union all select 'pg_class'::regclass, c.oid, case relkind when 'S' then 's' else 'r' end::"char", case relkind when 'S' then 'SEQUENCE' else 'TABLE' end, '', relowner, relacl
            from pg_class c join target t on t.oid = relnamespace where relkind in ('r', 'p', 'v', 'm', 'f', 'S')
        union all select 'pg_proc'::regclass, p.oid, 'f', 'ROUTINE', proname, proowner, proacl from pg_proc p join target t on t.oid = pronamespace
    ) objects(classid, oid, type, kind, wish, owner, acl)
), wishes(id, role, name, privileges, is_exact) as (
    select id, r.oid, name, coalesce(case when is_granted then case kind when 'SCHEMA' then '{USAGE}' when 'TABLE' then tables when 'SEQUENCE' then sequences when 'ROUTINE' then case when routines is null or wish = any(routines) then '{EXECUTE}'::text[] end end end, '{}'), true
    from acls cross join roles r
), others(rank, classid, holder, step, statement) as (
    select 0, 0::oid, oid, 0, case when is_granted then format('GRANT CONNECT ON DATABASE %I TO %s', current_database(), name) else format('REVOKE CONNECT ON DATABASE %I FROM %s', current_database(), name) end
    from roles where case when is_granted then not has_database_privilege(oid, current_database(), 'CONNECT') else role <> all($4::text[]) end
)

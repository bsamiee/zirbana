with recursive target as (
    select oid, nspowner as owner, coalesce(nspacl, acldefault('n', nspowner)) as acl from pg_namespace where oid = quote_ident($1)::regnamespace
), allowed(category, kind) as (values
    ('schema', 'SCHEMA'), ('table', 'TABLE'), ('sequence', 'SEQUENCE'), ('routine', 'ROUTINE')
), roles(oid, role, name, is_granted, tables, sequences, routines) as (
    select r.oid, rolname::text, quote_ident(rolname), key is not null, tables, sequences, routines
    from pg_roles r cross join target t left join (jsonb_each($3) cross join jsonb_to_record(value) stated(tables text[], sequences text[], routines text[])) on key = rolname
    where r.oid <> t.owner and (key is not null or shobj_description(r.oid, 'pg_authid') = $2 and exists (select from aclexplode(t.acl) where grantee = r.oid))
), granted(classid, oid, holder, command, columns, category, scope, owner, successor, acl) as (
    select 'pg_namespace'::regclass::oid, oid, oid, '', '', 'schema', '', owner, owner, acl from target
    union all select 'pg_class'::regclass, c.oid, c.oid, '', '', case relkind when 'S' then 'sequence' else 'table' end, '', relowner, relowner,
                     coalesce(relacl, acldefault(case relkind when 'S' then 's' else 'r' end::"char", relowner)) from pg_class c join target t on t.oid = relnamespace where relkind in ('r', 'p', 'v', 'm', 'f', 'S')
    union all select 'pg_proc'::regclass, p.oid, p.oid, '', '', 'routine', proname, proowner, proowner, coalesce(proacl, acldefault('f', proowner)) from pg_proc p join target t on t.oid = pronamespace
), wanted(id, role, name, privileges, is_exact) as (
    select id, r.oid, name, case when not is_granted or category = 'routine' and scope <> all(routines) then '{}'
                                 when category = 'schema' then '{USAGE}' when category = 'table' then tables when category = 'sequence' then sequences else '{EXECUTE}' end, true
    from acls cross join roles r
), other_changes(rank, classid, holder, step, statement) as (
    select 0, 0::oid, oid, 0, format(case when is_granted then 'GRANT CONNECT ON DATABASE %I TO %s' else 'REVOKE CONNECT ON DATABASE %I FROM %s' end, current_database(), name)
    from roles where case when is_granted then not has_database_privilege(oid, current_database(), 'CONNECT') else role <> all($4::text[]) end
)

with target as (
    select n.oid, n.nspname, n.nspowner, n.nspacl from pg_namespace n where n.nspname = $1
), stated(role, tables, sequences, routines) as (
    select key, array(select jsonb_array_elements_text(value -> 'tables')), array(select jsonb_array_elements_text(value -> 'sequences')),
           case jsonb_typeof(value -> 'routines') when 'array' then array(select jsonb_array_elements_text(value -> 'routines')) end
    from jsonb_each($3)
), roles as (
    select r.oid, r.rolname, quote_ident(r.rolname) as name, s.role is not null as is_granted, coalesce(s.tables, '{}') as tables, coalesce(s.sequences, '{}') as sequences, s.routines
    from pg_roles r cross join target t left join stated s on s.role = r.rolname
    where r.oid <> t.nspowner and (s.role is not null or shobj_description(r.oid, 'pg_authid') = $2 and exists (select from aclexplode(t.nspacl) a where a.grantee = r.oid))
), objects(kind, oid, name, routine, owner, acl) as (
    select 'SCHEMA', oid, quote_ident(nspname), null::name, nspowner, nspacl from target
    union all select case c.relkind when 'S' then 'SEQUENCE' else 'TABLE' end, c.oid, c.oid::regclass::text, null, c.relowner, c.relacl from pg_class c join target t on t.oid = c.relnamespace where c.relkind in ('r', 'p', 'v', 'm', 'f', 'S')
    union all select 'ROUTINE', p.oid, (pg_identify_object('pg_proc'::regclass, p.oid, 0)).identity, p.proname, p.proowner, p.proacl from pg_proc p join target t on t.oid = p.pronamespace
), wanted as (
    select o.kind, o.name as object, o.owner, o.acl, r.oid as role, r.name, case when not r.is_granted then '{}'
        else case o.kind when 'SCHEMA' then '{USAGE}' when 'TABLE' then r.tables when 'SEQUENCE' then r.sequences else case when r.routines is null or o.routine::text = any(r.routines) then '{EXECUTE}' else '{}' end::text[] end end::text[] as privileges
    from objects o cross join roles r where r.oid <> o.owner
), statements(step, statement) as (
    select 0, format('REVOKE %s ON %s %s FROM %s GRANTED BY %I', a.privilege_type, w.kind, w.object, w.name, pg_get_userbyid(a.grantor)) from wanted w cross join aclexplode(w.acl) a where a.grantee = w.role and a.privilege_type <> all(w.privileges)
    union all select 0, format('REVOKE CONNECT ON DATABASE %I FROM %s', current_database(), name) from roles where not is_granted and rolname <> all($4::text[])
    union all select 1, format('GRANT CONNECT ON DATABASE %I TO %s', current_database(), name) from roles where is_granted and not has_database_privilege(oid, current_database(), 'CONNECT')
    union all select 1, format('GRANT %s ON %s %s TO %s', privilege, w.kind, w.object, w.name) from wanted w cross join unnest(w.privileges) privilege
        where not exists (select from aclexplode(w.acl) a where a.grantee = w.role and a.privilege_type = privilege)
)
select string_agg(statement, '; ' order by step, statement) from statements having count(*) > 0

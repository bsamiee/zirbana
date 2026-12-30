, categories(category, type, kind) as (values
    ('database', 'd'::"char", 'DATABASE'), ('schema', 'n', 'SCHEMA'), ('table', 'r', 'TABLE'), ('sequence', 'S', 'SEQUENCE'), ('routine', 'f', 'ROUTINE'), ('query', 'f', 'ROUTINE')
), objects(classid, oid, schema, owner, category, columns, routine, acl) as (
    select 'pg_namespace'::regclass::oid, oid, oid, nspowner, 'schema', '', null, coalesce(nspacl, acldefault('n', nspowner)) from pg_namespace
    union all select 'pg_class'::regclass, oid, relnamespace, relowner, case relkind when 'S' then 'sequence' else 'table' end, '', null,
                     coalesce(relacl, acldefault(case relkind when 'S' then 's' else 'r' end::"char", relowner)) from pg_class where relkind in ('r', 'p', 'v', 'm', 'f', 'S')
    union all select 'pg_class'::regclass, attrelid, relnamespace, relowner, 'table', format(' (%I)', attname), null, attacl from pg_attribute join pg_class c on c.oid = attrelid where attacl is not null
    union all select 'pg_proc'::regclass, oid, pronamespace, proowner, case when provolatile <> 'v' and not prosecdef then 'query' else 'routine' end, '', proname, coalesce(proacl, acldefault('f', proowner)) from pg_proc
), granted_roles(oid, role, name, tables, sequences, routines) as (
    select oid, key, quote_ident(rolname), tables, sequences, routines from jsonb_each($1) join pg_roles on rolname = key cross join jsonb_to_record(value) privileges(tables text[], sequences text[], routines jsonb)
), acls as (
    select row_number() over () as id, concat(kind, case when command <> '' then 'S' end) as object, l.*
    from (select distinct command, columns, category, routine, is_open, owner, successor, acl from access_lists) l join categories using (category)
), desired(id, role, name, privileges, is_exact) as (
    select id, g.oid, name, coalesce(case when tables is not null and is_open then case category when 'table' then tables when 'sequence' then sequences when 'schema' then '{USAGE}'
        when 'database' then array_remove(array['CONNECT', case when 'INSERT' = any(tables) then 'TEMPORARY' end], null)
        else case when routines = '"all"' or routines = '"queries"' and category = 'query' or routines -> 'named' ? routine then '{EXECUTE}'::text[] end end end, '{}'), is_exact
    from acls cross join grantees g
), entries(id, successor, grantor, grantee, privilege, is_grantable) as (
    select id, successor, case grantor when owner then successor else grantor end, case grantee when owner then successor else grantee end, privilege_type, is_grantable from acls cross join aclexplode(acl)
), revocable as (
    select * from entries where grantor = successor
    union select e.* from revocable r join entries e using (id, privilege)
    where r.is_grantable and e.grantor = r.grantee and not exists (select from desired where id = r.id and role = r.grantee)
), corrections(id, step, action, party, grantor) as (
    select id, 0, format('REVOKE %s%s', case when is_desired then 'GRANT OPTION FOR ' end, string_agg(privilege || columns, ', ' order by privilege)),
           format('FROM %s%s', name, case when grantor = successor then ' CASCADE' end), case when grantor <> successor then quote_ident(pg_get_userbyid(grantor)) end
    from desired join revocable using (id) join acls using (id, successor) cross join lateral (select privilege = any(privileges)) p(is_desired)
    where grantee = role and role <> successor and is_exact and (is_grantable or not is_desired) group by id, is_desired, name, grantor, successor
    union all
    select id, 1, format('GRANT %s', string_agg(p.privilege, ', ' order by p.privilege)), format('TO %s', name), null from desired d cross join unnest(privileges) p(privilege)
    where not exists (select from entries e where e.id = d.id and e.grantee = d.role and e.privilege = p.privilege and (e.grantor = e.successor or not is_exact)) group by id, name
), changes(rank, classid, holder, step, statement) as (
    select case classid when 'pg_database'::regclass then 0 when 0 then 1 when 'pg_namespace'::regclass then 2 else 3 end, classid, holder, step,
           case when grantor is null then statement else format(template, grantor, statement) end
    from corrections join acls using (id) join access_lists l using (command, columns, category, is_open, owner, successor, acl) cross join granted_by
    cross join lateral (select concat(command, action, ' ON ', object, ' ' || (pg_identify_object(nullif(classid, 0), oid, 0)).identity, ' ', party)) correction(statement)
    where l.routine is not distinct from acls.routine
    union all select * from other_changes
)
select string_agg(statement, '; ' order by step nulls first, statement) from changes group by rank, classid, holder order by rank, classid, holder

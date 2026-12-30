with held(classid, oid, kind, name, owner, acl, is_routine) as (
    select 'pg_catalog.pg_namespace'::regclass::oid, oid, 'SCHEMA', quote_ident(nspname), nspowner, coalesce(nspacl, acldefault('n', nspowner)), false from pg_catalog.pg_namespace where nspname = $1
    union all
    select 'pg_catalog.pg_class'::regclass, c.oid, case c.relkind when 'S' then 'SEQUENCE' else 'TABLE' end, c.oid::regclass::text, c.relowner, coalesce(c.relacl, acldefault(case c.relkind when 'S' then 's' else 'r' end::"char", c.relowner)), false
    from pg_catalog.pg_class c join pg_catalog.pg_namespace n on n.oid = c.relnamespace where n.nspname = $1 and c.relowner = n.nspowner and c.relkind in ('r', 'p', 'v', 'm', 'S', 'f')
    union all
    select 'pg_catalog.pg_class'::regclass, c.oid, 'TABLE', c.oid::regclass::text, c.relowner, a.attacl, false
    from pg_catalog.pg_attribute a join pg_catalog.pg_class c on c.oid = a.attrelid join pg_catalog.pg_namespace n on n.oid = c.relnamespace where n.nspname = $1 and c.relowner = n.nspowner and a.attacl is not null
    union all
    select 'pg_catalog.pg_proc'::regclass, p.oid, 'ROUTINE', p.oid::regprocedure::text, p.proowner, coalesce(p.proacl, acldefault('f', p.proowner)), true
    from pg_catalog.pg_proc p join pg_catalog.pg_namespace n on n.oid = p.pronamespace where n.nspname = $1 and p.proowner = n.nspowner and p.prokind <> 'a'
), objects as (
    select * from held where name <> all($3)
        and not exists (select from pg_catalog.pg_depend d where d.classid = held.classid and d.objid = held.oid and d.refclassid = 'pg_catalog.pg_extension'::regclass and d.deptype = 'e')
), grants as (
    select kind, name, is_routine, kind = 'SCHEMA' or is_routine as is_callable, grantee, pg_get_userbyid(grantee) as role from objects cross join lateral aclexplode(acl) where grantee <> owner
)
select string_agg(statement, '; ' order by statement) from (
    select distinct format('REVOKE ALL ON %s %s FROM %s CASCADE', kind, name, case grantee when 0 then 'PUBLIC' else quote_ident(role) end) from grants
    where case $2 when 'withheld_routines' then is_routine and grantee = 0 when 'public_routines' then not (is_callable and grantee = 0) when 'owner' then true else false end
    union all
    select format('GRANT %s ON %s %s TO PUBLIC', case kind when 'SCHEMA' then 'USAGE' else 'EXECUTE' end, kind, name) from objects
    where $2 = 'public_routines' and (kind = 'SCHEMA' or is_routine) and not exists (select from aclexplode(acl) where grantee = 0 and privilege_type in ('USAGE', 'EXECUTE'))
) changes(statement)

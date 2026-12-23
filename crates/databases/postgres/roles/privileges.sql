with recursive target as (
    select d.oid as database, d.datdba as owner, d.datacl,
           (select oid from pg_roles where rolname = $2) as writer,
           (select oid from pg_roles where rolname = $3) as reader
    from pg_database d where d.datname = $1
), inherited as (
    select oid, rolname from pg_roles where rolname::text = any($6)
), extension_members(classid, objid) as (
    select d.classid, d.objid from pg_depend d
    where d.refclassid = 'pg_extension'::regclass and d.deptype = 'e'
    union
    select d.classid, d.objid from extension_members m
    join pg_depend d on d.refclassid = m.classid and d.refobjid = m.objid
    where d.deptype = 'i'
), namespaces as (
    select n.* from pg_namespace n
    where n.nspname not like 'pg\_%' escape '\' and n.nspname <> 'information_schema'
), managed_namespaces as (
    select n.* from namespaces n
    where not exists (
        select from extension_members m where m.classid = 'pg_namespace'::regclass and m.objid = n.oid
    ) and not exists (
        select from pg_extension e join target s on n.nspowner <> s.owner
        where e.extnamespace = n.oid and n.nspname <> 'public'
    )
), objects as (
    select 'DATABASE' as kind, quote_ident($1) as name, s.owner, coalesce(s.datacl, acldefault('d', s.owner)) as acl,
           array['CONNECT', 'TEMPORARY'] as writer, array['CONNECT'] as reader, false as transfer, false as reserved
    from target s
    union all
    select 'SCHEMA', quote_ident(n.nspname), n.nspowner, coalesce(n.nspacl, acldefault('n', n.nspowner)),
           case when n.nspname <> all($7) then array['USAGE'] else '{}'::text[] end,
           case when n.nspname <> all($7) then array['USAGE'] else '{}'::text[] end, true, n.nspname = any($7)
    from managed_namespaces n
    union all
    select case when c.relkind = 'S' then 'SEQUENCE' else 'TABLE' end, format('%I.%I', n.nspname, c.relname), c.relowner,
           coalesce(c.relacl, acldefault(case when c.relkind = 'S' then 's' else 'r' end::"char", c.relowner)),
           case when n.nspname = any($7) then '{}'::text[] when c.relkind = 'S' then array['USAGE', 'SELECT'] else array['SELECT', 'INSERT', 'UPDATE', 'DELETE'] end,
           case when n.nspname <> all($7) then array['SELECT'] else '{}'::text[] end,
           c.relkind <> 'S' or not exists (
               select from pg_depend d where d.classid = 'pg_class'::regclass and d.objid = c.oid
                 and d.refclassid = 'pg_class'::regclass and d.refobjsubid > 0 and d.deptype in ('a', 'i')
           ), n.nspname = any($7)
    from pg_class c join namespaces n on n.oid = c.relnamespace where c.relkind in ('r', 'p', 'v', 'm', 'f', 'S')
      and not exists (select from extension_members m where m.classid = 'pg_class'::regclass and m.objid = c.oid)
    union all
    select 'ROUTINE', format('%I.%I(%s)', n.nspname, p.proname, pg_get_function_identity_arguments(p.oid)), p.proowner,
           coalesce(p.proacl, acldefault('f', p.proowner)), case when n.nspname <> all($7) then array['EXECUTE'] else '{}'::text[] end, '{}'::text[], true, n.nspname = any($7)
    from pg_proc p join namespaces n on n.oid = p.pronamespace where p.prokind in ('f', 'p', 'w')
      and not exists (select from extension_members m where m.classid = 'pg_proc'::regclass and m.objid = p.oid)
), defaults as (
    select t.kind, null::name as namespace, s.owner, coalesce(d.defaclacl, acldefault(t.acl, s.owner)) as acl, t.writer, t.reader
    from target s cross join (values
        ('r'::"char", 'r'::"char", 'TABLES', array['SELECT', 'INSERT', 'UPDATE', 'DELETE'], array['SELECT']),
        ('S', 's', 'SEQUENCES', array['USAGE', 'SELECT'], array['SELECT']),
        ('n', 'n', 'SCHEMAS', array['USAGE'], array['USAGE']),
        ('f', 'f', 'ROUTINES', array['EXECUTE'], '{}'::text[])
    ) t (code, acl, kind, writer, reader)
    left join pg_default_acl d on d.defaclrole = s.owner and d.defaclnamespace = 0 and d.defaclobjtype = t.code
    union all
    select t.kind, n.nspname, s.owner, d.defaclacl, '{}'::text[], '{}'::text[]
    from target s join pg_default_acl d on d.defaclrole = s.owner
    join managed_namespaces n on n.oid = d.defaclnamespace
    join (values ('r'::"char", 'TABLES'), ('S', 'SEQUENCES'), ('f', 'ROUTINES')) t(code, kind) on t.code = d.defaclobjtype
), changes as (
    select 0 as priority, format('ALTER ROLE %I NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS', r.rolname) as statement
    from target s join pg_roles r on r.oid in (s.writer, s.reader)
        or (r.rolname::text = any($4) and shobj_description(r.oid, 'pg_authid') = $5)
    where r.rolsuper or r.rolcreatedb or r.rolcreaterole or r.rolreplication or r.rolbypassrls
    union all
    select 0, format('REVOKE %I FROM %I GRANTED BY %I CASCADE', r.rolname, pg_get_userbyid(m.member), pg_get_userbyid(m.grantor))
    from target s join pg_auth_members m on m.member = s.reader or (m.member = s.writer and s.writer <> s.owner)
    join pg_roles r on r.oid = m.roleid
    union all
    select 1, format('ALTER %s %s OWNER TO %I', o.kind, o.name, pg_get_userbyid(s.owner))
    from target s cross join objects o
    where o.transfer and (o.owner = s.reader or o.owner in (select oid from inherited))
    union all
    select 1, format('ALTER %s %I.%I OWNER TO %I', case when t.typtype = 'd' then 'DOMAIN' else 'TYPE' end,
                     n.nspname, t.typname, pg_get_userbyid(s.owner))
    from target s cross join namespaces n join pg_type t on t.typnamespace = n.oid
    where t.typowner in (select oid from inherited)
      and (t.typtype in ('d', 'e', 'r') or (t.typtype = 'c' and exists (select from pg_class c where c.oid = t.typrelid and c.relkind = 'c')))
      and not exists (select from extension_members m where m.classid = 'pg_type'::regclass and m.objid = t.oid)
    union all
    select case when a.grantor = o.owner then 2 else 3 end,
        format('REVOKE %s%s ON %s %s FROM %s GRANTED BY %I CASCADE', case when a.privilege_type = any(r.allowed) then 'GRANT OPTION FOR ' else '' end,
        a.privilege_type, o.kind, o.name, case when r.oid = 0 then 'PUBLIC' else quote_ident(r.name) end, pg_get_userbyid(a.grantor))
    from target s cross join objects o
    cross join lateral (
        values (0::oid, '', '{}'::text[], true),
        (s.reader, $3, o.reader, true),
        (s.writer, $2, o.writer, s.writer <> s.owner and not o.reserved)
        union all select oid, rolname::text, '{}'::text[], true from inherited
    ) r (oid, name, allowed, managed)
    cross join lateral aclexplode(o.acl) a
    where r.managed and a.grantee = r.oid and (not a.privilege_type = any(r.allowed) or a.is_grantable)
    union all
    select case when x.grantor = c.relowner then 2 else 3 end,
        format('REVOKE %s (%I) ON TABLE %I.%I FROM %s GRANTED BY %I CASCADE', x.privilege_type, a.attname, n.nspname, c.relname,
        case when x.grantee = 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(x.grantee)) end, pg_get_userbyid(x.grantor))
    from target s cross join namespaces n join pg_class c on c.relnamespace = n.oid
    join pg_attribute a on a.attrelid = c.oid and a.attnum > 0 and not a.attisdropped
    cross join lateral aclexplode(a.attacl) x where (x.grantee in (0, s.reader) or x.grantee in (select oid from inherited))
      and not exists (select from extension_members m where m.classid = 'pg_class'::regclass and m.objid = c.oid)
    union all
    select 4, format('GRANT %s ON %s %s TO %I', p.privilege, o.kind, o.name, r.name)
    from target s cross join objects o cross join lateral (values (s.writer, $2, o.writer), (s.reader, $3, o.reader)) r (oid, name, privileges)
    cross join lateral unnest(r.privileges) p (privilege)
    where not exists (select from aclexplode(o.acl) a where a.grantee = r.oid and a.privilege_type = p.privilege)
    union all
    select 2, format('ALTER DEFAULT PRIVILEGES FOR ROLE %I%s REVOKE %s%s ON %s FROM %s CASCADE', pg_get_userbyid(d.owner),
        case when d.namespace is null then '' else format(' IN SCHEMA %I', d.namespace) end,
        case when a.privilege_type = any(r.allowed) then 'GRANT OPTION FOR ' else '' end,
        a.privilege_type, d.kind, case when r.oid = 0 then 'PUBLIC' else quote_ident(r.name) end)
    from target s cross join defaults d
    cross join lateral (
        values (0::oid, '', '{}'::text[]), (s.reader, $3, d.reader), (s.writer, $2, d.writer)
        union all select oid, rolname::text, '{}'::text[] from inherited
    ) r (oid, name, allowed)
    cross join lateral aclexplode(d.acl) a
    where r.oid <> d.owner and a.grantee = r.oid and (not a.privilege_type = any(r.allowed) or a.is_grantable)
    union all
    select 4, format('ALTER DEFAULT PRIVILEGES FOR ROLE %I GRANT %s ON %s TO %I', pg_get_userbyid(d.owner), p.privilege, d.kind, r.name)
    from target s cross join defaults d cross join lateral (values (s.writer, $2, d.writer), (s.reader, $3, d.reader)) r (oid, name, privileges)
    cross join lateral unnest(r.privileges) p (privilege)
    where d.namespace is null and r.oid is distinct from d.owner
        and not exists (select from aclexplode(d.acl) a where a.grantee = r.oid and a.privilege_type = p.privilege)
    union all
    select 5, format('ALTER ROLE %I IN DATABASE %I SET default_transaction_read_only = on', $3, $1)
    from target s where not exists (
        select from pg_db_role_setting d where d.setdatabase = s.database and d.setrole = s.reader and 'default_transaction_read_only=on' = any(d.setconfig)
    )
)
select distinct priority, statement from changes order by priority, statement

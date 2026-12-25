with recursive target as (
    select oid as database, datdba as owner, quote_ident(pg_get_userbyid(datdba)) as owner_name from pg_database where datname = current_database()
), roles(part, name, oid) as (
    select part, quote_ident(name), (select oid from pg_roles where rolname::text = name) from (values ('writer', $1), ('reader', $2)) given(part, name)
    union all select 'public', 'PUBLIC', 0
    union all select 'previous', quote_ident(rolname), oid from pg_roles where rolname::text = any($5)
        or $5::text[] is null and not starts_with(rolname, 'pg_') and oid in (select owner from objects) and oid <> (select owner from target)
), wanted(code, kind, writer, reader) as (values
    ('d'::"char", 'DATABASE', '{CONNECT,TEMPORARY}'::text[], '{CONNECT}'::text[]),
    ('n', 'SCHEMA', '{USAGE}', '{USAGE}'),
    ('r', 'TABLE', '{SELECT,INSERT,UPDATE,DELETE,MAINTAIN}', '{SELECT}'),
    ('S', 'SEQUENCE', '{USAGE,SELECT}', '{SELECT}'),
    ('f', 'ROUTINE', '{EXECUTE}', '{}')
), extension_members(classid, objid) as (
    select classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union
    select d.classid, d.objid from extension_members m join pg_depend d on d.refclassid = m.classid and d.refobjid = m.objid where d.deptype = 'i'
), objects as (
    select o.*, n.nspname, (pg_identify_object(o.classid, o.oid, 0)).identity as name
    from (
        select 'pg_database'::regclass::oid as classid, database as oid, 'd'::"char" as code, owner, (select datacl from pg_database where oid = database) as acl, null::oid as namespace, false as is_query from target
        union all select 'pg_namespace'::regclass, oid, 'n', nspowner, nspacl, oid, false from pg_namespace
            where nspname = 'public' or nspowner = (select owner from target) or oid not in (select extnamespace from pg_extension)
        union all select 'pg_class'::regclass, oid, case relkind when 'S' then 'S' else 'r' end::"char", relowner, relacl, relnamespace, false
            from pg_class where relkind in ('r', 'p', 'v', 'm', 'f', 'S')
        union all select 'pg_proc'::regclass, oid, 'f', proowner, proacl, pronamespace, provolatile <> 'v' and not prosecdef from pg_proc
    ) o left join pg_namespace n on n.oid = o.namespace
    where (n.oid is null or n.nspname <> 'information_schema' and not starts_with(n.nspname, 'pg_')) and (o.classid, o.oid) not in (select classid, objid from extension_members)
), grants(scope, command, columns, object, code, is_query, owner, acl) as (
    select case when nspname = any($6) then 'reserved' else 'granted' end, '', '', format('%s %s', kind, name), code, is_query, owner, coalesce(acl, acldefault(lower(code::text)::"char", owner))
    from objects join wanted using (code)
    union all
    select 'reserved', '', format(' (%I)', attname), 'TABLE ' || name, code, false, owner, attacl
    from objects join pg_attribute on attrelid = oid where classid = 'pg_class'::regclass and attacl is not null
    union all
    select case when s.oid = 0 then 'granted' else 'revoked' end, format('ALTER DEFAULT PRIVILEGES FOR ROLE %s%s ', t.owner_name, ' IN SCHEMA ' || s.name), '', w.kind || 'S', w.code, false, t.owner,
           coalesce(d.defaclacl, acldefault(lower(w.code::text)::"char", t.owner))
    from target t cross join wanted w cross join (select 0::oid as oid, null as name union all select oid, name from objects where code = 'n') s
    left join pg_default_acl d on d.defaclrole = t.owner and d.defaclobjtype = w.code and d.defaclnamespace = s.oid
    where w.code <> 'd' and (s.oid = 0 or d.oid is not null)
), permissions as (
    select g.*, r.part, r.name, r.oid,
           case when g.scope <> 'granted' then '{}' when r.part = 'writer' then w.writer when r.part = 'reader' and g.is_query then '{EXECUTE}' when r.part = 'reader' then w.reader else '{}' end as privileges
    from grants g join wanted w using (code) cross join roles r
), changes(priority, statement) as (
    select 0, format('ALTER ROLE %I NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS', rolname) from pg_roles r
    where (rolsuper or rolcreatedb or rolcreaterole or rolreplication or rolbypassrls)
      and (rolname::text in ($1, $2) or rolname::text = any($3) and shobj_description(oid, 'pg_authid') = $4)
    union all
    select 0, format('REVOKE %I FROM %s GRANTED BY %I CASCADE', pg_get_userbyid(m.roleid), r.name, pg_get_userbyid(m.grantor))
    from target t cross join roles r join pg_auth_members m on m.member = r.oid where r.part in ('writer', 'reader') and r.oid <> t.owner
    union all
    select 1, format('ALTER %s %s OWNER TO %s', k.keyword, o.identity, t.owner_name)
    from target t cross join roles r cross join lateral (
        select classid, objid from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = r.oid and deptype = 'o' and dbid = t.database
        union select classid, oid from objects where owner = r.oid and code <> 'd'
        union select 'pg_type'::regclass, y.oid from pg_type y join objects s on s.code = 'n' and s.oid = y.typnamespace where y.typowner = r.oid and y.typtype in ('d', 'e', 'r')
    ) d
    left join pg_class c on d.classid = 'pg_class'::regclass and c.oid = d.objid
    left join pg_type y on d.classid = 'pg_type'::regclass and y.oid = d.objid
    cross join lateral (
        select case d.classid
            when 'pg_namespace'::regclass then 'SCHEMA'
            when 'pg_proc'::regclass then 'ROUTINE'
            when 'pg_type'::regclass then case y.typtype when 'd' then 'DOMAIN' else 'TYPE' end
            when 'pg_class'::regclass then case c.relkind
                when 'r' then 'TABLE' when 'p' then 'TABLE' when 'c' then 'TYPE'
                when 'v' then 'VIEW' when 'm' then 'MATERIALIZED VIEW' when 'S' then 'SEQUENCE' when 'f' then 'FOREIGN TABLE'
            end
        end
    ) k(keyword)
    cross join lateral pg_identify_object(d.classid, d.objid, 0) o
    where r.part in ('reader', 'previous') and k.keyword is not null
      and (d.classid, d.objid) not in (select classid, objid from extension_members)
      and not exists (select from pg_depend c where c.classid = d.classid and c.objid = d.objid and c.refclassid = 'pg_class'::regclass and c.refobjsubid > 0 and c.deptype in ('a', 'i'))
    union all
    select case when a.grantor = p.owner then 2 else 3 end,
           format('%sREVOKE %s%s%s ON %s FROM %s%s CASCADE', p.command, case when a.privilege_type = any(p.privileges) then 'GRANT OPTION FOR ' end, a.privilege_type, p.columns, p.object, p.name,
                  case when p.command = '' then format(' GRANTED BY %I', pg_get_userbyid(a.grantor)) end)
    from target t cross join permissions p cross join lateral aclexplode(p.acl) a
    where a.grantee = p.oid and p.oid <> t.owner and (p.part <> 'writer' or p.scope <> 'reserved') and (a.privilege_type <> all(p.privileges) or a.is_grantable)
    union all
    select 4, format('%sGRANT %s ON %s TO %s', p.command, privilege, p.object, p.name) from permissions p cross join lateral unnest(p.privileges) privilege
    where not exists (select from aclexplode(p.acl) a where a.grantee = p.oid and a.privilege_type = privilege)
    union all
    select 5, format('ALTER ROLE %s IN DATABASE %I SET default_transaction_read_only = on', r.name, current_database()) from target t cross join roles r
    where r.part = 'reader' and not exists (
        select from pg_db_role_setting where setdatabase = t.database and setrole = r.oid and 'default_transaction_read_only=on' = any(setconfig))
)
select statement from (
    select distinct priority, statement, case when priority = 3 then statement end as delegated from changes
    where not $7 or priority = 5 or priority = 4 and starts_with(statement, 'GRANT') order by priority, delegated fetch first row with ties
) batch order by statement

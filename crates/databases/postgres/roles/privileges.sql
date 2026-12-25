with recursive target as (
    select oid as database, datdba as owner, datacl as acl, (select oid from pg_roles where rolname::text = $1) as writer from pg_database where datname = current_database()
), schemas(oid, name, owner) as (
    select 0::oid, null, null
    union all select oid, nspname::text, nspowner from pg_namespace where nspname <> 'information_schema' and not starts_with(nspname, 'pg_')
), extension_members(classid, oid) as (
    select classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union all select 'pg_namespace'::regclass, s.oid from pg_extension join schemas s on s.oid = extnamespace cross join target t
        where not extrelocatable and s.name <> 'public' and s.owner <> t.owner
), former(oid, role, name, is_superuser) as (
    select r.oid, rolname::text, quote_ident(rolname), rolsuper from pg_roles r cross join target t
    where r.oid <> t.owner and ($6 = 'adopted' and not starts_with(rolname, 'pg_') or $6 = 'managed' and rolname::text in ($1, $2))
      and (not rolsuper or pg_has_role(r.oid, 'USAGE'))
      and (r.oid = 10 or exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = r.oid and deptype = 'o' and dbid = t.database))
), roles(part, oid, name) as (
    select part, oid, quote_ident(rolname) from (values ('writer', $1), ('reader', $2)) given(part, role) join pg_roles on rolname::text = role
    union all select 'none', 0, 'PUBLIC' where $6 <> 'access'
    union all select 'none', oid, name from former where $6 = 'adopted' and role <> all($3 || array[$1, $2])
), allowed(category, type, kind, writer, reader) as (values
    ('database', 'd'::"char", 'DATABASE', '{CONNECT,TEMPORARY}'::text[], '{CONNECT}'::text[]),
    ('schema', 'n', 'SCHEMA', '{USAGE}', '{USAGE}'),
    ('table', 'r', 'TABLE', '{SELECT,INSERT,UPDATE,DELETE,MAINTAIN}', '{SELECT}'),
    ('sequence', 'S', 'SEQUENCE', '{USAGE,SELECT}', '{SELECT}'),
    ('routine', 'f', 'ROUTINE', '{EXECUTE}', '{}'),
    ('query', 'f', 'ROUTINE', '{EXECUTE}', '{EXECUTE}')
), objects(classid, oid, schema, owner, category, columns, acl) as (
    select 'pg_database'::regclass::oid, database, 0::oid, owner, 'database', '', coalesce(acl, acldefault('d', owner)) from target
    union all select 'pg_namespace'::regclass, oid, oid, nspowner, 'schema', '', coalesce(nspacl, acldefault('n', nspowner)) from pg_namespace
    union all select 'pg_class'::regclass, oid, relnamespace, relowner, case relkind when 'S' then 'sequence' else 'table' end, '',
                     coalesce(relacl, acldefault(case relkind when 'S' then 's' else 'r' end::"char", relowner)) from pg_class where relkind in ('r', 'p', 'v', 'm', 'f', 'S')
    union all select 'pg_class'::regclass, c.oid, relnamespace, relowner, 'table', format(' (%I)', attname), attacl from pg_attribute join pg_class c on c.oid = attrelid where attacl is not null
    union all select 'pg_proc'::regclass, oid, pronamespace, proowner, case when provolatile <> 'v' and not prosecdef then 'query' else 'routine' end, '', coalesce(proacl, acldefault('f', proowner)) from pg_proc
    union all select classid, oid, schema, owner, null, '', null from (
        select 'pg_type'::regclass, y.oid, typnamespace, typowner from pg_type y left join pg_class c on c.oid = typrelid
            where typtype in ('d', 'e', 'r') or typtype = 'b' and typcategory <> 'A' or relkind = 'c'
        union all select 'pg_collation'::regclass, oid, collnamespace, collowner from pg_collation
        union all select 'pg_conversion'::regclass, oid, connamespace, conowner from pg_conversion
        union all select 'pg_operator'::regclass, oid, oprnamespace, oprowner from pg_operator
        union all select 'pg_opclass'::regclass, oid, opcnamespace, opcowner from pg_opclass
        union all select 'pg_opfamily'::regclass, oid, opfnamespace, opfowner from pg_opfamily
        union all select 'pg_statistic_ext'::regclass, oid, stxnamespace, stxowner from pg_statistic_ext
        union all select 'pg_ts_config'::regclass, oid, cfgnamespace, cfgowner from pg_ts_config
        union all select 'pg_ts_dict'::regclass, oid, dictnamespace, dictowner from pg_ts_dict
        union all select 'pg_language'::regclass, oid, 0, lanowner from pg_language where oid >= 16384
        union all select 'pg_foreign_server'::regclass, oid, 0, srvowner from pg_foreign_server
        union all select 'pg_publication'::regclass, oid, 0, pubowner from pg_publication
        union all select 'pg_largeobject'::regclass, oid, 0, lomowner from pg_largeobject_metadata cross join target where $6 = 'adopted' and lomowner <> writer
    ) owned(classid, oid, schema, owner) where exists (select from former)
), granted(classid, oid, holder, command, columns, category, scope, owner, successor, acl) as (
    select o.classid, o.oid, coalesce((select refobjid from pg_depend d where f.oid is not null and category = 'sequence' and d.classid = o.classid and objid = o.oid
                                                                          and refclassid = o.classid and refobjsubid > 0 and deptype in ('a', 'i')), o.oid),
           '', columns, category, case when s.name = any($5) then 'reserved' when columns <> '' then 'withheld' else 'granted' end,
           o.owner, case when f.oid is null then o.owner when o.classid = 'pg_largeobject'::regclass then t.writer else t.owner end, o.acl
    from objects o join schemas s on s.oid = o.schema cross join target t left join former f on f.oid = o.owner and (s.name = any($5) and f.role = any($3)) is not true
    where (o.classid, o.oid) not in (table extension_members)
    union all
    select 0, 0, 0, format('ALTER DEFAULT PRIVILEGES FOR ROLE %I%s ', pg_get_userbyid(t.owner), ' IN SCHEMA ' || quote_ident(s.name)), '', category,
           case when s.name is null then 'granted' else 'withheld' end, t.owner, t.owner, coalesce(defaclacl, acldefault(lower(type::text)::"char", t.owner))
    from target t cross join allowed cross join schemas s left join pg_default_acl d on defaclrole = t.owner and defaclobjtype = type and defaclnamespace = s.oid
    where category in ('schema', 'table', 'sequence', 'routine') and (s.name is null or d.oid is not null) and $6 <> 'access'
), wanted(id, role, name, privileges, is_exact) as (
    select id, r.oid, name, case when scope <> 'granted' or part = 'none' then '{}' when part = 'writer' then writer else reader end, $6 <> 'access'
    from acls join allowed using (category) cross join roles r where part <> 'writer' or scope <> 'reserved'
), other_changes(rank, classid, holder, step, statement) as (
    select 0, 0::oid, oid, 0, format('GRANT %s TO %I WITH SET TRUE, INHERIT TRUE', name, current_user) from former where not (pg_has_role(oid, 'SET') and pg_has_role(oid, 'USAGE'))
    union all
    select case classid when 'pg_namespace'::regclass then 2 else 3 end, classid, holder, null,
           format('ALTER %s %s OWNER TO %I', case classid when 'pg_proc'::regclass then 'ROUTINE' when 'pg_statistic_ext'::regclass then 'STATISTICS' else upper(type) end, identity, pg_get_userbyid(successor))
    from granted cross join pg_identify_object(classid, oid, 0) where successor <> owner and oid = holder and columns = ''
    union all
    select 4, 0, f.oid, step, format('ALTER DEFAULT PRIVILEGES FOR ROLE %s%s ', name, ' IN SCHEMA ' || quote_ident(nspname))
                              || format(action, kind, case grantee when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(grantee)) end)
    from former f join pg_default_acl on defaclrole = f.oid left join pg_namespace n on n.oid = defaclnamespace
    join (values ('r'::"char", 'TABLES'), ('S', 'SEQUENCES'), ('f', 'ROUTINES'), ('T', 'TYPES'), ('n', 'SCHEMAS'), ('L', 'LARGE OBJECTS')) k(type, kind) on type = defaclobjtype
    cross join lateral (
        select distinct 0, 'REVOKE ALL ON %s FROM %s CASCADE', grantee from aclexplode(defaclacl)
        union all select distinct 1, 'GRANT ALL ON %s TO %s', grantee from aclexplode(acldefault(lower(type::text)::"char", f.oid)) where defaclnamespace = 0
    ) reset(step, action, grantee) where $6 = 'adopted'
    union all
    select 4, 0, f.oid, 2, format('REASSIGN OWNED BY %s TO %I', name, pg_get_userbyid(t.owner)) from former f cross join target t
    where $6 = 'adopted' and not is_superuser and role <> $1 and exists (select from pg_extension where extowner = f.oid)
      and not exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = f.oid and deptype = 'o' and dbid = 0)
    union all
    select 5, 0, r.oid, step, action from pg_roles r cross join lateral (
        select 0, format('ALTER ROLE %I %s', rolname, attribute) from (values
            (rolsuper, 'NOSUPERUSER'), (rolcreatedb, 'NOCREATEDB'), (rolcreaterole, 'NOCREATEROLE'), (rolreplication, 'NOREPLICATION'), (rolbypassrls, 'NOBYPASSRLS')) held(is_held, attribute) where is_held
        union all select 1, format('REVOKE %I FROM %I GRANTED BY %I CASCADE', pg_get_userbyid(roleid), rolname, pg_get_userbyid(grantor)) from pg_auth_members where member = r.oid and pg_has_role(grantor, 'USAGE')
    ) own(step, action)
    where $6 <> 'access' and rolname <> current_user and (rolname::text in ($1, $2) or rolname::text = any($3) and shobj_description(oid, 'pg_authid') = $4)
    union all
    select 5, 0, r.oid, 2, format('ALTER ROLE %s IN DATABASE %I SET default_transaction_read_only = on', name, current_database()) from roles r cross join target t
    where part = 'reader' and not exists (select from pg_db_role_setting where setdatabase = t.database and setrole = r.oid and 'default_transaction_read_only=on' = any(setconfig))
)

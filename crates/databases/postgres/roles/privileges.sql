with recursive target as (
    select oid as database, datdba as owner, datacl as acl from pg_database where datname = current_database()
), schemas(oid, name, owner, acl) as (
    select oid, nspname::text, nspowner, nspacl from pg_namespace where nspname <> 'information_schema' and not starts_with(nspname, 'pg_')
), extension_members(classid, oid) as (
    select classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union all select 'pg_namespace'::regclass, extnamespace from pg_extension join schemas s on s.oid = extnamespace cross join target t where s.name <> 'public' and s.owner <> t.owner
), former(oid, role, name, is_superuser) as materialized (
    select r.oid, rolname::text, quote_ident(rolname), rolsuper from pg_roles r cross join target t
    where r.oid <> t.owner and ($5 = 'adopted' and not starts_with(rolname, 'pg_') or $5 = 'managed' and rolname::text in ($1, $2))
      and (not rolsuper or pg_has_role(r.oid, 'USAGE'))
      and (r.oid = 10 or exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = r.oid and deptype = 'o' and dbid = t.database))
), owned(classid, oid, schema, owner) as (
    select 'pg_namespace'::regclass::oid, oid, oid, nspowner from pg_namespace
    union all select 'pg_class'::regclass, oid, relnamespace, relowner from pg_class where relkind in ('r', 'p', 'v', 'm', 'f', 'S')
    union all select 'pg_proc'::regclass, oid, pronamespace, proowner from pg_proc
    union all select 'pg_type'::regclass, y.oid, typnamespace, typowner from pg_type y left join pg_class c on c.oid = typrelid
        where typtype in ('d', 'e', 'r') or typtype = 'b' and typcategory <> 'A' or relkind = 'c'
    union all select 'pg_collation'::regclass, oid, collnamespace, collowner from pg_collation
    union all select 'pg_conversion'::regclass, oid, connamespace, conowner from pg_conversion
    union all select 'pg_operator'::regclass, oid, oprnamespace, oprowner from pg_operator
    union all select 'pg_opclass'::regclass, oid, opcnamespace, opcowner from pg_opclass
    union all select 'pg_opfamily'::regclass, oid, opfnamespace, opfowner from pg_opfamily
    union all select 'pg_statistic_ext'::regclass, oid, stxnamespace, stxowner from pg_statistic_ext
    union all select 'pg_ts_config'::regclass, oid, cfgnamespace, cfgowner from pg_ts_config
    union all select 'pg_ts_dict'::regclass, oid, dictnamespace, dictowner from pg_ts_dict
    union all select 'pg_language'::regclass, oid, null, lanowner from pg_language where oid >= 16384
    union all select 'pg_foreign_server'::regclass, oid, null, srvowner from pg_foreign_server
    union all select 'pg_publication'::regclass, oid, null, pubowner from pg_publication
    union all select 'pg_largeobject'::regclass, oid, null, lomowner from pg_largeobject_metadata where $5 = 'adopted'
), moved(classid, oid, holder, successor) as materialized (
    select o.classid, o.oid, coalesce(a.refobjid, o.oid), s.oid
    from former f join owned o on o.owner = f.oid cross join target t left join schemas n on n.oid = o.schema
    left join pg_depend a on a.classid = o.classid and a.objid = o.oid and a.classid = 'pg_class'::regclass and a.refclassid = a.classid and a.refobjsubid > 0 and a.deptype in ('a', 'i')
    join pg_roles s on case o.classid when 'pg_largeobject'::regclass then s.rolname::text = $1 else s.oid = t.owner end
    where s.oid <> f.oid and (o.schema is null or n.name <> all($4) or n.name = any($4) and f.role <> all($3))
      and not exists (select from extension_members e where e.classid = o.classid and e.oid = o.oid)
), roles(part, oid, name) as (
    select part, oid, quote_ident(rolname) from (values ('writer', $1), ('reader', $2)) given(part, role) join pg_roles on rolname::text = role
    union all select 'none', 0, 'PUBLIC' where $5 <> 'access'
    union all select 'none', oid, name from former where $5 = 'adopted' and role <> all($3 || array[$1, $2])
), allowed(wish, type, kind, writer, reader) as (values
    ('database', 'd'::"char", 'DATABASE', '{CONNECT,TEMPORARY}'::text[], '{CONNECT}'::text[]),
    ('schema', 'n', 'SCHEMA', '{USAGE}', '{USAGE}'),
    ('table', 'r', 'TABLE', '{SELECT,INSERT,UPDATE,DELETE,MAINTAIN}', '{SELECT}'),
    ('column', 'r', 'TABLE', '{}', '{}'),
    ('sequence', 'S', 'SEQUENCE', '{USAGE,SELECT}', '{SELECT}'),
    ('routine', 'f', 'ROUTINE', '{EXECUTE}', '{}'),
    ('query', 'f', 'ROUTINE', '{EXECUTE}', '{EXECUTE}')
), objects(classid, oid, columns, wish, schema, owner, acl) as (
    select 'pg_database'::regclass::oid, database, '', 'database', null, owner, acl from target
    union all select 'pg_namespace'::regclass, oid, '', 'schema', name, owner, acl from schemas
    union all select 'pg_class'::regclass, c.oid, '', case relkind when 'S' then 'sequence' else 'table' end, name, relowner, relacl from pg_class c join schemas n on n.oid = relnamespace where relkind in ('r', 'p', 'v', 'm', 'f', 'S')
    union all select 'pg_class'::regclass, c.oid, format(' (%I)', attname), 'column', name, relowner, attacl from pg_attribute join pg_class c on c.oid = attrelid join schemas n on n.oid = relnamespace where attacl is not null
    union all select 'pg_proc'::regclass, p.oid, '', case when provolatile <> 'v' and not prosecdef then 'query' else 'routine' end, name, proowner, proacl from pg_proc p join schemas n on n.oid = pronamespace
), granted(classid, oid, holder, command, kind, columns, wish, owner, successor, acl) as (
    select o.classid, o.oid, coalesce(m.holder, o.oid), '', kind, columns, case when schema = any($4) then 'reserved' else wish end, owner, coalesce(successor, owner), coalesce(acl, acldefault(lower(type::text)::"char", owner))
    from objects o join allowed using (wish) left join moved m on m.classid = o.classid and m.oid = o.oid
    where not exists (select from extension_members e where e.classid = o.classid and e.oid = o.oid)
    union all
    select 0, 0, 0, format('ALTER DEFAULT PRIVILEGES FOR ROLE %I%s ', pg_get_userbyid(t.owner), ' IN SCHEMA ' || quote_ident(n.name)), kind || 'S', '', case when n.name is null then wish else '' end, t.owner, t.owner,
           coalesce(defaclacl, acldefault(lower(type::text)::"char", t.owner))
    from target t cross join allowed cross join (select 0::oid as oid, null as name union all select oid, name from schemas) n
    left join pg_default_acl d on defaclrole = t.owner and defaclobjtype = type and defaclnamespace = n.oid
    where wish in ('schema', 'table', 'sequence', 'routine') and (n.name is null or d.oid is not null) and $5 <> 'access'
), wishes(id, role, name, privileges, is_exact) as (
    select id, r.oid, r.name, case part when 'writer' then coalesce(writer, '{}') when 'reader' then coalesce(reader, '{}') else '{}' end, $5 <> 'access'
    from acls left join allowed using (wish) cross join roles r where part <> 'writer' or wish <> 'reserved'
), others(rank, classid, holder, step, statement) as (
    select 0, 0::oid, oid, 0, format('GRANT %s TO %I WITH SET TRUE, INHERIT TRUE', name, current_user) from former where not (pg_has_role(oid, 'SET') and pg_has_role(oid, 'USAGE'))
    union all
    select case classid when 'pg_namespace'::regclass then 2 else 3 end, classid, holder, null,
           format('ALTER %s %s OWNER TO %I', case classid when 'pg_proc'::regclass then 'ROUTINE' when 'pg_statistic_ext'::regclass then 'STATISTICS' else upper(type) end, identity, pg_get_userbyid(successor))
    from moved cross join pg_identify_object(classid, oid, 0) where oid = holder
    union all
    select 4, 0, f.oid, step, format('ALTER DEFAULT PRIVILEGES FOR ROLE %s%s %s', f.name, ' IN SCHEMA ' || quote_ident(n.nspname), action)
    from former f join pg_default_acl on defaclrole = f.oid left join pg_namespace n on n.oid = defaclnamespace
    join (values ('r'::"char", 'TABLES'), ('S', 'SEQUENCES'), ('f', 'ROUTINES'), ('T', 'TYPES'), ('n', 'SCHEMAS'), ('L', 'LARGE OBJECTS')) k(type, kind) on type = defaclobjtype
    cross join lateral (
        select 0, format('REVOKE ALL ON %s FROM %s CASCADE', kind, string_agg(distinct case grantee when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(grantee)) end, ', ')) from aclexplode(defaclacl)
        union all select 1, format('GRANT %s ON %s TO %s', string_agg(privilege_type, ', '), kind, case grantee when 0 then 'PUBLIC' else f.name end)
        from aclexplode(acldefault(lower(type::text)::"char", f.oid)) where n.oid is null group by grantee
    ) reset(step, action) where $5 = 'adopted'
    union all
    select 4, 0, f.oid, 2, format('REASSIGN OWNED BY %s TO %I', name, pg_get_userbyid(t.owner)) from former f cross join target t
    where $5 = 'adopted' and not is_superuser and role <> $1 and exists (select from pg_extension where extowner = f.oid)
      and not exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = f.oid and deptype = 'o' and dbid = 0)
    union all
    select 1, 'pg_policy'::regclass, p.oid, 0, format('ALTER POLICY %I ON %s TO %s', polname, polrelid::regclass, string_agg(distinct quote_ident(case when f.oid is null then pg_get_userbyid(held) else $1 end), ', '))
    from pg_policy p cross join unnest(polroles) held left join former f on f.oid = held and not is_superuser and f.role <> all($3 || array[$1, $2])
    where $5 = 'adopted' group by p.oid, polname, polrelid having count(f.oid) > 0
    union all
    select 4, 'pg_user_mapping'::regclass, m.umid, step, action from pg_user_mappings m join former f on f.oid = umuser cross join lateral (
        select 0, format($move$DO $do$ BEGIN EXECUTE (
            SELECT format('CREATE USER MAPPING IF NOT EXISTS FOR %%I SERVER %%I%%s', %L, srvname, (
                SELECT ' OPTIONS (' || string_agg(format('%%I %%L', split_part(given, '=', 1), substring(given from strpos(given, '=') + 1)), ', ') || ')' FROM unnest(umoptions) given))
            FROM pg_user_mappings WHERE umid = %s); END $do$$move$, $1, umid)
        union all select 1, format('DROP USER MAPPING FOR %s SERVER %I', f.name, srvname)
    ) given(step, action) where $5 = 'adopted' and not is_superuser and f.role <> all($3 || array[$1, $2])
    union all
    select 5, 0, r.oid, 2, format('ALTER ROLE %s IN DATABASE %I SET default_transaction_read_only = on', name, current_database()) from roles r cross join target t
    where part = 'reader' and not exists (select from pg_db_role_setting where setdatabase = t.database and setrole = r.oid and 'default_transaction_read_only=on' = any(setconfig))
)

, target as (
    select oid as database, datdba as owner, datacl as acl, (select oid from pg_roles where rolname::text = $2) as writer from pg_database where datname = current_database()
), schemas(oid, name, is_reserved) as (
    select 0::oid, null, false
    union all select oid, nspname::text, nspname::text = any($7) from pg_namespace where nspname <> 'information_schema' and not starts_with(nspname, 'pg_')
), extension_members(classid, oid) as (
    select classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union all select 'pg_namespace'::regclass, n.oid from pg_extension join pg_namespace n on n.oid = extnamespace cross join target where not extrelocatable and nspname <> 'public' and nspowner <> owner
), former_owners(oid, role, name, is_superuser) as (
    select oid, rolname::text, quote_ident(rolname), rolsuper from pg_roles where rolname::text = any($6) and oid <> (select owner from target)
), owned_objects(classid, oid, schema, owner) as (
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
    union all select 'pg_subscription'::regclass, s.oid, 0, subowner from pg_subscription s join target on database = subdbid join pg_roles r on r.oid = subowner where not rolsuper
    union all select 'pg_largeobject'::regclass, oid, 0, lomowner from pg_largeobject_metadata cross join target where lomowner <> writer
), access_lists(classid, oid, holder, command, columns, category, routine, is_open, owner, successor, acl) as (
    select o.classid, o.oid, coalesce((select refobjid from pg_depend d where f.oid is not null and o.category = 'sequence' and d.classid = o.classid and objid = o.oid
                                                                          and refclassid = o.classid and refobjsubid > 0 and deptype in ('a', 'i')), o.oid),
           '', columns, case when not is_reserved then category end, null, columns = '' and s.name is distinct from $8, o.owner,
           case when f.oid is null then o.owner when o.classid = 'pg_largeobject'::regclass then t.writer else t.owner end, o.acl
    from (
        select * from objects
        union all select 'pg_database'::regclass, database, 0, owner, 'database', '', null, coalesce(acl, acldefault('d', owner)) from target
        union all select classid, oid, schema, owner, null, '', null, null from owned_objects where exists (select from former_owners)
    ) o join schemas s on s.oid = schema cross join target t left join former_owners f on f.oid = o.owner and not (is_reserved and (is_superuser or role = any($5)))
    where (o.classid, o.oid) not in (table extension_members)
    union all
    select 0, 0, 0, format('ALTER DEFAULT PRIVILEGES FOR ROLE %I%s ', pg_get_userbyid(owner), ' IN SCHEMA ' || quote_ident(name)), '', category, null, name is null, owner, owner,
           coalesce(defaclacl, acldefault(lower(type::text)::"char", owner))
    from target cross join categories cross join schemas s left join pg_default_acl d on defaclrole = owner and defaclobjtype = type and defaclnamespace = s.oid
    where $9 and category not in ('database', 'query') and (name is null or d.oid is not null and not is_reserved)
), grantees as (
    select g.*, $9 as is_exact from granted_roles g cross join lateral shobj_description(oid, 'pg_authid') comment
    where role <> all($4) or case when comment is json object then comment::jsonb ->> 'owner' end = $10
    union all select 0, null, 'PUBLIC', null, null, null, true where $9
), other_changes(rank, classid, holder, step, statement) as (
    select case classid when 'pg_namespace'::regclass then 2 else 3 end, classid, holder, null::int,
           format('ALTER %s %s OWNER TO %I', case classid when 'pg_proc'::regclass then 'ROUTINE' when 'pg_statistic_ext'::regclass then 'STATISTICS' else upper(type) end, identity, pg_get_userbyid(successor))
    from access_lists cross join pg_identify_object(classid, oid, 0) where successor <> owner and columns = '' and oid = holder
    union all
    select 4, 0, f.oid, step, format('ALTER DEFAULT PRIVILEGES FOR ROLE %s%s ', name, ' IN SCHEMA ' || quote_ident(nspname))
                              || format(action, kind, case grantee when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(grantee)) end)
    from former_owners f join pg_default_acl on defaclrole = f.oid left join pg_namespace n on n.oid = defaclnamespace
    join (values ('r'::"char", 'TABLES'), ('S', 'SEQUENCES'), ('f', 'ROUTINES'), ('T', 'TYPES'), ('n', 'SCHEMAS'), ('L', 'LARGE OBJECTS')) k(type, kind) on type = defaclobjtype
    cross join lateral (
        select distinct 0, 'REVOKE ALL ON %s FROM %s CASCADE', grantee from aclexplode(defaclacl)
        union all select distinct 1, 'GRANT ALL ON %s TO %s', grantee from aclexplode(acldefault(case type when 'S' then 's' else type end, f.oid)) where defaclnamespace = 0
    ) reset(step, action, grantee)
    union all
    select 4, 0, f.oid, 2, format('REASSIGN OWNED BY %s TO %I', name, pg_get_userbyid(owner)) from former_owners f cross join target
    where not is_superuser and role <> $2 and exists (select from pg_extension where extowner = f.oid)
      and not exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = f.oid and deptype = 'o' and dbid = 0)
    union all
    select 5, 0, g.oid, 2, format('ALTER ROLE %s IN DATABASE %I SET default_transaction_read_only = on', name, current_database()) from grantees g cross join target
    where role = any($3) and not exists (select from pg_db_role_setting where setdatabase = database and setrole = g.oid and 'default_transaction_read_only=on' = any(setconfig))
    union all
    select 5, 0, g.oid, 2, format('ALTER ROLE %s IN DATABASE %I %s', name, current_database(), coalesce('SET temp_file_limit = ' || quote_literal(writer_limit), 'RESET temp_file_limit'))
    from grantees g cross join target cross join lateral (
        select max(option_value) filter (where setrole = writer), max(option_value) filter (where setrole = g.oid)
        from pg_db_role_setting cross join pg_options_to_table(setconfig) where setdatabase = database and option_name = 'temp_file_limit'
    ) limits(writer_limit, group_limit) where role = any($4) and writer_limit is distinct from group_limit
)

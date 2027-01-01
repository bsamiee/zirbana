with recursive target as (
    select * from pg_database where datname = current_database()
), used_roles(oid) as (
    select refobjid from target t join pg_shdepend on refclassid = 'pg_authid'::regclass and (dbid = t.oid or classid = 'pg_database'::regclass and objid = t.oid)
    union select setrole from target t join pg_db_role_setting on setdatabase = t.oid
    union select roleid from used_roles r join pg_auth_members on member = r.oid
), roles as (
    select *, quote_ident(rolname) as name, shobj_description(oid, 'pg_authid') as comment from pg_roles join used_roles using (oid) where oid >= 16384
), settings(role, is_local, statement) as (
    select setrole, setdatabase <> 0, case
        when value = '' or name in ('dynamic_library_path', 'extension_control_path')
            then format('SELECT pg_catalog.set_config(%1$L, %2$L, false); ALTER %3$s SET %1$I FROM CURRENT', name, value, subject)
        when name in ('local_preload_libraries', 'output_plugin_libraries', 'search_path', 'session_preload_libraries', 'temp_tablespaces')
            then format('ALTER %s SET %I TO %s', subject, name, (select string_agg(quote_literal(coalesce(replace(item[1], '""', '"'), item[2])), ', ' order by position)
                from regexp_matches(value, '"((?:[^"]|"")*)"|([^\s,]+)', 'g') with ordinality items(item, position)))
        else format('ALTER %s SET %I TO %L', subject, name, value) end
    from target t join pg_db_role_setting on $2 and (setdatabase = 0 or not $1 and setdatabase = t.oid) cross join pg_options_to_table(setconfig) o(name, value)
    cross join concat_ws(' IN ', 'ROLE ' || quote_ident(pg_get_userbyid(nullif(setrole, 0))), case when setdatabase <> 0 then 'DATABASE :"DBNAME"' end) subject
), schemas as (
    select oid, nspname, nspowner from pg_namespace n where oid in (select extnamespace from pg_extension) and nspname <> 'public' and not starts_with(nspname, 'pg_')
        and not exists (select from pg_depend where classid = 'pg_namespace'::regclass and objid = n.oid and deptype = 'e')
), requirements(extension, required) as (
    select oid, oid from pg_extension
    union select extension, refobjid from requirements
    join pg_depend on classid = 'pg_extension'::regclass and objid = required and refclassid = 'pg_extension'::regclass and deptype = 'n'
), members(extension, classid, objid) as (
    select oid, 'pg_extension'::regclass::oid, oid from pg_extension
    union select extension, d.classid, d.objid from members m join pg_depend d on (refclassid, refobjid) = (m.classid, m.objid) and deptype in ('e', 'i')
), dependencies(extension, classid, objid, objsubid) as (
    select extension, d.classid, d.objid, objsubid from members m join pg_depend d on (refclassid, refobjid) = (m.classid, m.objid)
    where d.classid not in ('pg_extension'::regclass, 'pg_default_acl'::regclass, 'pg_publication_rel'::regclass, 'pg_publication_namespace'::regclass)
    union select extension, refclassid, refobjid, refobjsubid from dependencies p
    join pg_depend d on (d.classid, d.objid, deptype) = (p.classid, p.objid, 'i') and refobjid <> p.objid
), dependents(extension, object) as (
    select extension, concat_ws(' ', type, identity) from dependencies d cross join pg_identify_object(classid, objid, objsubid)
    where (classid, objid) not in (select classid, objid from members) and not starts_with(coalesce(schema, ''), 'pg_temp')
        and not exists (select from pg_depend p where (p.classid, p.objid) = (d.classid, d.objid) and (deptype = 'i' and refobjid <> p.objid
            or deptype = 'a' and (refclassid, refobjid) in (select classid, objid from members) and (classid <> 'pg_class'::regclass or objid in (select indexrelid from pg_index))))
    union select e.oid, concat_ws(' ', 'security label of', objtype, objname) from pg_seclabels join pg_extension e on extname = provider
    where (classoid, objoid) not in (select classid, objid from members)
), relations(extension, oid, kind, schema, name) as (
    select extension, c.oid, relkind, nspname, relname from members join pg_class c on classid = 'pg_class'::regclass and c.oid = objid join pg_namespace n on n.oid = relnamespace
    where relkind in ('r', 'p', 'm', 'v', 'f', 'S')
), privileges(extension, schema, object) as (
    select extension, nspname, concat_ws(' ',
        case when type in ('function', 'aggregate') then 'FUNCTION' when type ~ '(table|view)$' then 'TABLE' else upper(replace(type, '-', ' ')) end,
        coalesce(name, format('%I(%s)', proname, case prokind when 'a' then coalesce(nullif(oidvectortypes(proargtypes), ''), '*') else pg_get_function_identity_arguments(p.oid) end)))
    from members cross join pg_identify_object(classid, objid, 0) left join pg_namespace on quote_ident(nspname) = schema
    left join pg_proc p on classid = 'pg_proc'::regclass and p.oid = objid left join pg_init_privs on (classoid, objoid, objsubid) = (classid, objid, 0)
    where case when type in ('function', 'aggregate', 'procedure', 'table', 'view', 'materialized view', 'foreign table', 'sequence', 'type', 'schema', 'language', 'foreign-data wrapper')
        then pg_get_acl(classid, objid, 0) is distinct from initprivs end
), entries(extension, entry) as (
    select oid, unnest(array[format('3079 %s EXTENSION ', oid), format('0 0 COMMENT - EXTENSION %I ', extname)]) from pg_extension
    union select extension, format(case kind when 'S' then '0 0 SEQUENCE SET %2$s %3$s ' else '0 %1$s TABLE DATA ' end, oid, schema, name) from relations where kind in ('r', 'p', 'S')
    union select extension, format('0 0 STATISTICS DATA %s %s ', schema, name) from relations where kind in ('r', 'p', 'm', 'f')
    union select extension, format('0 0 STATISTICS DATA %s %s ', nspname, relname) from relations r
    join pg_index on indrelid = r.oid join pg_class c on c.oid = indexrelid join pg_namespace n on n.oid = relnamespace
    union select extension, format('0 0 ACL %s %s ', coalesce(schema, '-'), object) from privileges
    union select extension, format('0 0 ACL %s COLUMN %I.', schema, name) from relations where exists (select from pg_attribute where attrelid = oid and attacl is not null)
    union select extension, format('826 %s DEFAULT ACL ', a.oid) from members join pg_default_acl a on classid = 'pg_namespace'::regclass and defaclnamespace = objid
    union select extension, format('6106 %s PUBLICATION TABLE ', p.oid) from relations r join pg_publication_rel p on prrelid = r.oid
    union select extension, format('6237 %s PUBLICATION TABLES IN SCHEMA ', p.oid) from members join pg_publication_namespace p on classid = 'pg_namespace'::regclass and pnnspid = objid
)
select json_object(
    'roles': (
        select coalesce(json_objectagg(rolname: json_object(
            'comment': comment,
            'create': format('CREATE ROLE %s %s CONNECTION LIMIT %s%s', name, (
                select string_agg(attribute, ' ') from (values (rolsuper, 'SUPERUSER'), (rolcreatedb, 'CREATEDB'), (rolcreaterole, 'CREATEROLE'), (rolreplication, 'REPLICATION'),
                    (rolbypassrls, 'BYPASSRLS'), (not rolinherit, 'NOINHERIT'), (rolcanlogin, 'LOGIN')) attributes(is_set, attribute) where is_set
            ), rolconnlimit, ' VALID UNTIL ' || quote_literal(to_jsonb(rolvaliduntil) #>> '{}')),
            'finish': array(
                select format('COMMENT ON ROLE %s IS %L', name, comment) where comment is not null
                union all
                select format('GRANT %I TO %s WITH ADMIN %s, INHERIT %s, SET %s', pg_get_userbyid(roleid), name, bool_or(admin_option)::text, bool_or(inherit_option)::text, bool_or(set_option)::text)
                from pg_auth_members where member = r.oid group by roleid
                union all select statement from settings where role = r.oid and not is_local order by 1))), '{}')
        from roles r),
    'create': concat(
        format(' TEMPLATE template0 OWNER %I ENCODING %L LOCALE_PROVIDER %s LC_COLLATE %L LC_CTYPE %L CONNECTION LIMIT %s', pg_get_userbyid(datdba), pg_encoding_to_char(encoding),
            case datlocprovider when 'b' then 'builtin' when 'i' then 'icu' else 'libc' end, datcollate, datctype, case when $1 then -1 else datconnlimit end),
        case datlocprovider when 'b' then ' BUILTIN_LOCALE ' when 'i' then ' ICU_LOCALE ' end || quote_literal(datlocale), ' ICU_RULES ' || quote_literal(daticurules)),
    'comment': shobj_description(oid, 'pg_database'),
    'entries': array(select format('2615 %s SCHEMA ', oid) from schemas),
    'prepare': array(
        select statement from settings where is_local and role in (0, datdba)
        union all select format('CREATE SCHEMA IF NOT EXISTS %1$I; ALTER SCHEMA %1$I OWNER TO %2$I', nspname, pg_get_userbyid(nspowner)) from schemas order by 1),
    'extensions': (
        select coalesce(json_agg(json_object(
            'name': extname,
            'version': extversion,
            'create': format('DO %L', format(
                $$BEGIN EXECUTE concat(%L, (SELECT format(' VERSION %%L', version) FROM pg_catalog.pg_available_extension_versions WHERE name = %L AND version = %L)); END$$,
                format('CREATE EXTENSION IF NOT EXISTS %I WITH SCHEMA %I', extname, nspname), extname, extversion)),
            'requires': array(select x.extname from requirements join pg_extension x on x.oid = required where extension = e.oid order by 1),
            'dependents': array(select object from dependents where extension = e.oid order by 1),
            'tables': array(select format('%I.%I', schema, name) from relations where extension = e.oid and oid = any(extconfig) and kind <> 'S' order by 1),
            'relations': array(select format('%I.%I', schema, name) from relations where extension = e.oid and kind <> 'S' order by 1),
            'entries': array(select entry from entries where extension = e.oid order by 1)
        ) order by (select count(*) from requirements where extension = e.oid), extname), '[]')
        from pg_extension e join pg_namespace n on n.oid = extnamespace where extname <> 'plpgsql'),
    'access': array(
        select concat(format('REVOKE ALL ON DATABASE :"DBNAME" FROM PUBLIC, %I', pg_get_userbyid(datdba)), (
            select string_agg(format('; GRANT %s ON DATABASE :"DBNAME" TO %s%s', privilege_type, case grantee when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(grantee)) end,
                case when is_grantable then ' WITH GRANT OPTION' end), '') from aclexplode(datacl))) where datacl is not null and not $1
        union all select statement from settings where is_local and role not in (0, datdba) order by 1)
) from target

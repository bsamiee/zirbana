with recursive target as (
    select * from pg_database where datname = current_database()
), requirements(extension, required) as (
    select oid, oid from pg_extension
    union select r.extension, d.refobjid from requirements r join pg_depend d on d.objid = r.required and d.classid = 'pg_extension'::regclass and d.refclassid = 'pg_extension'::regclass and d.deptype = 'n'
), needed(oid) as (
    select refobjid from target join pg_shdepend s on s.refclassid = 'pg_authid'::regclass and (s.dbid = target.oid or s.classid = 'pg_database'::regclass and s.objid = target.oid)
    union select datdba from target union select setrole from target join pg_db_role_setting on setdatabase = target.oid where setrole <> 0
    union select m.roleid from needed n join pg_auth_members m on m.member = n.oid
), roles as (
    select r.*, quote_ident(r.rolname) as name, shobj_description(r.oid, 'pg_authid') as comment from pg_roles r join needed using (oid) where r.oid >= 16384
), configured(role, is_local, statement) as (
    select s.setrole, s.setdatabase <> 0,
           case when o.name in ('dynamic_library_path', 'extension_control_path')
                then format('SELECT pg_catalog.set_config(%1$L, %2$L, false); ALTER %3$s SET %1$I FROM CURRENT', o.name, o.value, o.subject)
                when o.name in ('local_preload_libraries', 'output_plugin_libraries', 'search_path', 'session_preload_libraries', 'temp_tablespaces')
                then format('ALTER %s SET %I TO %s', o.subject, o.name, (select coalesce(string_agg(quote_literal(coalesce(replace(item[1], '""', '"'), item[2])), ', ' order by position), '''''')
                    from regexp_matches(o.value, '"((?:[^"]|"")*)"|([^\s,]+)', 'g') with ordinality items(item, position)))
                else format('ALTER %s SET %I TO %L', o.subject, o.name, o.value) end
    from pg_db_role_setting s cross join lateral (select option_name, option_value,
        concat_ws(' IN ', 'ROLE ' || quote_ident(pg_get_userbyid(nullif(s.setrole, 0))), case when s.setdatabase <> 0 then 'DATABASE :"DBNAME"' end) from pg_options_to_table(s.setconfig)) o(name, value, subject)
    where $2 and (s.setdatabase = 0 or not $1 and s.setdatabase = (select oid from target))
), schemas as (
    select oid, nspname, nspowner from pg_namespace n where oid in (select extnamespace from pg_extension) and nspname <> 'public' and not starts_with(nspname, 'pg_')
        and not exists (select from pg_depend where classid = 'pg_namespace'::regclass and objid = n.oid and deptype = 'e')
), prepared(step, statement) as (
    select 0, format('REVOKE ALL ON DATABASE :"DBNAME" FROM PUBLIC, %I', pg_get_userbyid(datdba)) from target where datacl is not null
    union all select 1, format('GRANT %s ON DATABASE :"DBNAME" TO %s%s', string_agg(distinct privilege_type, ', '), case grantee when 0 then 'PUBLIC' else quote_ident(pg_get_userbyid(grantee)) end, case when is_grantable then ' WITH GRANT OPTION' end)
        from target cross join aclexplode(datacl) group by grantee, is_grantable
    union all select case when role in (0, datdba) then 3 else 2 end, statement from configured cross join target where is_local
    union all select 4, format('CREATE SCHEMA IF NOT EXISTS %1$I; ALTER SCHEMA %1$I OWNER TO %2$I', nspname, pg_get_userbyid(nspowner)) from schemas
), members(extension, classid, objid) as (
    select oid, 'pg_extension'::regclass::oid, oid from pg_extension
    union select refobjid, classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union select m.extension, d.classid, d.objid from members m join pg_depend d on (d.refclassid, d.refobjid) = (m.classid, m.objid) where d.deptype = 'i'
), dependents(extension, classid, objid, objsubid, whole, part_of) as (
    select distinct m.extension, d.classid, d.objid, d.objsubid, w.classid, w.objid
    from members m join pg_depend d on (d.refclassid, d.refobjid) = (m.classid, m.objid)
    left join pg_class c on d.classid = 'pg_class'::regclass and c.oid = d.objid left join pg_index x on x.indexrelid = c.oid
    left join pg_attrdef a on d.classid = 'pg_attrdef'::regclass and a.oid = d.objid left join pg_constraint o on d.classid = 'pg_constraint'::regclass and o.oid = d.objid
    left join pg_policy p on d.classid = 'pg_policy'::regclass and p.oid = d.objid left join pg_rewrite r on d.classid = 'pg_rewrite'::regclass and r.oid = d.objid
    left join pg_statistic_ext s on d.classid = 'pg_statistic_ext'::regclass and s.oid = d.objid left join pg_trigger t on d.classid = 'pg_trigger'::regclass and t.oid = d.objid
    left join pg_amop ao on d.classid = 'pg_amop'::regclass and ao.oid = d.objid left join pg_amproc ap on d.classid = 'pg_amproc'::regclass and ap.oid = d.objid
    cross join lateral (select case when o.contypid <> 0 then 'pg_type' when coalesce(ao.oid, ap.oid) is null then 'pg_class' else 'pg_opfamily' end::regclass::oid,
                               coalesce(x.indrelid, c.oid, a.adrelid, nullif(o.contypid, 0), o.conrelid, p.polrelid, r.ev_class, s.stxrelid, t.tgrelid, ao.amopfamily, ap.amprocfamily)) w(classid, objid)
    where d.classid not in ('pg_extension'::regclass, 'pg_default_acl'::regclass, 'pg_publication_rel'::regclass, 'pg_publication_namespace'::regclass)
        and not (d.classid = 'pg_proc'::regclass and exists (select from pg_depend i where (i.classid, i.objid, i.deptype) = (d.classid, d.objid, 'i')))
), needs(extension, object) as (
    select extension, concat_ws(' ', i.type, i.identity) from dependents d
    left join pg_rewrite v on classid = 'pg_rewrite'::regclass and v.oid = objid and v.rulename = '_RETURN'
    cross join lateral pg_identify_object(case when v.oid is null then classid else whole end, coalesce(v.ev_class, objid), objsubid) i
    where not exists (select from members m where (m.classid, m.objid) in ((d.classid, d.objid), (whole, part_of))) and not starts_with(coalesce(i.schema, ''), 'pg_temp')
    union select e.oid, concat_ws(' ', 'security label of', l.objtype, l.objname) from pg_seclabels l join pg_extension e on e.extname = l.provider
    where not exists (select from members m where (m.classid, m.objid) = (l.classoid, l.objoid))
), relations(extension, oid, kind, path, name, quoted) as (
    select m.extension, c.oid, c.relkind, format('%I.%I', n.nspname, c.relname), concat_ws(' ', n.nspname, c.relname), concat(n.nspname, case c.relkind when 'S' then ' SEQUENCE ' else ' TABLE ' end, quote_ident(c.relname))
    from members m join pg_class c on m.classid = 'pg_class'::regclass and c.oid = m.objid join pg_namespace n on n.oid = c.relnamespace where c.relkind in ('r', 'p', 'm', 'v', 'f', 'S')
), privileges(extension, label) as (
    select m.extension, coalesce(r.quoted, n.nspname || case p.prokind when 'p' then ' PROCEDURE ' else ' FUNCTION ' end || quote_ident(p.proname) || '(' || case p.prokind
                when 'a' then coalesce(nullif(oidvectortypes(p.proargtypes), ''), '*') else pg_get_function_identity_arguments(p.oid) end || ')',
            n.nspname || ' TYPE ' || quote_ident(t.typname), '- SCHEMA ' || quote_ident(s.nspname), '- LANGUAGE ' || quote_ident(l.lanname), '- FOREIGN DATA WRAPPER ' || quote_ident(w.fdwname))
    from members m left join relations r on m.classid = 'pg_class'::regclass and (r.extension, r.oid) = (m.extension, m.objid)
    left join pg_proc p on m.classid = 'pg_proc'::regclass and p.oid = m.objid left join pg_type t on m.classid = 'pg_type'::regclass and t.oid = m.objid
    left join pg_namespace n on n.oid in (p.pronamespace, t.typnamespace) left join pg_namespace s on m.classid = 'pg_namespace'::regclass and s.oid = m.objid
    left join pg_language l on m.classid = 'pg_language'::regclass and l.oid = m.objid left join pg_foreign_data_wrapper w on m.classid = 'pg_foreign_data_wrapper'::regclass and w.oid = m.objid
    where case when m.classid in ('pg_class'::regclass, 'pg_proc'::regclass, 'pg_type'::regclass, 'pg_namespace'::regclass, 'pg_language'::regclass, 'pg_foreign_data_wrapper'::regclass)
        then pg_get_acl(m.classid, m.objid, 0) is distinct from (select initprivs from pg_init_privs i where (i.classoid, i.objoid, i.objsubid) = (m.classid, m.objid, 0)) end
), entries(extension, entry) as (
    select oid, unnest(array[format('3079 %s EXTENSION ', oid), format('0 0 COMMENT - EXTENSION %s ', quote_ident(extname))]) from pg_extension
    union select extension, format(case kind when 'S' then '0 0 SEQUENCE SET %2$s ' else '0 %1$s TABLE DATA ' end, oid, name) from relations where kind in ('r', 'p', 'S')
    union select extension, format('0 0 STATISTICS DATA %s ', name) from relations where kind in ('r', 'p', 'm', 'f')
    union select r.extension, format('0 0 STATISTICS DATA %s %s ', n.nspname, c.relname) from relations r join pg_index x on x.indrelid = r.oid join pg_class c on c.oid = x.indexrelid join pg_namespace n on n.oid = c.relnamespace
    union select extension, format('0 0 ACL %s ', label) from privileges where label is not null
    union select extension, format('0 0 ACL %s.', replace(quoted, ' TABLE ', ' COLUMN ')) from relations where exists (select from pg_attribute where attrelid = oid and attacl is not null)
    union select m.extension, format('826 %s DEFAULT ACL ', a.oid) from members m join pg_default_acl a on m.classid = 'pg_namespace'::regclass and a.defaclnamespace = m.objid
    union select m.extension, format('6106 %s PUBLICATION TABLE ', p.oid) from relations m join pg_publication_rel p on p.prrelid = m.oid
    union select m.extension, format('6237 %s PUBLICATION TABLES IN SCHEMA ', p.oid) from members m join pg_publication_namespace p on m.classid = 'pg_namespace'::regclass and p.pnnspid = m.objid
), extensions(oid, name, version, level, statement) as (
    select e.oid, e.extname, e.extversion, (select count(*) from requirements r where r.extension = e.oid), format(
            'DO %L', format('BEGIN EXECUTE concat(%L, (SELECT format('' VERSION %%L'', version) FROM pg_catalog.pg_available_extension_versions WHERE name = %L AND version = %L)); END',
                            format('CREATE EXTENSION IF NOT EXISTS %I WITH SCHEMA %I', e.extname, n.nspname), e.extname, e.extversion))
        from pg_extension e join pg_namespace n on n.oid = e.extnamespace where e.extname <> 'plpgsql'
)
select jsonb_build_object(
    'roles', (select coalesce(jsonb_object_agg(r.rolname, jsonb_build_object('comment', r.comment,
        'create', format('CREATE ROLE %s %s CONNECTION LIMIT %s%s', r.name, concat_ws(' ', case when rolsuper then 'SUPERUSER' end, case when rolcreatedb then 'CREATEDB' end, case when rolcreaterole then 'CREATEROLE' end,
                         case when rolreplication then 'REPLICATION' end, case when rolbypassrls then 'BYPASSRLS' end, case when not rolinherit then 'NOINHERIT' end, case when rolcanlogin then 'LOGIN' end), rolconnlimit,
                         ' VALID UNTIL ' || quote_literal(to_jsonb(rolvaliduntil) #>> '{}')),
        'finish', array(
            select format('COMMENT ON ROLE %s IS %L', r.name, r.comment) where r.comment is not null
            union all select format('GRANT %I TO %s WITH ADMIN %s, INHERIT %s, SET %s', pg_get_userbyid(m.roleid), r.name, bool_or(admin_option)::text, bool_or(inherit_option)::text, bool_or(set_option)::text)
                from pg_auth_members m where m.member = r.oid group by m.roleid
            union all select statement from configured where role = r.oid and not is_local order by 1
        ))), '{}') from roles r),
    'create', (select concat('CREATE DATABASE %I TEMPLATE template0', replace(concat(format(' OWNER %I ENCODING %L LOCALE_PROVIDER %s LC_COLLATE %L LC_CTYPE %L CONNECTION LIMIT %s', pg_get_userbyid(datdba), pg_encoding_to_char(encoding),
                          case datlocprovider when 'b' then 'builtin' when 'i' then 'icu' else 'libc' end, datcollate, datctype, case when $1 then -1 else datconnlimit end),
                          case datlocprovider when 'b' then ' BUILTIN_LOCALE ' when 'i' then ' ICU_LOCALE ' end || quote_literal(datlocale), ' ICU_RULES ' || quote_literal(daticurules)), '%', '%%')) from target),
    'comment', (select shobj_description(oid, 'pg_database') from target),
    'entries', array(select format('2615 %s SCHEMA ', oid) from schemas),
    'prepare', array(select statement from prepared where step > 2 order by step, statement),
    'extensions', (select coalesce(jsonb_agg(jsonb_build_object('name', name, 'version', version, 'create', statement,
        'requires', array(select extname from requirements r join pg_extension x on x.oid = r.required where r.extension = e.oid order by 1),
        'dependents', array(select object from needs where extension = e.oid order by 1),
        'tables', array(select path from relations r join pg_extension x on x.oid = r.extension and r.oid = any(x.extconfig) where x.oid = e.oid and kind <> 'S' order by 1),
        'relations', array(select path from relations where extension = e.oid and kind <> 'S' order by 1),
        'entries', array(select entry from entries where extension = e.oid order by 1)) order by level, name), '[]') from extensions e),
    'access', array(select statement from prepared where step < 3 and not $1 order by step, statement)
)

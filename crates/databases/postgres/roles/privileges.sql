with recursive request as (
    select d.oid as database, datdba, case when current_setting('server_version_num')::int < 190000 then 'SET' else 'USAGE' end as grantor_right, r.* from pg_database d
    cross join jsonb_to_record($1) r(scope text, grants jsonb, roles text[], writer text, leaving text[], schema text, owner text, reserved_schemas text[], withheld_schemas text[])
    where datname = current_database()
), kinds(kind, type) as (
    values ('DATABASE', 'd'), ('SCHEMA', 'n'), ('TABLE', 'r'), ('SEQUENCE', 's'), ('ROUTINE', 'f'), ('QUERY', 'f'), ('TYPE', 'T'), ('LARGE OBJECT', 'L')
), former_owners(oid, role, is_superuser, is_leaving) as (
    select r.oid, rolname, rolsuper, not rolsuper and rolname::text <> all(roles) from request cross join pg_roles r
    where scope <> 'access' and r.oid <> datdba and (rolname::text = any(roles || leaving) or scope = 'adopted' and not starts_with(rolname, 'pg_') and (not rolsuper or pg_has_role(r.oid, 'USAGE'))
        and (r.oid = 10 or exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = r.oid and deptype = 'o' and dbid = database)))
), leaving(oid, role) as (
    select oid, role from former_owners where is_leaving union select r.oid, rolname from request join pg_roles r on rolname::text = any(leaving) and (scope = 'access' or not rolsuper)
), grantees(oid, role, rights, is_exact) as (
    select r.oid, rolname, value, scope <> 'access' from request cross join jsonb_each(grants) join pg_roles r on rolname = key
    union all select 0, null, null, true from request where scope <> 'access'
    union all select oid, role, null, true from leaving
    union all select r.oid, rolname, null, true from request join pg_roles r on schema is not null and not grants ? rolname cross join shobj_description(r.oid, 'pg_authid') comment
        where case when comment is json object then comment::jsonb ->> 'owner' end = owner
), settings(role, name, value) as (
    select setrole, option_name, option_value from request join pg_db_role_setting on setdatabase = database cross join pg_options_to_table(setconfig)
), schemas(oid, name, owner, is_reserved) as (
    select 0::oid, null, null::oid, false
    union all select n.oid, nspname, nspowner, nspname::text = any(reserved_schemas) from request
    join pg_namespace n on case when schema is null then nspname <> 'information_schema' and not starts_with(nspname, 'pg_') else nspname = schema end
), extension_members(classid, oid) as (
    select classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union all select 'pg_namespace'::regclass, s.oid from pg_extension join schemas s on s.oid = extnamespace cross join request
    where not extrelocatable and name <> 'public' and s.owner <> datdba
), owned(classid, oid, schema, owner, kind, name, acl) as (
    select 'pg_database'::regclass::oid, oid, 0::oid, datdba, 'DATABASE', null, datacl from pg_database where datname = current_database()
    union all select 'pg_namespace'::regclass, oid, oid, nspowner, 'SCHEMA', null, nspacl from pg_namespace
    union all select 'pg_class'::regclass, oid, relnamespace, relowner, case relkind when 'S' then 'SEQUENCE' else 'TABLE' end, null, relacl
    from pg_class where relkind in ('r', 'p', 'v', 'm', 'f', 'S')
    union all select 'pg_proc'::regclass, oid, pronamespace, proowner, case when provolatile = 'v' or prosecdef then 'ROUTINE' else 'QUERY' end, proname, proacl from pg_proc
    union all select classid, objid, refobjid, coalesce((select o.refobjid from pg_shdepend o join request on dbid = database
        where (o.classid, o.objid, o.deptype) = (d.classid, d.objid, 'o')), 10), null, null, null
    from pg_depend d where refclassid = 'pg_namespace'::regclass and deptype = 'n'
        and classid not in ('pg_class'::regclass, 'pg_proc'::regclass, 'pg_extension'::regclass, 'pg_ts_parser'::regclass, 'pg_ts_template'::regclass)
        and not exists (select from pg_depend i where (i.classid, i.objid, i.deptype) = (d.classid, d.objid, 'i'))
    union all select 'pg_language'::regclass, oid, 0, lanowner, null, null, null from pg_language where oid >= 16384
    union all select 'pg_foreign_server'::regclass, oid, 0, srvowner, null, null, null from pg_foreign_server
    union all select 'pg_publication'::regclass, oid, 0, pubowner, null, null, null from pg_publication
    union all select 'pg_subscription'::regclass, s.oid, 0, subowner, null, null, null from pg_subscription s join request on database = subdbid join pg_roles r on r.oid = subowner and not rolsuper
    union all select 'pg_largeobject'::regclass, oid, 0, lomowner, null, null, null from pg_largeobject_metadata
), objects as (
    select row_number() over () as id, o.classid, o.oid, coalesce((select refobjid from pg_depend where kind = 'SEQUENCE' and classid = 'pg_class'::regclass and objid = o.oid
               and refclassid = 'pg_class'::regclass and refobjsubid > 0 and deptype in ('a', 'i')), o.oid) as root, s.oid as schema, '' as command, kind, o.name, o.owner,
           case when f.oid is null then o.owner when classid = 'pg_largeobject'::regclass then w.oid else datdba end as successor, coalesce(acl, acldefault(type::"char", o.owner)) as acl,
           not is_reserved as is_compared, s.name is null or s.name <> all(withheld_schemas) as is_granted
    from owned o join schemas s on s.oid = o.schema cross join request r left join pg_roles w on w.rolname = writer left join kinds using (kind)
    left join former_owners f on f.oid = o.owner and not (is_reserved and (is_superuser or not grants ? role and not is_leaving))
    where (classid, o.oid) not in (table extension_members) and (r.schema is null or kind <> 'DATABASE')
    union all
    select -row_number() over (), 0, 0, 0, s.oid, format('ALTER DEFAULT PRIVILEGES FOR ROLE %s%s ', datdba::regrole, ' IN SCHEMA ' || quote_ident(name)), kind, null, datdba, datdba,
           coalesce(defaclacl, acldefault(type::"char", datdba)), true, name is null
    from request r cross join schemas s join kinds on kind in ('SCHEMA', 'TABLE', 'SEQUENCE', 'ROUTINE')
    left join pg_default_acl d on defaclrole = datdba and replace(defaclobjtype::text, 'S', 's') = type and defaclnamespace = s.oid
    where scope <> 'access' and r.schema is null and (name is null or d.oid is not null and not is_reserved)
), entries(object, grantor, grantee, privilege, is_grantable) as materialized (
    select id, e.* from objects cross join aclexplode(acl) e where is_compared and successor = owner
    union all select id, grantor, grantee, format('%s (%I)', privilege_type, attname), is_grantable
    from objects join pg_attribute on classid = 'pg_class'::regclass and attrelid = oid cross join aclexplode(attacl) where is_compared and successor = owner
), grantors(object, grantor) as (
    select id, successor from objects
    union select object, grantee from grantors join entries using (object, grantor) cross join request
    where is_grantable and pg_has_role(grantee, grantor_right) and grantee not in (select oid from grantees where is_exact)
), desired(object, grantee, privilege) as (
    select id, g.oid, jsonb_array_elements_text(case kind when 'TABLE' then rights -> 'tables' when 'SEQUENCE' then rights -> 'sequences' when 'SCHEMA' then '["USAGE"]'
        when 'DATABASE' then case when rights -> 'tables' ? 'INSERT' then '["CONNECT", "TEMPORARY"]' else '["CONNECT"]' end::jsonb
        else case when rights -> 'routines' = '"all"' or kind = 'QUERY' and rights -> 'routines' = '"queries"' or rights -> 'routines' -> 'named' ? name then '["EXECUTE"]' end::jsonb end)
    from objects cross join grantees g where kind is not null and rights is not null and is_compared and is_granted
    union
    select o.id, r.oid, privilege_type from request join pg_shdepend s on dbid = database and refclassid = 'pg_authid'::regclass and deptype = 'a' and s.classid <> 'pg_default_acl'::regclass
    join pg_roles r on r.oid = refobjid and not rolsuper and r.oid not in (select oid from grantees) left join objects m on (m.classid, m.oid) = (s.classid, objid)
    join objects o on o.classid = 'pg_database'::regclass or (o.classid, o.oid) = ('pg_namespace'::regclass, m.schema) cross join aclexplode(o.acl) e
    where scope = 'adopted' and e.grantee = 0 and privilege_type in ('CONNECT', 'USAGE')
), compared as (
    select o.*, grantee, privilege, d.object is not null as is_desired, grantor, is_exact and grantee <> successor and (d.object is null or is_grantable or grantor <> successor) as is_excess
    from desired d full join (
        select e.*, g.oid is not null as is_exact from entries e left join grantees g on g.oid = grantee and g.is_exact where g.oid is null or (object, grantor) in (table grantors)
    ) e using (object, grantee, privilege) join objects o on id = object
), corrections(classid, oid, root, command, kind, step, grantor, action, grantee) as (
    select classid, oid, root, command, kind, 1, grantor, format('REVOKE %s ON %%s FROM %%s CASCADE', replace(string_agg(distinct privilege, ', '), '%', '%%')), grantee
    from compared where is_excess group by id, classid, oid, root, command, kind, grantor, grantee
    union all select classid, oid, root, command, kind, 2, successor, format('GRANT %s ON %%s TO %%s', string_agg(distinct privilege, ', ') filter (where is_desired)), grantee
    from compared group by id, classid, oid, root, command, kind, successor, grantee having bool_or(is_desired) and bool_or(is_excess or grantor is null)
    union all select classid, oid, root, '', null, 0, null, 'ALTER %s OWNER TO %s', successor from objects where successor <> owner and root = oid
    union all select classid, objid, objid, '', null, 3, grantor,
        format('REVOKE %s ON %%s FROM %%s CASCADE', replace(string_agg(distinct concat(privilege_type, ' (' || quote_ident(attname) || ')'), ', '), '%', '%%')), grantee
    from request join pg_shdepend on refclassid = 'pg_authid'::regclass and deptype = 'a' and dbid = database and classid <> 'pg_default_acl'::regclass join leaving l on l.oid = refobjid
    cross join aclexplode(case when dbid = database then pg_get_acl(classid, objid, objsubid) end)
    left join pg_attribute on classid = 'pg_class'::regclass and objsubid > 0 and attrelid = objid and attnum = objsubid
    where grantee = refobjid and pg_has_role(grantor, grantor_right) and grantor not in (select oid from leaving) group by classid, objid, grantor, grantee
    union all select 0, 0, f.oid, format('ALTER DEFAULT PRIVILEGES FOR ROLE %I%s ', role, ' IN SCHEMA ' || quote_ident(nspname)), kind, step, null, action, grantee
    from former_owners f join pg_default_acl on defaclrole = f.oid join kinds on replace(defaclobjtype::text, 'S', 's') = type and kind <> 'QUERY'
    left join pg_namespace n on n.oid = defaclnamespace cross join lateral (
        select distinct 1, 'REVOKE ALL ON %s FROM %s CASCADE', grantee from aclexplode(defaclacl)
        union all select distinct 2, 'GRANT ALL ON %s TO %s', grantee from aclexplode(acldefault(type::"char", f.oid)) where defaclnamespace = 0) r(step, action, grantee)
), changes(rank, classid, root, step, statement) as (
    select case classid when 'pg_database'::regclass then 0 when 0 then 1 when 'pg_namespace'::regclass then 2 else 3 end, classid, root, step,
           concat('SET LOCAL ROLE ' || case grantor_right when 'SET' then grantor::regrole end || '; ', command, format(action, target,
               concat(coalesce(nullif(grantee, 0)::regrole::text, 'PUBLIC'), ' GRANTED BY ' || case when grantor_right = 'USAGE' and command = '' then grantor::regrole end)))
    from corrections cross join request cross join lateral (
        select concat_ws(' ', case when type in ('function', 'procedure', 'aggregate') then 'ROUTINE' when type ~ '(view|table)$' then 'TABLE' when type = 'statistics object' then 'STATISTICS'
            when type = 'server' and grantor is not null then 'FOREIGN SERVER' else upper(replace(type, '-', ' ')) end, identity) from pg_identify_object(classid, oid, 0) where command = ''
        union all select kind || 'S' where command <> '') o(target)
    union all
    select 0, 0, oid, 1, format('GRANT CONNECT ON DATABASE %I TO %I', current_database(), role) from request cross join grantees
    where schema is not null and rights is not null and not has_database_privilege(oid, database, 'CONNECT')
    union all
    select 0, 'pg_policy'::regclass, p.oid, 0, format('ALTER POLICY %I ON %s TO %s', polname, polrelid::regclass,
        string_agg(distinct case when l.oid is null then member::regrole::text else quote_ident(writer) end, ', '))
    from request cross join pg_policy p cross join unnest(polroles) member left join leaving l on l.oid = member where scope = 'adopted' group by p.oid, polname, polrelid having count(l.oid) > 0
    union all
    select 0, 'pg_user_mapping'::regclass, umid, 0, format('DO %L; DROP USER MAPPING FOR %I SERVER %I', format($$DECLARE mapping_options text; BEGIN
            PERFORM set_config('role', %L, true);
            SELECT ' OPTIONS (' || string_agg(format('%%I %%L', option_name, option_value), ', ') || ')' INTO mapping_options FROM pg_user_mappings, pg_options_to_table(umoptions) WHERE umid = %s;
            PERFORM set_config('role', 'none', true);
            EXECUTE concat(%L, mapping_options);
        EXCEPTION WHEN OTHERS THEN RAISE EXCEPTION USING ERRCODE = SQLSTATE, MESSAGE = SQLERRM; END$$,
            case when current_setting('is_superuser')::bool then 'none' else role end, umid, format('CREATE USER MAPPING IF NOT EXISTS FOR %I SERVER %I', writer, srvname)), role, srvname)
    from request cross join leaving l join pg_user_mappings on umuser = l.oid where scope = 'adopted' and (current_setting('is_superuser')::bool or has_server_privilege(l.oid, srvid, 'USAGE'))
    union all
    select 4, 0, f.oid, 2, format('REASSIGN OWNED BY %I TO %s', role, datdba::regrole) from request cross join former_owners f
    where not is_superuser and role <> writer and exists (select from pg_extension where extowner = f.oid)
        and not exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = f.oid and deptype = 'o' and dbid = 0)
    union all
    select 5, 0, g.oid, 2, format('ALTER ROLE %I IN DATABASE %I %s', g.role, current_database(), coalesce(format('SET %s TO %L', d.name, d.value), 'RESET ' || d.name))
    from request left join pg_roles w on w.rolname = writer cross join grantees g cross join lateral (
        select 'default_transaction_read_only', 'on' where not rights -> 'tables' ? 'INSERT'
        union all select 'temp_file_limit', (select value from settings where role = w.oid and name = 'temp_file_limit')) d(name, value)
    left join settings s on (s.role, s.name) = (g.oid, d.name) where schema is null and rights is not null and d.value is distinct from s.value
)
select string_agg(statement, '; ' order by step, statement) || format('; SET LOCAL ROLE %I', current_user) from (
    select * from changes
    union all select -1, 0, r.oid, 0, format('GRANT %I TO %I WITH SET TRUE, INHERIT TRUE', rolname, current_user)
    from request join pg_roles r on scope <> 'access' and rolname = any(roles) or r.oid in (select oid from former_owners)
    where not (pg_has_role(r.oid, 'SET') and pg_has_role(r.oid, 'USAGE')) and pg_has_role(r.oid, 'MEMBER WITH ADMIN OPTION') and exists (select from changes)
) c group by rank, classid, root order by rank, classid, root

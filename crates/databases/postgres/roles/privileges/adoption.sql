, undeclared_owners(oid, role, name) as (
    select oid, rolname::text, quote_ident(rolname) from pg_roles where rolname::text = any($2) and not rolsuper
), public_rights(classid, oid, privilege, object) as (
    select 'pg_database'::regclass, d.oid, privilege_type, format('DATABASE %I', datname) from pg_database d cross join aclexplode(coalesce(datacl, acldefault('d', datdba)))
        where datname = current_database() and grantee = 0 and privilege_type = 'CONNECT'
    union all select 'pg_namespace'::regclass, n.oid, privilege_type, format('SCHEMA %I', nspname) from pg_namespace n cross join aclexplode(nspacl) where grantee = 0 and privilege_type = 'USAGE'
), guests(oid, name, classid, object) as (
    select r.oid, quote_ident(rolname), refs.classid, refs.objid
    from pg_shdepend held join pg_database d on d.oid = dbid join pg_roles r on r.oid = refobjid cross join pg_identify_object(held.classid, held.objid, 0) identified
    cross join lateral (values ('pg_database'::regclass, d.oid), ('pg_namespace'::regclass, to_regnamespace(identified.schema)::oid)) refs(classid, objid)
    where $3 and datname = current_database() and refclassid = 'pg_authid'::regclass and deptype = 'a' and held.classid <> 'pg_default_acl'::regclass and not rolsuper and rolname::text <> all($2)
), changes(classid, oid, step, statement) as (
    select g.classid::oid, p.oid, 0, format('GRANT %s ON %s TO %s', privilege, p.object, name)
    from guests g join public_rights p on p.classid = g.classid and p.oid = g.object
    where not exists (select from aclexplode(pg_get_acl(p.classid, p.oid, 0)) where grantee = g.oid and privilege_type = privilege)
    group by g.classid, p.oid, privilege, p.object, name
    union all
    select 'pg_policy'::regclass::oid, p.oid, 0, format('ALTER POLICY %I ON %s TO %s', polname, polrelid::regclass, string_agg(distinct quote_ident(case when u.oid is null then pg_get_userbyid(member) else $1 end), ', '))
    from pg_policy p cross join unnest(polroles) member left join undeclared_owners u on u.oid = member group by p.oid, polname, polrelid having count(u.oid) > 0
    union all
    select 'pg_user_mapping'::regclass, umid, step, action
    from undeclared_owners u join pg_user_mappings on umuser = u.oid cross join lateral (values
        (0, format('DO %L', format('DECLARE mapping_options text; BEGIN
            PERFORM set_config(''role'', %L, true);
            SELECT format('' OPTIONS (%%s)'', string_agg(format(''%%I %%L'', option_name, option_value), '', '')) INTO mapping_options
            FROM pg_user_mappings, pg_options_to_table(umoptions) WHERE umid = %s HAVING count(*) > 0;
            PERFORM set_config(''role'', ''none'', true);
            EXECUTE concat(%L, mapping_options);
        EXCEPTION WHEN OTHERS THEN RAISE EXCEPTION USING ERRCODE = SQLSTATE, MESSAGE = SQLERRM; END',
            case when current_setting('is_superuser')::bool then 'none' else role end, umid, format('CREATE USER MAPPING IF NOT EXISTS FOR %I SERVER %I', $1, srvname)))),
        (1, format('DROP USER MAPPING FOR %s SERVER %I', name, srvname))
    ) mapping_changes(step, action) where current_setting('is_superuser')::bool or has_server_privilege(u.oid, srvid, 'USAGE')
    union all
    select classid, r.oid, 0, statement from revocations r join undeclared_owners u on u.oid = r.role
)
select string_agg(statement, '; ' order by step, statement) from changes group by classid, oid order by classid not in ('pg_policy'::regclass, 'pg_user_mapping'::regclass), classid, oid

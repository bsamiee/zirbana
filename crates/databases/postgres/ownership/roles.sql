select coalesce(jsonb_object_agg(rolname, jsonb_build_object(
            'comment', shobj_description(oid, 'pg_authid'), 'can_login', rolcanlogin, 'connection_limit', nullif(rolconnlimit, -1),
            'has_sessions', exists (select from pg_stat_activity where usesysid = accounts.oid),
            'password', case when rolpassword is null or rolvaliduntil <> 'infinity' then '"missing"'
                             when starts_with(rolpassword, 'SCRAM-SHA-256$') then jsonb_build_object('scram', rolpassword) else '"hidden"' end,
            'attributes', to_jsonb(array(select attribute from (values
                (rolsuper, 'SUPERUSER'), (rolcreatedb, 'CREATEDB'), (rolcreaterole, 'CREATEROLE'), (rolreplication, 'REPLICATION'), (rolbypassrls, 'BYPASSRLS')) attributes(is_set, attribute)
                where is_set and rolname <> current_user)),
            'memberships', to_jsonb(array(
                select jsonb_build_object('role', pg_get_userbyid(roleid), 'grantor', pg_get_userbyid(grantor), 'is_revocable', pg_has_role(grantor, 'USAGE'), 'options', to_jsonb(array(
                    select option from (values (admin_option, 'admin'), (inherit_option, 'inherit'), (set_option, 'set')) options(is_set, option) where is_set)))
                from pg_auth_members where member = accounts.oid and rolname <> current_user)),
            'is_administered', pg_has_role(oid, 'MEMBER WITH ADMIN OPTION'),
            'settings', to_jsonb(array(
                select array[coalesce(datname::text, ''), option_name, option_value]
                from pg_db_role_setting left join pg_database d on d.oid = setdatabase cross join pg_options_to_table(setconfig) where setrole = accounts.oid)),
            'owned_databases', to_jsonb(array(select datname::text from pg_database d where datdba = accounts.oid
                or exists (select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = accounts.oid and deptype = 'o' and dbid = d.oid))),
            'databases', to_jsonb(array(select datname::text from pg_database d where datallowconn and (
                exists (select from aclexplode(datacl) where grantee = accounts.oid and grantee <> datdba and pg_has_role(grantor, 'USAGE'))
                or current_setting('is_superuser')::bool and exists (
                    select from pg_shdepend where refclassid = 'pg_authid'::regclass and refobjid = accounts.oid and deptype = 'a' and dbid = d.oid and classid <> 'pg_default_acl'::regclass)))))), '{}')
from accounts

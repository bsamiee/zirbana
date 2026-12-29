select current_setting('server_version_num')::int / 10000 as major, current_setting('max_connections')::int as max_connections,
       current_setting('superuser_reserved_connections')::int + current_setting('reserved_connections')::int as reserved_connections,
       (select coalesce(jsonb_object_agg(name, setting), '{}') from pg_settings where name = any($3)) as library_paths,
       (select coalesce(jsonb_object_agg(datname, jsonb_build_object('owner', pg_get_userbyid(datdba), 'comment', shobj_description(oid, 'pg_database'))), '{}')
        from pg_database where datname = any($1)) as databases,
       (select coalesce(jsonb_object_agg(rolname, jsonb_build_object(
                   'comment', shobj_description(oid, 'pg_authid'), 'connection_limit', nullif(rolconnlimit, -1), 'is_enabled', rolcanlogin,
                   'restrictions', to_jsonb(array(
                       select jsonb_build_array(null, format('ALTER ROLE %I %s', rolname, attribute)) from (values
                           (rolsuper, 'NOSUPERUSER'), (rolcreatedb, 'NOCREATEDB'), (rolcreaterole, 'NOCREATEROLE'), (rolreplication, 'NOREPLICATION'), (rolbypassrls, 'NOBYPASSRLS')) held(is_held, attribute)
                           where is_held and rolname <> current_user
                       union all select jsonb_build_array(case when inherit_option and set_option and not admin_option then pg_get_userbyid(roleid) end,
                           format('REVOKE %I FROM %I GRANTED BY %I CASCADE', pg_get_userbyid(roleid), rolname, pg_get_userbyid(grantor)))
                           from pg_auth_members where member = accounts.oid and rolname <> current_user and pg_has_role(grantor, 'USAGE'))),
                   'entered', to_jsonb(array(select distinct datname::text from pg_database cross join aclexplode(datacl)
                                                where grantee = accounts.oid and grantee <> datdba and datallowconn and pg_has_role(grantor, 'USAGE'))),
                   'is_connected', exists (select from pg_stat_activity where usesysid = accounts.oid),
                   'needs_password', rolpassword is null or coalesce(rolvaliduntil <> 'infinity', false),
                   'verifier', (select jsonb_build_object('rounds', scram[1]::int, 'salt', scram[2], 'server_key', scram[3])
                                from regexp_match(rolpassword, '^SCRAM-SHA-256\$(\d+):([^$]+)\$[^:]+:(.+)$') scram where scram is not null))), '{}')
        from accounts where rolname = any($2)) as roles

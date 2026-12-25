select current_setting('max_connections')::int as max_connections,
       current_setting('superuser_reserved_connections')::int + current_setting('reserved_connections')::int as reserved_connections,
       (select coalesce(jsonb_object_agg(name, setting), '{}') from pg_settings where name = any($3)) as library_paths,
       (select coalesce(jsonb_object_agg(datname, jsonb_build_object('owner', pg_get_userbyid(datdba), 'comment', shobj_description(oid, 'pg_database'))), '{}')
        from pg_database where datname = any($1)) as databases,
       (select coalesce(jsonb_object_agg(rolname, jsonb_build_object(
                   'comment', shobj_description(oid, 'pg_authid'), 'is_enabled', rolcanlogin,
                   'is_widened', rolsuper or rolcreatedb or rolcreaterole or rolreplication or rolbypassrls or exists (select from pg_auth_members where member = r.oid and pg_has_role(grantor, 'USAGE')),
                   'connection_limit', nullif(rolconnlimit, -1), 'is_expiring', coalesce(rolvaliduntil <> 'infinity', false), 'is_connected', exists (select from pg_stat_activity where usesysid = r.oid), 'verifier', verifier)), '{}')
        from accounts r left join lateral (
            select jsonb_build_object('rounds', scram[1]::int, 'salt', encode(decode(scram[2], 'base64'), 'hex'), 'server_key', encode(decode(scram[3], 'base64'), 'hex'))
            from regexp_match(rolpassword, '^SCRAM-SHA-256\$(\d+):([^$]+)\$[^:]+:(.+)$') scram where scram is not null
        ) stored(verifier) on true
        where rolname = any($2)) as roles

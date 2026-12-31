select current_setting('server_version_num')::int / 10000 as major, current_setting('max_connections')::int as max_connections,
       current_setting('superuser_reserved_connections')::int + current_setting('reserved_connections')::int as reserved_connections,
       (select coalesce(jsonb_object_agg(name, setting), '{}') from pg_settings where name = any($3)) as library_paths,
       (select coalesce(jsonb_object_agg(datname, jsonb_build_object('owner', pg_get_userbyid(datdba), 'adopted_from', mark ->> 'adopted_from',
                   'claim', case when mark ->> 'owner' is null then 'nobody' when mark ->> 'owner' = $4 then 'own' else 'another' end,
                   'settings_drifted', coalesce((mark ->> 'settings_pending')::bool, false))), '{}')
        from pg_database cross join lateral (select case when comment is json object then comment::jsonb end from shobj_description(oid, 'pg_database') comment) marks(mark)
        where datname = any($1)) as databases

session as materialized (
    select pid, datname as database, usename as role, nullif(application_name, '') as application,
           case when backend_type is not null then jsonb_build_object('backend_type', backend_type, 'state', coalesce(state, 'unknown'), 'wait_event_type', wait_event_type) end as status,
           extract(epoch from statement_timestamp() - xact_start) as transaction_duration, case when state = 'active' then extract(epoch from statement_timestamp() - query_start) end as statement_duration
    from pg_catalog.pg_stat_activity where pid <> pg_backend_pid()
    union all select 0, null, null, null, '{"backend_type": "prepared transaction", "state": "unknown"}', null, null
)

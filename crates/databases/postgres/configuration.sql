with desired(name, value) as (
    select lower(key), value from jsonb_each_text($1) union all select $2, null
), file as materialized (
    select lower(name) as name, setting, applied, error, sourcefile, sourceline, sourcefile = current_setting('config_file') as is_own from pg_file_settings
), parameter as materialized (
    select lower(name) as name, context, source, pending_restart, setting, boot_val from pg_settings where exists (select from file)
), setting as materialized (
    select name, value, context, pending_restart, value is distinct from own.setting and name <> $2 as is_changed,
           desired.name is not null and (source = 'command line' or name in (select name from file where sourcefile = current_setting('data_directory') || '/postgresql.auto.conf')) as is_overridden,
           coalesce((context = 'postmaster' or name in ('pg_net.database_name', 'pg_net.username')) and value is distinct from current_setting(name, true), false) as restarts,
           context in ('backend', 'superuser-backend') or name in ('session_preload_libraries', 'local_preload_libraries') as reconnects,
           pg_is_in_recovery() and name in ('max_connections', 'max_locks_per_transaction', 'max_prepared_transactions', 'max_wal_senders', 'max_worker_processes')
               and case when pg_input_is_valid(coalesce(value, boot_val), 'integer') then coalesce(value, boot_val)::integer < parameter.setting::integer else false end as is_lowered
    from desired full join (select name, setting from file where is_own) own using (name) full join parameter using (name)
)
select json_build_object(
    'overridden', array(select distinct name from setting where is_overridden order by name),
    'unavailable', array(select name from setting where is_changed and value is not null and coalesce(context = 'internal', strpos(name, '.') = 0) order by name),
    'errors', array(select concat_ws(' ', sourcefile || ':' || sourceline, name, error) from file
                    where error is not null and sourcefile is not null and name not in (select name from setting where pending_restart)),
    'stale', (select case when stated is null then format('its files state no usable %s', $2)
                          when stated is distinct from running then format('it runs %s %L where its file states %L', $2, running, stated) end
              from (select max(setting) filter (where applied), current_setting($2, true) from file where name = $2) revision(stated, running)),
    'configured', (select coalesce(jsonb_object_agg(name, case when pending_restart then current_setting(name) else file.setting end), '{}')
                   from file left join parameter using (name) where (applied or pending_restart) and name <> $2 and name in (select name from file where is_own)),
    'reload', array(select name from setting where is_changed and (is_lowered or not restarts)),
    'restart', array(select name from setting where case when is_changed then restarts else pending_restart end and not is_lowered),
    'afterReplay', array(select name from setting where is_lowered),
    'reconnect', array(select name from setting where is_changed and reconnects and (is_lowered or not restarts)),
    'outdated', array(select pid from pg_stat_activity where backend_type = 'client backend' and backend_start < pg_conf_load_time() and pid <> pg_backend_pid()))

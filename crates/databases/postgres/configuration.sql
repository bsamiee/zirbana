with desired as (
    select lower(key) as name, value from jsonb_each_text($1)
), files as materialized (
    select lower(name) as name, setting, applied, error, sourcefile, sourceline from pg_file_settings
), parameters as materialized (
    select lower(name) as name, context, source, pending_restart, setting as running from pg_settings where exists (select from files)
), lowered as materialized (
    select name from pg_settings left join desired using (name)
    where pg_is_in_recovery() and name in ('max_connections', 'max_locks_per_transaction', 'max_prepared_transactions', 'max_wal_senders', 'max_worker_processes')
      and case when pg_input_is_valid(coalesce(value, boot_val), 'integer') then coalesce(value, boot_val)::integer < setting::integer end
), changed as (
    select name, value is not null as is_wanted, strpos(name, '.') > 0 as is_custom, context,
           coalesce((context = 'postmaster' or name in ('pg_net.database_name', 'pg_net.username')) and value is distinct from running and name not in (select name from lowered), false) as restarts,
           context in ('backend', 'superuser-backend') or name in ('session_preload_libraries', 'local_preload_libraries') as reconnects
    from desired full join (select name, setting from files where sourcefile = current_setting('config_file') and name <> $2) held using (name)
    left join parameters using (name)
    where value is distinct from setting
), revision as (
    select max(setting) filter (where applied) as stated, current_setting($2, true) as running from files where name = $2
)
select json_build_object(
    'overridden', array(select name from (select name from desired union select $2) stated
                        where name in (select name from files where sourcefile = current_setting('data_directory') || '/postgresql.auto.conf')
                           or name in (select name from parameters where source = 'command line') order by name),
    'unavailable', array(select name from changed where is_wanted and coalesce(context = 'internal', not is_custom) order by name),
    'errors', array(select concat_ws(' ', sourcefile || ':' || sourceline, name, error) from files
                    where error is not null and sourcefile is not null
                      and not exists (select from parameters where parameters.name = files.name and pending_restart)),
    'stale', (select case when stated is null then format('its files state no usable %s', $2)
                          when stated is distinct from running then format('it runs %s %L where its file states %L', $2, running, stated) end from revision),
    'configured', (select coalesce(jsonb_object_agg(name, coalesce(value, setting)), '{}')
                   from files left join (select name, current_setting(name) as value from parameters where pending_restart) pending using (name)
                   where (applied or value is not null) and name <> $2 and name in (select name from files where sourcefile = current_setting('config_file'))),
    'reload', array(select name from changed where not restarts),
    'restart', array((select name from changed where restarts union select name from parameters where pending_restart) except select name from lowered),
    'afterReplay', array(select name from lowered),
    'reconnect', array(select name from changed where reconnects and not restarts),
    'outdated', array(select pid from pg_stat_activity where backend_type = 'client backend' and backend_start < pg_conf_load_time() and pid <> pg_backend_pid()))

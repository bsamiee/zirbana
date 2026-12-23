with desired as (
    select lower(key) as name, value from json_each_text(:'desired')
), files as materialized (
    select lower(name) as name, setting, applied, error, sourcefile from pg_file_settings
), changed as (
    select changed.name, is_wanted, strpos(changed.name, '.') > 0 as is_custom, context,
           changed.name in ('session_preload_libraries', 'local_preload_libraries', 'pg_net.database_name', 'pg_net.username') as is_startup
    from (select name, value is not null as is_wanted
          from desired full join (select name, setting from files where sourcefile = current_setting('config_file') and name <> :'revision') held using (name)
          where value is distinct from setting) changed
    left join pg_settings p on lower(p.name) = changed.name
), classified as (
    select name, is_startup or coalesce(context = 'postmaster', not is_custom) as restarts, context in ('backend', 'superuser-backend') as reconnects,
           is_wanted and coalesce(context = 'internal', not is_custom) as is_refused
    from changed
)
select json_build_object(
    'system', (pg_control_system()).system_identifier,
    'overridden', array(select name from files where sourcefile = current_setting('data_directory') || '/postgresql.auto.conf'
                        and (name = :'revision' or name in (select name from desired)) order by name),
    'unavailable', array(select name from classified where is_refused order by name),
    'reload', array(select name from classified where not restarts),
    'restart', array(select name from classified where restarts union select lower(name) from pg_settings where pending_restart),
    'reconnect', array(select name from classified where not restarts and reconnects),
    'loaded', coalesce((select bool_and(setting = current_setting(:'revision', true) and applied) from files where name = :'revision'), false)
              and not exists (select from files where error is not null))

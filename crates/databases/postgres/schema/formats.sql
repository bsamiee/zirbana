with configured(name, value, rank) as (
    select lower(option_name), option_value, 2 * (setrole = 0)::int + (setdatabase = 0)::int from pg_db_role_setting cross join pg_options_to_table(setconfig)
    where setrole in (0, (select oid from pg_roles where rolname = $1)) and setdatabase in (0, (select oid from pg_database where datname = current_database()))
    union all select name, value, 4
    from xmltable('/table/row' passing case when has_table_privilege('pg_file_settings', 'SELECT') and has_function_privilege('pg_show_all_file_settings()', 'EXECUTE')
        then query_to_xml('select lower(name) as name, setting as value from pg_file_settings where applied', true, false, '') end columns name text, value text)
)
select string_agg(format('SET %I TO %L', name, value), '; ')
from (select distinct on (name) name, value from configured where name in ('timezone', 'datestyle') order by name, rank) formats having count(*) > 0

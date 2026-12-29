with declared as materialized (
    select lower(key) as name, value, coalesce(vartype = 'string', false) as is_text,
           case when p.name is null then strpos(key, '.') > 0
                else (context = 'user' or context = 'superuser' and has_parameter_privilege(p.name, 'SET')) and 'NO_RESET' <> all (pg_settings_get_flags(p.name)) end as is_usable
    from jsonb_each_text($1) left join pg_settings p on lower(p.name) = lower(key)
), wanted as materialized (
    select name, is_text, is_usable, case when is_usable then set_config(name, value, true) end as value from declared
), stored as (
    select lower(split_part(entry, '=', 1)) as name, substring(entry from strpos(entry, '=') + 1) as value
    from pg_db_role_setting join pg_database d on d.oid = setdatabase, unnest(setconfig) entry where datname = current_database() and setrole = 0
)
select (select string_agg(name, ', ' order by name) from wanted where not is_usable),
       (select string_agg(case
            when w.name is null then format('ALTER DATABASE %I RESET %I', current_database(), name)
            when is_text then format('SELECT pg_catalog.set_config(%L, %L, true); ALTER DATABASE %I SET %I FROM CURRENT', name, w.value, current_database(), name)
            else format('ALTER DATABASE %I SET %I TO %L', current_database(), name, w.value) end, '; ')
        from stored s full join wanted w using (name) where s.value is distinct from w.value)

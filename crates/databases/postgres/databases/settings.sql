with declared as materialized (
    select lower(key) as name, vartype, is_usable, c.value from jsonb_each_text($1) left join pg_settings p on lower(p.name) = lower(key)
    cross join lateral (select case when p.name is null then strpos(key, '.') > 0
        else (context = 'user' or context = 'superuser' and has_parameter_privilege(p.name, 'SET')) and 'NO_RESET' <> all (pg_settings_get_flags(p.name)) end) u(is_usable)
    cross join lateral (select case when is_usable then set_config(key, jsonb_each_text.value, true) end) c(value)
), stored as (
    select lower(option_name) as name, option_value as value
    from pg_db_role_setting join pg_database d on d.oid = setdatabase cross join pg_options_to_table(setconfig) where datname = current_database() and setrole = 0
)
select (select string_agg(name, ', ' order by name) from declared where not is_usable),
       (select string_agg(case
            when d.name is null then format('ALTER DATABASE %I RESET %I', current_database(), name)
            when vartype = 'string' then format('SELECT pg_catalog.set_config(%L, %L, true); ALTER DATABASE %I SET %I FROM CURRENT', name, d.value, current_database(), name)
            else format('ALTER DATABASE %I SET %I TO %L', current_database(), name, d.value) end, '; ')
        from stored s full join declared d using (name) where s.value is distinct from d.value and (d.name is not null or $2))

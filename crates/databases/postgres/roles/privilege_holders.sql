select r.rolname::text from pg_catalog.pg_roles r cross join pg_catalog.pg_namespace n
where n.nspname = $1 and not r.rolsuper and not pg_catalog.starts_with(r.rolname, 'pg_')
  and has_database_privilege(r.oid, current_database(), 'CONNECT') and has_schema_privilege(r.oid, n.oid, 'USAGE')
  and not exists (
      select from pg_catalog.pg_class c cross join unnest($2::text[]) privilege
      where c.relnamespace = n.oid and c.relkind in ('r', 'p', 'v', 'm', 'f') and not has_table_privilege(r.oid, c.oid, privilege)
  ) and not exists (
      select from pg_catalog.pg_class c cross join unnest($3::text[]) privilege
      where c.relnamespace = n.oid and case when c.relkind = 'S' then not has_sequence_privilege(r.oid, c.oid, privilege) end
  ) and not exists (
      select from unnest($4::text[]) wanted(name)
      where not exists (select from pg_catalog.pg_proc f where f.pronamespace = n.oid and f.proname = wanted.name)
  ) and not exists (
      select from pg_catalog.pg_proc f
      where f.pronamespace = n.oid and ($4::text[] is null or f.proname::text = any($4)) and not has_function_privilege(r.oid, f.oid, 'EXECUTE')
  )
order by 1

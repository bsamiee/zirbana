select r.rolname::text from pg_catalog.pg_roles r
where not r.rolsuper and r.rolname not like 'pg\_%' escape '\'
  and has_database_privilege(r.oid, current_database(), 'CONNECT') and has_schema_privilege(r.oid, $1::text, 'USAGE')
  and not exists (
      select from pg_catalog.pg_class c cross join unnest($2::text[]) privilege
      where c.relnamespace = $1::text::regnamespace and c.relkind in ('r', 'p') and not c.relispartition and not has_table_privilege(r.oid, c.oid, privilege)
  ) and not exists (
      select from pg_catalog.pg_class c cross join unnest($3::text[]) privilege
      where c.relnamespace = $1::text::regnamespace and case when c.relkind = 'S' then not has_sequence_privilege(r.oid, c.oid, privilege) end
  ) and not exists (
      select from pg_catalog.pg_proc f
      where f.pronamespace = $1::text::regnamespace and ($4::text[] is null or f.proname::text = any($4)) and not has_function_privilege(r.oid, f.oid, 'EXECUTE')
  )
order by 1

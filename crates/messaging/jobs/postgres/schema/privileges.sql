WITH producers AS (
SELECT oid, rolname FROM pg_roles r WHERE NOT r.rolsuper AND r.rolname <> $3
AND r.rolname::text <> ALL($1) AND shobj_description(r.oid, 'pg_authid') = $2
), direct AS (
SELECT grantee FROM pg_database d CROSS JOIN LATERAL aclexplode(d.datacl) a
WHERE d.datname = current_database() AND a.privilege_type = 'CONNECT'
UNION SELECT grantee FROM pg_namespace n CROSS JOIN LATERAL aclexplode(n.nspacl) a
WHERE n.nspname = 'zirbana' AND a.privilege_type = 'USAGE'
UNION SELECT grantee FROM pg_proc p CROSS JOIN LATERAL aclexplode(p.proacl) a
WHERE p.oid IN (to_regproc('zirbana.send'), to_regproc('zirbana.emit')) AND a.privilege_type = 'EXECUTE'
)
SELECT coalesce((SELECT has_schema_privilege(r.oid, 'zirbana', 'USAGE')
AND NOT EXISTS (SELECT FROM pg_class c WHERE c.relnamespace = 'zirbana'::regnamespace AND c.relkind IN ('r', 'p') AND NOT c.relispartition
AND EXISTS (SELECT FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE']) p WHERE NOT has_table_privilege(r.oid, c.oid, p)))
AND NOT EXISTS (SELECT FROM pg_class c WHERE c.relnamespace = 'zirbana'::regnamespace AND CASE WHEN c.relkind = 'S' THEN
NOT (has_sequence_privilege(r.oid, c.oid, 'USAGE') AND has_sequence_privilege(r.oid, c.oid, 'SELECT')) END)
AND NOT EXISTS (SELECT FROM pg_proc f WHERE f.pronamespace = 'zirbana'::regnamespace AND NOT has_function_privilege(r.oid, f.oid, 'EXECUTE'))
FROM pg_roles r WHERE r.rolname = $3), false) AS used,
ARRAY(SELECT r.rolname::text FROM producers r WHERE has_database_privilege(r.oid, current_database(), 'CONNECT')
AND has_schema_privilege(r.oid, 'zirbana', 'USAGE') AND has_function_privilege(r.oid, to_regproc('zirbana.send'), 'EXECUTE')
AND has_function_privilege(r.oid, to_regproc('zirbana.emit'), 'EXECUTE') ORDER BY r.rolname) AS senders,
ARRAY(SELECT r.rolname::text FROM producers r JOIN direct d ON r.oid = d.grantee ORDER BY r.rolname) AS sender_grants

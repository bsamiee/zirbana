SELECT coalesce(jsonb_agg(jsonb_build_object('relation', name, 'reads', reads, 'work', CASE WHEN c.relfilenode <> filenode THEN 'rewrite' WHEN s.seq_scan > 0 THEN 'scan' ELSE 'definition' END) ORDER BY name), '[]')
FROM (SELECT relation, bool_or(mode = 'AccessExclusiveLock') AS reads FROM pg_catalog.pg_locks
      WHERE pid = pg_catalog.pg_backend_pid() AND mode IN ('ShareLock', 'ShareRowExclusiveLock', 'ExclusiveLock', 'AccessExclusiveLock') GROUP BY relation) l
JOIN jsonb_to_recordset(:'held') AS h(oid oid, name text, filenode oid) ON h.oid = l.relation
LEFT JOIN pg_catalog.pg_class c ON c.oid = h.oid
LEFT JOIN pg_catalog.pg_stat_xact_all_tables s ON s.relid = h.oid

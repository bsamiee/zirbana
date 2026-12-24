BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
\if :{?snapshot}
SET TRANSACTION SNAPSHOT :'snapshot';
\endif

SELECT pg_catalog.json_build_object(
    'large_objects', pg_catalog.json_build_array(
        (SELECT pg_catalog.count(*) FROM pg_catalog.pg_largeobject_metadata),
        (SELECT pg_catalog.count(*) FROM pg_catalog.pg_largeobject)
    ),
    'extensions', coalesce((SELECT pg_catalog.json_object_agg(extname, extversion) FROM pg_catalog.pg_extension), '{}'::json),
    'database', pg_catalog.json_build_object(
        'encoding', pg_catalog.pg_encoding_to_char(encoding),
        'locale_provider', datlocprovider,
        'collation', datcollate,
        'ctype', datctype,
        'locale', datlocale,
        'icu_rules', daticurules
    ),
    'sequences', coalesce((
        SELECT pg_catalog.json_object_agg(
            pg_catalog.format('%I.%I', n.nspname, c.relname),
            pg_catalog.json_build_array(CASE WHEN s.seqincrement > 0 THEN held.last_value ELSE ~held.last_value END, held.is_called)
        )
        FROM pg_catalog.pg_sequence s
        JOIN pg_catalog.pg_class c ON c.oid = s.seqrelid
        JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
        CROSS JOIN LATERAL pg_catalog.pg_get_sequence_data(s.seqrelid) held
        WHERE NOT s.seqcycle AND NOT EXISTS (
            SELECT FROM pg_catalog.pg_depend d WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND d.objid = c.oid AND d.deptype = 'e'
        )
    ), '{}'::json)
)
FROM pg_catalog.pg_database
WHERE datname = pg_catalog.current_database();

SELECT pg_catalog.format(
    CASE WHEN c.relkind = 'm' AND NOT c.relispopulated THEN 'SELECT pg_catalog.json_build_array(%L::text, %L::text, NULL)'
         ELSE 'SELECT pg_catalog.json_build_array(%L::text, %L::text, pg_catalog.count(*)) FROM ONLY %I.%I' END,
    n.nspname, c.relname, n.nspname, c.relname
)
FROM pg_catalog.pg_class c
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE c.relkind IN ('r', 'm')
    AND NOT pg_catalog.starts_with(n.nspname, 'pg_')
    AND n.nspname <> 'information_schema'
ORDER BY n.nspname, c.relname
\gexec

COMMIT;

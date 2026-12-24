SELECT pg_catalog.format($inventory$SELECT %L::jsonb || pg_catalog.jsonb_build_object('relations', coalesce((SELECT pg_catalog.jsonb_object_agg(name, rows) FROM (%s) counted(name, rows)), '{}'))$inventory$, pg_catalog.json_build_object(
    'large_objects', pg_catalog.json_build_object('count', (SELECT pg_catalog.count(*) FROM pg_catalog.pg_largeobject_metadata), 'pages', (SELECT pg_catalog.count(*) FROM pg_catalog.pg_largeobject)),
    'locale', pg_catalog.json_build_object('encoding', pg_catalog.pg_encoding_to_char(encoding), 'provider', datlocprovider, 'collation', datcollate, 'ctype', datctype, 'locale', datlocale, 'icu_rules', daticurules),
    'extensions', coalesce((
        SELECT pg_catalog.json_object_agg(e.extname, pg_catalog.json_build_array(e.extversion, (
            SELECT pg_catalog.md5(pg_catalog.string_agg(definition, '' ORDER BY definition)) FROM pg_catalog.pg_depend d CROSS JOIN LATERAL (
                SELECT pg_catalog.pg_get_functiondef(oid) FROM pg_catalog.pg_proc WHERE d.classid = 'pg_catalog.pg_proc'::pg_catalog.regclass AND oid = d.objid AND prokind <> 'a'
                UNION ALL SELECT pg_catalog.concat(relname, pg_catalog.pg_get_viewdef(oid)) FROM pg_catalog.pg_class WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND oid = d.objid AND relkind = 'v'
                UNION ALL SELECT pg_catalog.concat(attrelid::pg_catalog.regclass, attname, pg_catalog.format_type(atttypid, atttypmod)) FROM pg_catalog.pg_attribute
                    WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND attrelid = d.objid AND attnum > 0 AND NOT attisdropped
            ) o(definition) WHERE d.refclassid = 'pg_catalog.pg_extension'::pg_catalog.regclass AND d.refobjid = e.oid AND d.deptype = 'e')))
        FROM pg_catalog.pg_extension e), '{}'),
    'sequences', coalesce((
        SELECT pg_catalog.json_object_agg(c.oid::pg_catalog.regclass, pg_catalog.json_build_array(CASE WHEN s.seqincrement > 0 THEN held.last_value ELSE ~held.last_value END, held.is_called))
        FROM pg_catalog.pg_sequence s JOIN pg_catalog.pg_class c ON c.oid = s.seqrelid CROSS JOIN LATERAL pg_catalog.pg_get_sequence_data(s.seqrelid) held
        WHERE NOT s.seqcycle AND NOT EXISTS (SELECT FROM pg_catalog.pg_depend d WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND d.objid = c.oid AND d.deptype = 'e')), '{}'),
    'views', coalesce((SELECT pg_catalog.json_object_agg(oid::pg_catalog.regclass, relispopulated) FROM pg_catalog.pg_class WHERE relkind = 'm'), '{}'),
    'subscriptions', coalesce((SELECT pg_catalog.json_object_agg(subname, subslotname) FROM pg_catalog.pg_subscription WHERE subdbid = d.oid), '{}')
), coalesce((
    SELECT pg_catalog.string_agg(pg_catalog.format('SELECT %L, (SELECT pg_catalog.count(*) FROM ONLY %s)', c.oid::pg_catalog.regclass, c.oid::pg_catalog.regclass), ' UNION ALL ')
    FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'r' AND NOT pg_catalog.starts_with(n.nspname, 'pg_') AND n.nspname <> 'information_schema'
), 'SELECT NULL::text, NULL::bigint WHERE false')) FROM pg_catalog.pg_database d WHERE datname = pg_catalog.current_database()

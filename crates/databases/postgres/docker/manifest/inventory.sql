WITH members AS (
    SELECT classid, objid, refobjid AS extension FROM pg_depend WHERE refclassid = 'pg_extension'::regclass AND deptype = 'e'
)
SELECT jsonb_build_object(
    'large_objects', (
        SELECT jsonb_build_object('count', count(*) FILTER (WHERE number = 0), 'bytes', coalesce(sum(octet_length(part)), 0),
                                  'contents', coalesce(sum(hashbyteaextended(part, (oid::bigint << 22) + number)), 0)::text)
        FROM pg_largeobject_metadata CROSS JOIN LATERAL (SELECT lo_open(oid, 262144) OFFSET 0) opened(descriptor)
        CROSS JOIN LATERAL (SELECT lo_lseek64(descriptor, 0, 2) OFFSET 0) measured(bytes) CROSS JOIN LATERAL (SELECT bytes + lo_close(descriptor) OFFSET 0) closed(bytes)
        CROSS JOIN LATERAL generate_series(0, greatest(closed.bytes - 1, 0) >> 20) number CROSS JOIN LATERAL lo_get(oid, number << 20, 1 << 20) part),
    'locale', jsonb_build_object('encoding', pg_encoding_to_char(encoding), 'provider', datlocprovider, 'collation', datcollate, 'ctype', datctype, 'locale', datlocale, 'icu_rules', daticurules),
    'extensions', (
        SELECT coalesce(jsonb_object_agg(e.extname, jsonb_build_object('version', e.extversion, 'definition', (
            SELECT md5(string_agg(definition, '' ORDER BY definition)) FROM members m CROSS JOIN LATERAL (
                SELECT pg_get_functiondef(oid) FROM pg_proc WHERE m.classid = 'pg_proc'::regclass AND oid = m.objid AND prokind <> 'a'
                UNION ALL SELECT concat(relname, pg_get_viewdef(oid)) FROM pg_class WHERE m.classid = 'pg_class'::regclass AND oid = m.objid AND relkind = 'v'
                UNION ALL SELECT concat(attrelid::regclass, attname, format_type(atttypid, atttypmod)) FROM pg_attribute WHERE m.classid = 'pg_class'::regclass AND attrelid = m.objid AND attnum > 0 AND NOT attisdropped
            ) o(definition) WHERE m.extension = e.oid))), '{}')
        FROM pg_extension e),
    'sequences', (
        SELECT coalesce(jsonb_object_agg(s.seqrelid::regclass, jsonb_build_array(CASE WHEN s.seqincrement > 0 THEN held.last_value ELSE ~held.last_value END, held.is_called)), '{}')
        FROM pg_sequence s CROSS JOIN LATERAL pg_get_sequence_data(s.seqrelid) held
        WHERE held.last_value IS NOT NULL AND NOT s.seqcycle AND NOT EXISTS (SELECT FROM members m WHERE m.classid = 'pg_class'::regclass AND m.objid = s.seqrelid)),
    'supplied', ARRAY(
        SELECT objid::regclass FROM members WHERE classid = 'pg_class'::regclass
        EXCEPT SELECT listed.oid::regclass FROM pg_extension CROSS JOIN unnest(extconfig, extcondition) listed(oid, condition) WHERE condition = ''),
    'views', (SELECT coalesce(jsonb_object_agg(oid::regclass, jsonb_build_object('populated', relispopulated)), '{}') FROM pg_class WHERE relkind = 'm'),
    'subscriptions', (SELECT coalesce(jsonb_object_agg(subname, jsonb_build_object('slot', subslotname)), '{}') FROM pg_subscription WHERE subdbid = d.oid)
) FROM pg_database d WHERE datname = current_database()

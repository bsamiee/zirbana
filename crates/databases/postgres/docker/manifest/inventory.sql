select json_agg(json_array(json_object('kind': kind, 'name': name absent on null), holding null on null)) from (
    select 'large-objects', null, json_object('rows': count(*) filter (where number = 0), 'contents': coalesce(sum(hashbyteaextended(part, (oid::bigint << 22) + number)), 0)::text)
    from pg_largeobject_metadata cross join lateral (select lo_open(oid, x'40000'::int) offset 0) opened(descriptor)
    cross join lateral (select lo_lseek64(descriptor, 0, 2) offset 0) measured(bytes) cross join lateral (select bytes + lo_close(descriptor) offset 0) closed(size)
    cross join generate_series(0, greatest(size - 1, 0) >> 20) number cross join lo_get(oid, number << 20, 1 << 20) part
    union all select 'locale', key, value from pg_database cross join json_each(json_object(
        'encoding': pg_encoding_to_char(encoding), 'provider': datlocprovider, 'collation': datcollate, 'ctype': datctype, 'locale': datlocale, 'icu_rules': daticurules
    )) where datname = current_database()
    union all select 'extension', extname, to_json(extversion) from pg_extension
    union all select 'sequence', seqrelid::regclass::text, json_array(case when seqincrement > 0 then last_value else ~last_value end, is_called)
    from pg_sequence cross join pg_get_sequence_data(seqrelid) where last_value is not null and not seqcycle
        and not exists (select from pg_depend where classid = 'pg_class'::regclass and objid = seqrelid and deptype = 'e')
    union all select 'materialized-view', oid::regclass::text, json_object('populated': relispopulated) from pg_class where relkind = 'm'
    union all select 'subscription', subname, json_object('slot': subslotname) from pg_subscription join pg_database d on d.oid = subdbid where datname = current_database()
) objects(kind, name, holding)

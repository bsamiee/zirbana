WITH files AS MATERIALIZED (SELECT * FROM pg_catalog.pg_file_settings),
managed AS (SELECT lower(name) AS key, setting, applied FROM files
    WHERE sourcefile = current_setting('config_file') AND name IS NOT NULL AND setting IS NOT NULL)
SELECT json_build_object(
    'system', (pg_control_system()).system_identifier,
    'declared', coalesce((SELECT json_object_agg(key, setting) FROM managed WHERE key <> :'revision'), '{}'),
    'contexts', (SELECT json_object_agg(lower(name), context) FROM pg_settings),
    'overrides', coalesce((SELECT json_agg(lower(name)) FROM files WHERE sourcefile = current_setting('data_directory') || '/postgresql.auto.conf' AND name IS NOT NULL), '[]'),
    'pending', coalesce((SELECT json_agg(lower(name)) FROM pg_settings WHERE pending_restart), '[]'),
    'loaded', coalesce((SELECT bool_and(setting = current_setting(:'revision', true) AND applied) FROM managed WHERE key = :'revision'), false)
        AND NOT EXISTS (SELECT FROM files WHERE error IS NOT NULL)
)

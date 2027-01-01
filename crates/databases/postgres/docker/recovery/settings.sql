SELECT jsonb_object_agg(name, setting)
FROM pg_settings WHERE name IN ('max_connections', 'max_locks_per_transaction', 'max_prepared_transactions', 'max_wal_senders', 'max_worker_processes', 'shared_preload_libraries')

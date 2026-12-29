SELECT format('ALTER %s RESET ALL', concat_ws(' IN ', 'ROLE ' || quote_ident(pg_get_userbyid(nullif(setrole, 0))), 'DATABASE ' || quote_ident(datname)))
FROM pg_db_role_setting LEFT JOIN pg_database d ON d.oid = setdatabase
WHERE setrole <> 0 OR d.datname = current_database()
\gexec

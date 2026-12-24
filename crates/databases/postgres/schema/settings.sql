WITH settings AS (
    SELECT CASE WHEN s.setrole = 0 THEN format('ALTER DATABASE %I', d.datname)
                WHEN s.setdatabase = 0 THEN format('ALTER ROLE %I', pg_get_userbyid(d.datdba))
                ELSE format('ALTER ROLE %I IN DATABASE %I', pg_get_userbyid(d.datdba), d.datname)
           END AS target,
           s.setrole, s.setdatabase, lower(split_part(value, '=', 1) collate "C") AS name, substring(value FROM strpos(value, '=') + 1) AS value
    FROM pg_database d
    JOIN pg_db_role_setting s ON s.setdatabase IN (0, d.oid) AND s.setrole IN (0, d.datdba)
    CROSS JOIN LATERAL unnest(s.setconfig) AS config(value)
    WHERE d.datname = current_database()
)
SELECT CASE WHEN g.context IN ('backend', 'superuser-backend') THEN format('%s SET %I TO %L;', s.target, s.name, s.value)
            ELSE format('DO %L;', format('BEGIN PERFORM pg_catalog.set_config(%L, %L, true); %s SET %I FROM CURRENT; END;', s.name, s.value, s.target, s.name))
       END
FROM settings s LEFT JOIN pg_settings g ON g.name = s.name
ORDER BY s.name, s.setrole, s.setdatabase

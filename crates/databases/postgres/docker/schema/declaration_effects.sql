CREATE SCHEMA "folder effects";

GRANT USAGE ON SCHEMA "folder effects" TO PUBLIC;

CREATE TABLE "folder effects".effects (
    place bigint GENERATED ALWAYS AS IDENTITY,
    path text NOT NULL DEFAULT current_setting('declaration.file'),
    statement text NOT NULL DEFAULT left(rtrim(regexp_replace(current_query(), '\s+', ' ', 'g'), '; '), 200),
    effect text NOT NULL,
    UNIQUE (path, statement, effect)
);

CREATE FUNCTION "folder effects".write_rows() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$ BEGIN
    INSERT INTO "folder effects".effects (effect) VALUES ('rows') ON CONFLICT DO NOTHING;
    RETURN NULL;
END $$;

CREATE FUNCTION "folder effects".run_command() RETURNS event_trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$ DECLARE changed record; BEGIN
    INSERT INTO "folder effects".effects (effect)
        SELECT 'privileges' FROM pg_event_trigger_ddl_commands() WHERE command_tag IN ('GRANT', 'REVOKE', 'ALTER DEFAULT PRIVILEGES') AND NOT in_extension
        ON CONFLICT DO NOTHING;
    FOR changed IN SELECT objid::regclass AS name, command_tag IN ('CREATE TABLE AS', 'SELECT INTO') AS is_filled FROM pg_event_trigger_ddl_commands()
        WHERE object_type = 'table' AND schema_name <> 'pg_temp' AND NOT in_extension
    LOOP
        EXECUTE format('INSERT INTO "folder effects".effects (effect) SELECT ''rows'' FROM %s WHERE %L LIMIT 1 ON CONFLICT DO NOTHING', changed.name, changed.is_filled);
        EXECUTE format('CREATE OR REPLACE TRIGGER "folder effects" BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON %s FOR EACH STATEMENT EXECUTE FUNCTION "folder effects".write_rows()', changed.name);
    END LOOP;
END $$;

CREATE EVENT TRIGGER "folder effects" ON ddl_command_end EXECUTE FUNCTION "folder effects".run_command();

CREATE FUNCTION "folder effects".end_file() RETURNS void LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog BEGIN ATOMIC
    INSERT INTO "folder effects".effects (statement, effect)
        SELECT format('SELECT setval(%L, %s%s)', c.oid::regclass, p.last_value, CASE WHEN NOT p.is_called THEN ', false' END), 'rows'
            FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid CROSS JOIN LATERAL pg_get_sequence_data(s.seqrelid) p
            WHERE c.relowner = (SELECT oid FROM pg_roles WHERE rolname = session_user) AND (p.is_called OR p.last_value <> s.seqstart) AND NOT EXISTS (SELECT FROM "folder effects".effects WHERE effect = 'rows')
        UNION ALL SELECT format('GRANT ON DATABASE %I', datname), 'privileges' FROM pg_database WHERE age(xmin) < (SELECT age(xmin) FROM pg_namespace WHERE nspname = 'folder effects')
        UNION ALL SELECT format('ALTER %s SET', concat_ws(' IN ', 'ROLE ' || nullif(setrole, 0)::regrole, 'DATABASE ' || quote_ident(datname))), 'settings'
            FROM pg_db_role_setting held LEFT JOIN pg_database d ON d.oid = setdatabase WHERE age(held.xmin) < (SELECT age(xmin) FROM pg_namespace WHERE nspname = 'folder effects')
        EXCEPT SELECT statement, effect FROM "folder effects".effects;
END;

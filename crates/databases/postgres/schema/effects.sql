CREATE SCHEMA "folder effects";

CREATE TABLE "folder effects".effects (
    place bigint GENERATED ALWAYS AS IDENTITY,
    path text DEFAULT current_setting('declaration.file', true),
    statement text DEFAULT rtrim(split_part(current_query(), E'\n', 1), '; '),
    effect text NOT NULL
);

CREATE FUNCTION "folder effects".write_rows() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$ BEGIN
    INSERT INTO "folder effects".effects (effect) VALUES ('rows');
    RETURN NULL;
END $$;

CREATE FUNCTION "folder effects".run_command() RETURNS event_trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$ DECLARE made regclass; BEGIN
    INSERT INTO "folder effects".effects (effect)
        SELECT 'privileges' FROM pg_event_trigger_ddl_commands() WHERE command_tag IN ('GRANT', 'REVOKE', 'ALTER DEFAULT PRIVILEGES') LIMIT 1;
    FOR made IN SELECT objid FROM pg_event_trigger_ddl_commands()
        WHERE command_tag IN ('CREATE TABLE', 'CREATE TABLE AS', 'SELECT INTO') AND object_type = 'table' AND schema_name <> 'pg_temp'
    LOOP
        EXECUTE format('INSERT INTO "folder effects".effects (effect) SELECT ''rows'' FROM %s LIMIT 1', made);
        EXECUTE format('CREATE OR REPLACE TRIGGER write_rows BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON %s FOR EACH STATEMENT EXECUTE FUNCTION "folder effects".write_rows()', made);
    END LOOP;
END $$;

CREATE EVENT TRIGGER run_command ON ddl_command_end EXECUTE FUNCTION "folder effects".run_command();

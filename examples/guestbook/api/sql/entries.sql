-- --- [TYPES] ---------------------------------------------------------------------------

CREATE TABLE public.entries (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    message text NOT NULL
);

CREATE INDEX entries_message ON public.entries USING gin (message gin_trgm_ops);

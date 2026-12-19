-- --- [MODELS] --------------------------------------------------------------------------

CREATE TABLE public.entries (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    message text NOT NULL
);

-- --- [OPERATIONS] ----------------------------------------------------------------------

CREATE INDEX entries_message ON public.entries USING gin (message gin_trgm_ops);

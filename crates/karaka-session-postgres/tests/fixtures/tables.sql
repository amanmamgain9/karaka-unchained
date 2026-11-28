-- Play This Life's session tables, from its declarative schema
-- (supabase/schemas/public/tables/karaka_sessions.sql and
-- karaka_events.sql), with the schema, prefix and runtime role made
-- placeholders so each test has its own. Supabase's own roles (postgres,
-- service_role, anon, authenticated) aren't in a plain Postgres, so their
-- grants are left out; PUBLIC's is still revoked.
CREATE TABLE {schema}.{prefix}_sessions (
  id text PRIMARY KEY,
  header json NOT NULL,
  inherited_event_count bigint NOT NULL DEFAULT 0 CHECK (inherited_event_count >= 0 AND inherited_event_count <= 9007199254740991),
  incarnation uuid NOT NULL DEFAULT gen_random_uuid(),
  next_seq bigint NOT NULL DEFAULT 0 CHECK (next_seq >= 0 AND next_seq <= 9007199254740991),
  revision bigint NOT NULL DEFAULT 0 CHECK (revision >= 0),
  CONSTRAINT {prefix}_sessions_header_check CHECK (json_typeof(header) = 'object' AND header->>'id' IS NOT NULL AND header->>'id' = id)
);

ALTER TABLE {schema}.{prefix}_sessions ENABLE ROW LEVEL SECURITY;
CREATE POLICY {prefix}_sessions_runtime ON {schema}.{prefix}_sessions
  USING (current_user = '{role}') WITH CHECK (current_user = '{role}');
REVOKE ALL ON TABLE {schema}.{prefix}_sessions FROM PUBLIC;

CREATE TABLE {schema}.{prefix}_events (
  session_id text NOT NULL REFERENCES {schema}.{prefix}_sessions(id),
  seq bigint NOT NULL CHECK (seq >= 0 AND seq <= 9007199254740991),
  event json NOT NULL CHECK (json_typeof(event) = 'object'),
  PRIMARY KEY (session_id, seq)
);

ALTER TABLE {schema}.{prefix}_events ENABLE ROW LEVEL SECURITY;
CREATE POLICY {prefix}_events_runtime ON {schema}.{prefix}_events
  USING (current_user = '{role}') WITH CHECK (current_user = '{role}');
REVOKE ALL ON TABLE {schema}.{prefix}_events FROM PUBLIC;

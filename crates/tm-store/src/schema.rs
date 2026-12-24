//! Table definitions. The log tables are permanent; the projection tables are
//! dropped and rebuilt from the log whenever `PROJECTION_VERSION` changes.

/// Stamped into `PRAGMA user_version`; a store with a different value is
/// rebuilt on open.
pub(crate) const PROJECTION_VERSION: i64 = 34;

/// Format of the log tables; a binary refuses a store with a higher one.
/// Until tm v1 is released the log changes in place (ADR 0010).
pub(crate) const STORE_FORMAT: i64 = 1;

pub(crate) const LOG: &str = "
CREATE TABLE IF NOT EXISTS meta (
  k TEXT PRIMARY KEY,
  v ANY
) STRICT;

CREATE TABLE IF NOT EXISTS ops (
  seq INTEGER PRIMARY KEY,
  op_id BLOB NOT NULL UNIQUE,
  op_hash BLOB NOT NULL,
  v INTEGER NOT NULL,
  kind TEXT NOT NULL,
  replica_id BLOB NOT NULL,
  actor TEXT NOT NULL,
  on_behalf_of TEXT,
  source TEXT,
  project TEXT NOT NULL,
  issue_id BLOB NOT NULL,
  field TEXT,
  elem TEXT,
  hlc INTEGER NOT NULL,
  base_seq INTEGER NOT NULL,
  utc_ms INTEGER NOT NULL,
  offset_min INTEGER NOT NULL,
  payload TEXT NOT NULL,
  server_seq INTEGER,
  server_received_ms INTEGER,
  assigned_key TEXT,
  session TEXT
) STRICT;

CREATE INDEX IF NOT EXISTS ops_target ON ops (issue_id, field, elem);

-- With the time, so listing recent sessions reads only the index.
CREATE INDEX IF NOT EXISTS ops_by_session_time ON ops (session, utc_ms)
  WHERE session IS NOT NULL;

-- A re-import finds what it wrote before by source (ADR 0013).
CREATE INDEX IF NOT EXISTS ops_by_source ON ops (source) WHERE source IS NOT NULL;

-- An id at an import's source names what it brought (ADR 0013): an Issue by
-- its create's source after `system:`, a comment by its source after the
-- last `#` (rtrim strips back to it).
CREATE INDEX IF NOT EXISTS ops_by_import_id ON ops (lower(substr(source, instr(source, ':') + 1)))
  WHERE kind = 'create' AND source IS NOT NULL;
CREATE INDEX IF NOT EXISTS ops_by_comment_import_id
  ON ops (lower(substr(source, length(rtrim(source, replace(source, '#', ''))) + 1)))
  WHERE kind = 'comment' AND source IS NOT NULL;

-- Server order is per Project (one chain per Project, ADR 0006).
CREATE UNIQUE INDEX IF NOT EXISTS ops_server_position ON ops (project, server_seq);

-- A write reads its own Replica's latest clock value with one seek.
CREATE INDEX IF NOT EXISTS ops_by_replica ON ops (replica_id, hlc);

-- Stored operations are immutable; only the columns the server fills in later
-- may change.
CREATE TRIGGER IF NOT EXISTS ops_immutable
BEFORE UPDATE OF op_id, op_hash, v, kind, replica_id, actor, on_behalf_of, source, project, issue_id,
                 field, elem, hlc, base_seq, utc_ms, offset_min, payload, session ON ops
BEGIN
  SELECT RAISE(ABORT, 'stored operations are immutable');
END;

-- `seq` aliases the rowid, which `UPDATE OF seq` misses when written as
-- `rowid`, `oid` or `_rowid_`.
CREATE TRIGGER IF NOT EXISTS ops_position_frozen
BEFORE UPDATE ON ops WHEN NEW.seq IS NOT OLD.seq
BEGIN
  SELECT RAISE(ABORT, 'stored operations are immutable');
END;

CREATE TRIGGER IF NOT EXISTS ops_append_only
BEFORE DELETE ON ops
BEGIN
  SELECT RAISE(ABORT, 'the operation log is append-only');
END;

-- Server order, receipt time and an assigned Key are filled in once, later
-- than the operation itself; rewriting one would renumber or reorder history.
CREATE TRIGGER IF NOT EXISTS ops_effects_set_once
BEFORE UPDATE OF server_seq, server_received_ms, assigned_key ON ops
WHEN (OLD.server_seq IS NOT NULL AND NEW.server_seq IS NOT OLD.server_seq)
  OR (OLD.server_received_ms IS NOT NULL
      AND NEW.server_received_ms IS NOT OLD.server_received_ms)
  OR (OLD.assigned_key IS NOT NULL AND NEW.assigned_key IS NOT OLD.assigned_key)
BEGIN
  SELECT RAISE(ABORT, 'server effects are set once');
END;

-- Only a create is given a Key; one on any other kind would never be read.
CREATE TRIGGER IF NOT EXISTS ops_key_on_create_insert
BEFORE INSERT ON ops
WHEN NEW.assigned_key IS NOT NULL AND NEW.kind <> 'create'
BEGIN
  SELECT RAISE(ABORT, 'only a create operation is given a Key');
END;

CREATE TRIGGER IF NOT EXISTS ops_key_on_create_update
BEFORE UPDATE OF assigned_key ON ops
WHEN NEW.assigned_key IS NOT NULL AND NEW.kind <> 'create'
BEGIN
  SELECT RAISE(ABORT, 'only a create operation is given a Key');
END;

-- Which write each local operation came from, for undo. Kept by this Replica
-- only: not hashed, synced or replayed, and a rebuild leaves it in place.
CREATE TABLE IF NOT EXISTS op_batches (
  op_id BLOB PRIMARY KEY,
  batch BLOB NOT NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS op_batches_by_batch ON op_batches (batch);

-- Which batch each undo reverted, so a bare undo steps back (ADR 0012). Local
-- as op_batches is.
CREATE TABLE IF NOT EXISTS undo_batches (
  batch BLOB PRIMARY KEY,
  undid BLOB NOT NULL
) STRICT, WITHOUT ROWID;

-- Where each session last wrote from here. Local and never exported: a path
-- holds only on the machine that wrote it.
CREATE TABLE IF NOT EXISTS session_dirs (
  session TEXT PRIMARY KEY,
  dir TEXT NOT NULL,
  written_ms INTEGER NOT NULL,
  -- The harness whose variable named the session, which resumes it; a
  -- sub-agent writes under its own name in its parent's session.
  harness TEXT
) STRICT, WITHOUT ROWID;
";

/// Fills the full-text indexes from the replayed projection, then keeps them
/// current. Run after replay: an Issue is created untitled and titled by a
/// later operation, so indexing during replay would rewrite every entry once.
pub(crate) const TEXT_INDEX: &str = "
INSERT INTO issue_text (issue_id, title, description)
  SELECT id, title, description FROM issues;
INSERT INTO issue_text_rows SELECT issue_id, rowid FROM issue_text;
INSERT INTO comment_text (op_id, body) SELECT op_id, body FROM comments;
INSERT INTO comment_text_rows SELECT op_id, rowid FROM comment_text;
INSERT INTO field_text (issue_id, field, txt)
  SELECT issue_id, field, txt FROM field_values WHERE txt IS NOT NULL;
INSERT INTO field_text_rows SELECT issue_id, field, rowid FROM field_text;
INSERT INTO field_text (field_text) VALUES ('optimize');
INSERT INTO issue_text (issue_text) VALUES ('optimize');
INSERT INTO comment_text (comment_text) VALUES ('optimize');

CREATE TRIGGER issue_text_insert AFTER INSERT ON issues BEGIN
  INSERT INTO issue_text (issue_id, title, description)
    VALUES (new.id, new.title, new.description);
  INSERT INTO issue_text_rows VALUES (new.id, last_insert_rowid());
END;

CREATE TRIGGER issue_text_update AFTER UPDATE OF title, description ON issues BEGIN
  UPDATE issue_text SET title = new.title, description = new.description
    WHERE rowid = (SELECT row FROM issue_text_rows WHERE issue_id = old.id);
END;

CREATE TRIGGER comment_text_insert AFTER INSERT ON comments BEGIN
  INSERT INTO comment_text (op_id, body) VALUES (new.op_id, new.body);
  INSERT INTO comment_text_rows VALUES (new.op_id, last_insert_rowid());
END;

CREATE TRIGGER comment_text_update AFTER UPDATE OF body ON comments BEGIN
  UPDATE comment_text SET body = new.body
    WHERE rowid = (SELECT row FROM comment_text_rows WHERE op_id = old.op_id);
END;

-- field_values is written by INSERT OR REPLACE, whose removal fires the
-- delete trigger since recursive_triggers is on.
CREATE TRIGGER field_text_insert AFTER INSERT ON field_values
WHEN new.txt IS NOT NULL BEGIN
  INSERT INTO field_text (issue_id, field, txt) VALUES (new.issue_id, new.field, new.txt);
  INSERT INTO field_text_rows VALUES (new.issue_id, new.field, last_insert_rowid());
END;

CREATE TRIGGER field_text_delete AFTER DELETE ON field_values BEGIN
  DELETE FROM field_text WHERE rowid = (
    SELECT row FROM field_text_rows WHERE issue_id = old.issue_id AND field = old.field
  );
  DELETE FROM field_text_rows WHERE issue_id = old.issue_id AND field = old.field;
END;
";

pub(crate) const DROP_PROJECTIONS: &str = "
DROP TABLE IF EXISTS comment_text_rows;
DROP TABLE IF EXISTS comment_text;
DROP TABLE IF EXISTS field_text_rows;
DROP TABLE IF EXISTS field_text;
DROP TABLE IF EXISTS issue_text_rows;
DROP TABLE IF EXISTS issue_text;
DROP TABLE IF EXISTS notification_reads;
DROP TABLE IF EXISTS notifications;
DROP TABLE IF EXISTS people;
DROP TABLE IF EXISTS review_marks;
DROP TABLE IF EXISTS finding_versions;
DROP TABLE IF EXISTS findings;
DROP TABLE IF EXISTS memory_versions;
DROP TABLE IF EXISTS memories;
DROP TABLE IF EXISTS shortlist_actors;
DROP TABLE IF EXISTS shortlist_versions;
DROP TABLE IF EXISTS shortlists;
DROP TABLE IF EXISTS gates;
DROP TABLE IF EXISTS checks;
DROP TABLE IF EXISTS comments;
DROP TABLE IF EXISTS links;
DROP TABLE IF EXISTS set_members;
DROP TABLE IF EXISTS field_values;
DROP TABLE IF EXISTS unapplied;
DROP TABLE IF EXISTS field_versions;
DROP TABLE IF EXISTS claims;
DROP TABLE IF EXISTS keys;
DROP TABLE IF EXISTS key_numbers;
DROP TABLE IF EXISTS issues;
DROP TABLE IF EXISTS project_keys;
DROP TABLE IF EXISTS projects;
";

/// Built-in fields are columns on `issues`; Scheme fields are rows in
/// `field_values`. Nothing here depends on the Scheme: Status categories and
/// labels are looked up when reading.
pub(crate) const PROJECTIONS: &str = "
CREATE TABLE issues (
  id BLOB PRIMARY KEY,
  project TEXT NOT NULL,
  created_hlc INTEGER NOT NULL,
  type TEXT,
  title TEXT,
  description TEXT,
  status TEXT,
  priority INTEGER NOT NULL DEFAULT 0,
  assignee TEXT,
  reporter TEXT NOT NULL,
  parent_id BLOB,
  archived INTEGER NOT NULL DEFAULT 0,
  created_ms INTEGER NOT NULL,
  updated_ms INTEGER NOT NULL,
  shortlist BLOB,
  shortlist_rank TEXT,
  snooze TEXT,
  -- When a snooze until a time ends.
  snooze_ms INTEGER,
  -- The operation that set the snooze and the latest one on the Issue, by HLC:
  -- wall clocks can run backwards between two writes.
  snooze_hlc INTEGER,
  active_hlc INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX issues_by_status ON issues (type, status);
CREATE INDEX issues_by_priority ON issues (priority);
-- A list's members in order, ties broken by id (ADR 0016).
CREATE INDEX issues_by_shortlist ON issues (shortlist, shortlist_rank, id)
  WHERE shortlist IS NOT NULL;

-- `issue_id` is NOT NULL here and in `set_members` because filters compile
-- negation to `NOT IN`, which matches nothing once the subquery yields a NULL.
CREATE TABLE field_values (
  issue_id BLOB NOT NULL REFERENCES issues (id),
  field TEXT NOT NULL,
  txt TEXT,
  num REAL,
  PRIMARY KEY (issue_id, field)
) STRICT, WITHOUT ROWID;

-- Logged operations replay could not apply in full, such as a value another
-- Replica wrote that does not fit or a create whose Key collided; ADR 0006 has
-- every pulled operation stay in the log, so they are recorded here instead of
-- stopping the rebuild.
CREATE TABLE unapplied (
  seq INTEGER PRIMARY KEY,
  op_id BLOB NOT NULL,
  reason TEXT NOT NULL
) STRICT;

CREATE INDEX field_values_by_txt ON field_values (field, txt, issue_id);
CREATE INDEX field_values_by_num ON field_values (field, num, issue_id);

-- The operation that currently wins each field or set element; `elem` is ''
-- for single-value fields.
CREATE TABLE field_versions (
  issue_id BLOB NOT NULL REFERENCES issues (id),
  field TEXT NOT NULL,
  elem TEXT NOT NULL,
  present INTEGER NOT NULL,
  op_id BLOB NOT NULL,
  hlc INTEGER NOT NULL,
  replica_id BLOB NOT NULL,
  base_seq INTEGER NOT NULL,
  server_seq INTEGER,
  server_received_ms INTEGER,
  PRIMARY KEY (issue_id, field, elem)
) STRICT, WITHOUT ROWID;

CREATE TABLE set_members (
  issue_id BLOB NOT NULL REFERENCES issues (id),
  field TEXT NOT NULL,
  elem TEXT NOT NULL,
  display TEXT,
  PRIMARY KEY (issue_id, field, elem)
) STRICT, WITHOUT ROWID;

CREATE INDEX set_members_by_elem ON set_members (field, elem);

-- Present Links in canonical form (ADR 0009); removals live in
-- `field_versions` under the source's `links` field. No foreign keys: a
-- target in another Project's chain can replay after the Link.
CREATE TABLE links (
  type TEXT NOT NULL,
  src BLOB NOT NULL,
  dst BLOB NOT NULL,
  PRIMARY KEY (type, src, dst)
) STRICT, WITHOUT ROWID;

CREATE INDEX links_by_dst ON links (dst, type, src);
CREATE INDEX links_by_src ON links (src, type, dst);

CREATE TABLE comments (
  op_id BLOB PRIMARY KEY,
  issue_id BLOB NOT NULL REFERENCES issues (id),
  actor TEXT NOT NULL,
  body TEXT NOT NULL,
  hlc INTEGER NOT NULL,
  utc_ms INTEGER NOT NULL,
  offset_min INTEGER NOT NULL,
  retracted INTEGER NOT NULL DEFAULT 0,
  -- read::CommentRole's name for what tm ask, answer and withdraw write.
  role TEXT,
  -- A question's offered replies, as a JSON array.
  options TEXT,
  -- When the edit that gave it its text was written; null if never edited.
  edited_ms INTEGER
) STRICT;

CREATE INDEX comments_by_issue ON comments (issue_id, hlc);

-- Its tick and removal are decided under `field_versions`, as a comment's
-- retraction is, so one replayed before its Check is taken on arrival.
CREATE TABLE checks (
  op_id BLOB PRIMARY KEY,
  issue_id BLOB NOT NULL REFERENCES issues (id),
  text TEXT NOT NULL,
  hlc INTEGER NOT NULL,
  done INTEGER NOT NULL DEFAULT 0,
  removed INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX checks_by_issue ON checks (issue_id, hlc);

-- A Gate's lift is decided under `field_versions`, as a Check's removal is.
-- A timer holds while `until_ms` is ahead of the reader's clock; a human
-- Gate, with `until_ms` null, until lifted (ADR 0023).
CREATE TABLE gates (
  op_id BLOB PRIMARY KEY,
  issue_id BLOB NOT NULL REFERENCES issues (id),
  type TEXT NOT NULL,
  until_ms INTEGER,
  of TEXT,
  hlc INTEGER NOT NULL,
  lifted INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX gates_by_issue ON gates (issue_id);

-- Full-text indexes holding their own copy of the text, keyed by id, since
-- a VACUUM may renumber the rowids of issues and comments.
CREATE VIRTUAL TABLE issue_text USING fts5 (
  issue_id UNINDEXED, title, description,
  tokenize = 'porter unicode61 remove_diacritics 2'
);

-- An edit finds its issue_text row here rather than by scanning the
-- unindexed issue_id; FTS5 rowids survive a VACUUM.
CREATE TABLE issue_text_rows (
  issue_id BLOB PRIMARY KEY,
  row INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Every text value in field_values, whatever its type, so the index needs
-- no Scheme (ADR 0007).
CREATE VIRTUAL TABLE field_text USING fts5 (
  issue_id UNINDEXED, field UNINDEXED, txt,
  tokenize = 'porter unicode61 remove_diacritics 2'
);

CREATE TABLE field_text_rows (
  issue_id BLOB NOT NULL,
  field TEXT NOT NULL,
  row INTEGER NOT NULL,
  PRIMARY KEY (issue_id, field)
) STRICT, WITHOUT ROWID;

CREATE VIRTUAL TABLE comment_text USING fts5 (
  op_id UNINDEXED, body,
  tokenize = 'porter unicode61 remove_diacritics 2'
);

CREATE TABLE comment_text_rows (
  op_id BLOB PRIMARY KEY,
  row INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Keys outlive purged Issues, so they carry no foreign key.
CREATE TABLE keys (
  key TEXT PRIMARY KEY,
  issue_id BLOB NOT NULL,
  project TEXT NOT NULL,
  number INTEGER,
  provisional INTEGER NOT NULL
) STRICT;

CREATE INDEX keys_by_issue ON keys (issue_id);
CREATE UNIQUE INDEX keys_by_number ON keys (project, number);

-- The highest Key number each Project has given, counting creates that did
-- not apply, and the create that gave it.
CREATE TABLE key_numbers (
  project TEXT PRIMARY KEY,
  highest INTEGER NOT NULL,
  op_id BLOB NOT NULL
) STRICT;

CREATE TABLE projects (
  id TEXT PRIMARY KEY,
  key TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  created_ms INTEGER NOT NULL
) STRICT;

-- Every key a Project has held. A retired key keeps resolving to its Project
-- and is never given to another.
CREATE TABLE project_keys (
  key TEXT PRIMARY KEY,
  project TEXT NOT NULL REFERENCES projects (id)
) STRICT;

CREATE TABLE claims (
  issue_id BLOB PRIMARY KEY,
  agent TEXT NOT NULL,
  on_behalf_of TEXT NOT NULL,
  op_id BLOB NOT NULL,
  expires_ms INTEGER,
  ttl_ms INTEGER,
  session TEXT,
  handed INTEGER NOT NULL DEFAULT 0,
  branch TEXT,
  paths TEXT,
  -- Taken by replacing its own session's live Claim, which undo refuses.
  retook INTEGER NOT NULL DEFAULT 0
) STRICT;

-- Short-lists (ADR 0016). A name is not unique here: two Replicas may each
-- choose one, which a write refuses but a merge can bring.
CREATE TABLE shortlists (
  id BLOB PRIMARY KEY,
  project TEXT NOT NULL,
  created_hlc INTEGER NOT NULL,
  name TEXT,
  size INTEGER NOT NULL DEFAULT 10,
  deleted INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX shortlists_by_name ON shortlists (project, name COLLATE NOCASE);

-- Memories (ADR 0017). A key is not unique here, as a Short-list's name is
-- not; `written_*` name the body's winning write, which tm prime shows.
CREATE TABLE memories (
  id BLOB PRIMARY KEY,
  project TEXT NOT NULL,
  created_hlc INTEGER NOT NULL,
  key TEXT,
  body TEXT,
  forgotten INTEGER NOT NULL DEFAULT 0,
  written_by TEXT,
  written_for TEXT,
  written_ms INTEGER
) STRICT;

CREATE INDEX memories_by_key ON memories (project, key);

-- Findings (ADR 0024). `content` and `state` are JSON; `issue_id` repeats the
-- content's Issue for the index, unreferenced as the Issue may replay later.
CREATE TABLE findings (
  id BLOB PRIMARY KEY,
  project TEXT NOT NULL,
  created_hlc INTEGER NOT NULL,
  issue_id BLOB,
  content TEXT NOT NULL DEFAULT '',
  state TEXT NOT NULL DEFAULT '',
  removed INTEGER NOT NULL DEFAULT 0,
  added_by TEXT NOT NULL DEFAULT '',
  added_for TEXT,
  added_ms INTEGER NOT NULL DEFAULT 0,
  settled_by TEXT,
  settled_for TEXT,
  settled_ms INTEGER
) STRICT;

CREATE INDEX findings_by_project ON findings (project, created_hlc);
CREATE INDEX findings_by_issue ON findings (issue_id, created_hlc);
-- `state` names the Issue a deferred Finding is carried by.
CREATE INDEX findings_by_state ON findings (state, created_hlc);

-- Reviews whose Findings were imported (ADR 0024), the latest mark by clock
-- winning, as for `people`.
CREATE TABLE review_marks (
  id BLOB PRIMARY KEY,
  imported INTEGER NOT NULL,
  hlc INTEGER NOT NULL,
  replica_id BLOB NOT NULL,
  op_id BLOB NOT NULL
) STRICT;

-- As `field_versions`, for a Finding's state and tombstone.
CREATE TABLE finding_versions (
  finding_id BLOB NOT NULL REFERENCES findings (id),
  field TEXT NOT NULL,
  elem TEXT NOT NULL,
  present INTEGER NOT NULL,
  op_id BLOB NOT NULL,
  hlc INTEGER NOT NULL,
  replica_id BLOB NOT NULL,
  base_seq INTEGER NOT NULL,
  server_seq INTEGER,
  server_received_ms INTEGER,
  PRIMARY KEY (finding_id, field, elem)
) STRICT, WITHOUT ROWID;

-- People's names (ADR 0019), one per email across the Workspace's Projects.
-- The latest write by clock wins: Projects keep separate server positions.
CREATE TABLE people (
  id BLOB PRIMARY KEY,
  email TEXT NOT NULL,
  name TEXT NOT NULL,
  hlc INTEGER NOT NULL,
  replica_id BLOB NOT NULL,
  op_id BLOB NOT NULL
) STRICT;

-- Notifications (ADR 0019), derived from the operation `op_id` that
-- mentions `recipient`, a mention token. `comment` is the comment the text
-- belongs to, if any, whose retraction hides it.
CREATE TABLE notifications (
  id BLOB PRIMARY KEY,
  recipient TEXT NOT NULL,
  op_id BLOB NOT NULL,
  issue_id BLOB NOT NULL,
  comment BLOB,
  kind TEXT NOT NULL,
  text TEXT NOT NULL,
  actor TEXT NOT NULL,
  on_behalf_of TEXT,
  hlc INTEGER NOT NULL,
  utc_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX notifications_by_recipient ON notifications (recipient, hlc);

-- Read marks, apart from the Notifications they mark so either may replay
-- first; the latest by clock wins, as for `people`.
CREATE TABLE notification_reads (
  id BLOB PRIMARY KEY,
  read INTEGER NOT NULL,
  hlc INTEGER NOT NULL,
  replica_id BLOB NOT NULL,
  op_id BLOB NOT NULL
) STRICT;

-- As `field_versions`, for memory fields.
CREATE TABLE memory_versions (
  memory_id BLOB NOT NULL REFERENCES memories (id),
  field TEXT NOT NULL,
  elem TEXT NOT NULL,
  present INTEGER NOT NULL,
  op_id BLOB NOT NULL,
  hlc INTEGER NOT NULL,
  replica_id BLOB NOT NULL,
  base_seq INTEGER NOT NULL,
  server_seq INTEGER,
  server_received_ms INTEGER,
  PRIMARY KEY (memory_id, field, elem)
) STRICT, WITHOUT ROWID;

-- As `field_versions`, for Short-list fields and Actors.
CREATE TABLE shortlist_versions (
  shortlist_id BLOB NOT NULL REFERENCES shortlists (id),
  field TEXT NOT NULL,
  elem TEXT NOT NULL,
  present INTEGER NOT NULL,
  op_id BLOB NOT NULL,
  hlc INTEGER NOT NULL,
  replica_id BLOB NOT NULL,
  base_seq INTEGER NOT NULL,
  server_seq INTEGER,
  server_received_ms INTEGER,
  PRIMARY KEY (shortlist_id, field, elem)
) STRICT, WITHOUT ROWID;

CREATE TABLE shortlist_actors (
  shortlist_id BLOB NOT NULL REFERENCES shortlists (id),
  actor TEXT NOT NULL,
  PRIMARY KEY (shortlist_id, actor)
) STRICT, WITHOUT ROWID;

CREATE INDEX shortlist_actors_by_actor ON shortlist_actors (actor, shortlist_id);
";

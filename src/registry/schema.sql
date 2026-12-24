CREATE TABLE account(
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  contact TEXT NOT NULL DEFAULT '',
  about TEXT NOT NULL DEFAULT '',
  -- a domain or Git account someone here checked, never what the owner typed
  proof TEXT NOT NULL DEFAULT '',
  admin INTEGER NOT NULL DEFAULT 0,
  suspended TEXT,
  created INTEGER NOT NULL
) STRICT;

-- only hashes are kept, of random keys too long to guess
CREATE TABLE credential(
  hash TEXT PRIMARY KEY,
  account INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('key', 'token', 'session')),
  label TEXT NOT NULL,
  can TEXT NOT NULL CHECK(can IN ('read', 'publish', 'manage')),
  only_package TEXT,
  created INTEGER NOT NULL,
  expires INTEGER,
  used INTEGER
) STRICT;
CREATE INDEX credential_account ON credential(account);

-- one CI identity token works once
CREATE TABLE spent(hash TEXT PRIMARY KEY, until INTEGER NOT NULL) STRICT;

CREATE TABLE login(
  code TEXT PRIMARY KEY,
  created INTEGER NOT NULL,
  -- the machine that asked, so a person can recognise it
  machine TEXT NOT NULL,
  account INTEGER REFERENCES account(id) ON DELETE CASCADE
) STRICT;

CREATE TABLE scope(
  name TEXT PRIMARY KEY COLLATE NOCASE,
  created INTEGER NOT NULL
) STRICT;

CREATE TABLE member(
  scope TEXT NOT NULL COLLATE NOCASE REFERENCES scope(name) ON DELETE CASCADE,
  account INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
  role TEXT NOT NULL CHECK(role IN ('owner', 'publisher', 'reader')),
  PRIMARY KEY(scope, account)
) STRICT;

-- a CI job that may publish with no saved token
CREATE TABLE trusted(
  package TEXT NOT NULL COLLATE NOCASE REFERENCES package(name) ON DELETE CASCADE,
  issuer TEXT NOT NULL,
  -- `owner/repo` and the workflow file, as the issuer names them
  repository TEXT NOT NULL,
  workflow TEXT NOT NULL,
  account INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
  PRIMARY KEY(package, issuer, repository, workflow)
) STRICT;

CREATE TABLE package(
  name TEXT PRIMARY KEY COLLATE NOCASE,
  scope TEXT NOT NULL COLLATE NOCASE REFERENCES scope(name),
  private INTEGER NOT NULL,
  created INTEGER NOT NULL
) STRICT;

CREATE TABLE version(
  package TEXT NOT NULL COLLATE NOCASE REFERENCES package(name),
  version TEXT NOT NULL,
  manifest TEXT NOT NULL,
  digest TEXT NOT NULL,
  -- only for clients from before 2017, nothing here trusts it
  sha1 TEXT NOT NULL,
  size INTEGER NOT NULL,
  signature TEXT NOT NULL,
  published INTEGER NOT NULL,
  publisher TEXT NOT NULL,
  how TEXT NOT NULL,
  changes TEXT NOT NULL,
  state TEXT NOT NULL CHECK(state IN ('normal', 'held', 'withdrawn', 'discouraged', 'quarantined')),
  reason TEXT NOT NULL DEFAULT '',
  state_at INTEGER,
  PRIMARY KEY(package, version)
) STRICT;
CREATE INDEX version_digest ON version(digest);

CREATE TABLE tag(
  package TEXT NOT NULL COLLATE NOCASE REFERENCES package(name),
  tag TEXT NOT NULL,
  version TEXT NOT NULL,
  PRIMARY KEY(package, tag),
  FOREIGN KEY(package, version) REFERENCES version(package, version)
) STRICT;

CREATE TABLE download(
  package TEXT NOT NULL,
  version TEXT NOT NULL,
  day TEXT NOT NULL,
  count INTEGER NOT NULL,
  PRIMARY KEY(package, version, day)
) STRICT, WITHOUT ROWID;

-- what the shared cache holds from npm
CREATE TABLE upstream(
  name TEXT PRIMARY KEY,
  tag TEXT,
  checked INTEGER NOT NULL,
  stale INTEGER NOT NULL DEFAULT 0,
  gone INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE upstream_file(
  path TEXT PRIMARY KEY,
  package TEXT NOT NULL,
  version TEXT NOT NULL,
  digest TEXT NOT NULL,
  size INTEGER NOT NULL,
  stored INTEGER NOT NULL
) STRICT;

CREATE TABLE blocked(
  package TEXT NOT NULL,
  version TEXT NOT NULL,
  reason TEXT NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY(package, version)
) STRICT;

CREATE TABLE setting(name TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;

-- everything that changed, in order, for mirrors and for the record
CREATE TABLE event(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at INTEGER NOT NULL,
  kind TEXT NOT NULL,
  package TEXT NOT NULL,
  version TEXT NOT NULL,
  who TEXT NOT NULL,
  private INTEGER NOT NULL,
  detail TEXT NOT NULL
) STRICT;
CREATE INDEX event_package ON event(package);

CREATE TABLE report(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  -- lets whoever reported it, or the author, come back without an account
  code TEXT NOT NULL UNIQUE,
  about INTEGER REFERENCES report(id),
  package TEXT NOT NULL,
  version TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('malware', 'name', 'content', 'security', 'appeal', 'other')),
  body TEXT NOT NULL,
  contact TEXT NOT NULL,
  created INTEGER NOT NULL,
  answer TEXT,
  outcome TEXT,
  answered INTEGER,
  answered_by TEXT
) STRICT;

CREATE TABLE audit(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  package TEXT NOT NULL,
  version TEXT NOT NULL,
  digest TEXT NOT NULL,
  checked_by TEXT NOT NULL,
  what TEXT NOT NULL,
  result TEXT NOT NULL CHECK(result IN ('clear', 'concerns', 'bad')),
  summary TEXT NOT NULL,
  at INTEGER NOT NULL,
  statement TEXT NOT NULL,
  signature TEXT NOT NULL,
  keyid TEXT NOT NULL
) STRICT;
CREATE INDEX audit_package ON audit(package, version);

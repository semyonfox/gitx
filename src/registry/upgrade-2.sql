-- somebody here agreed to a scope that npm has too
ALTER TABLE scope ADD COLUMN npm_ok INTEGER NOT NULL DEFAULT 0;
-- somebody here agreed to a name that looks like another
ALTER TABLE package ADD COLUMN name_ok INTEGER NOT NULL DEFAULT 0;
UPDATE package SET name_ok = 1 WHERE EXISTS(
  SELECT 1 FROM event AS held JOIN event AS freed
    ON freed.package = held.package AND freed.version = held.version AND freed.id > held.id
  WHERE held.package = package.name AND held.kind = 'held'
    AND held.detail LIKE 'its name is close to %' AND freed.kind = 'normal'
);
UPDATE event SET private = 1 WHERE kind = 'held';

-- every release a tag was ever given to. The last one people can get counts,
-- so a release that is held or taken back gets its tags again when it returns
CREATE TABLE tagged(
  package TEXT NOT NULL COLLATE NOCASE REFERENCES package(name),
  tag TEXT NOT NULL,
  version TEXT NOT NULL,
  asked INTEGER NOT NULL,
  PRIMARY KEY(package, tag, version),
  FOREIGN KEY(package, version) REFERENCES version(package, version)
) STRICT;
INSERT INTO tagged SELECT package, tag, version, 0 FROM tag;
DROP TABLE tag;
ALTER TABLE tagged RENAME TO tag;

-- A client build a provider supplied and core reconciled into an instance directory.
-- One row per instance: an instance has exactly one authoritative client build, and
-- `ON DELETE RESTRICT` refuses to forget that while its directory is still registered.
-- `build_key` is unique across instances because a build's files live under its own
-- identity, and two instances of one build share the bytes, not the row.
CREATE TABLE IF NOT EXISTS build_installations(
    instance_id INTEGER PRIMARY KEY REFERENCES instances(id) ON DELETE RESTRICT,
    build_key TEXT NOT NULL UNIQUE,
    manifest_revision TEXT NOT NULL CHECK (length(manifest_revision) = 64 AND manifest_revision NOT GLOB '*[^0-9a-f]*'),
    manifest_sha256 TEXT NOT NULL CHECK (length(manifest_sha256) = 64 AND manifest_sha256 NOT GLOB '*[^0-9a-f]*'),
    sync_state TEXT NOT NULL DEFAULT 'missing'
        CHECK (sync_state IN ('missing', 'stale', 'syncing', 'verified')),
    verified_files INTEGER NOT NULL DEFAULT 0 CHECK (verified_files >= 0),
    verified_bytes INTEGER NOT NULL DEFAULT 0 CHECK (verified_bytes >= 0),
    synced_at DATETIME,
    created_at DATETIME DEFAULT (datetime('now')),
    updated_at DATETIME DEFAULT (datetime('now'))
);

-- The files a completed pass verified, recorded against the build revision they were
-- verified for. A row is evidence of one pass, never a substitute for hashing bytes.
CREATE TABLE IF NOT EXISTS build_sync_files(
    build_key TEXT NOT NULL REFERENCES build_installations(build_key) ON DELETE CASCADE,
    relative_path TEXT NOT NULL,
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    verified_at DATETIME NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (build_key, relative_path)
);

-- The cleanup rules the manifest stated, kept so a pass can be repeated, and so a
-- later manifest can be compared with what the last verified pass honored.
CREATE TABLE IF NOT EXISTS build_cleanup_rules(
    build_key TEXT NOT NULL REFERENCES build_installations(build_key) ON DELETE CASCADE,
    folder TEXT NOT NULL,
    strict INTEGER NOT NULL DEFAULT 1 CHECK (strict IN (0, 1)),
    PRIMARY KEY (build_key, folder)
);

-- Provider profiles and the session state a launcher process recorded for them.
-- No column here can hold a credential: the access token lives in the process
-- and the refresh token in the OS credential store. `access_expires_at` is
-- expiry metadata, and `refresh_credential_present` is a flag, not a value.
CREATE TABLE IF NOT EXISTS accounts(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    external_ref TEXT NOT NULL UNIQUE,
    username TEXT NOT NULL,
    uuid TEXT NOT NULL CHECK (length(uuid) = 36 AND uuid NOT GLOB '*[^0-9a-f-]*'),
    role TEXT NOT NULL DEFAULT '',
    donate_tier TEXT,
    avatar_url TEXT,
    banned INTEGER NOT NULL DEFAULT 0 CHECK (banned IN (0, 1)),
    ban_reason TEXT,
    session_state TEXT NOT NULL DEFAULT 'anonymous'
        CHECK (session_state IN ('anonymous', 'awaiting_second_factor', 'authenticated', 'expired', 'blocked')),
    access_expires_at DATETIME,
    refresh_credential_present INTEGER NOT NULL DEFAULT 0 CHECK (refresh_credential_present IN (0, 1)),
    updated_at DATETIME DEFAULT (datetime('now'))
);

-- An outstanding second-factor challenge. The deadline is all core keeps:
-- the code itself belongs to the host that issued the challenge.
CREATE TABLE IF NOT EXISTS account_challenges(
    account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    requested_at DATETIME DEFAULT (datetime('now')),
    expires_at DATETIME NOT NULL
);

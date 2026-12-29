CREATE TABLE chats (
    key INTEGER PRIMARY KEY,
    chat TEXT NOT NULL UNIQUE,
    state_version INTEGER NOT NULL,
    state TEXT NOT NULL,
    bookmark TEXT
) STRICT;

CREATE TABLE terms (
    chat_key INTEGER NOT NULL REFERENCES chats ON DELETE CASCADE,
    term INTEGER NOT NULL,
    after_position INTEGER,
    after_term INTEGER,
    PRIMARY KEY (chat_key, term),
    CHECK ((after_position IS NULL) = (after_term IS NULL)),
    CHECK (after_term IS NULL OR after_term < term)
) STRICT, WITHOUT ROWID;

CREATE TABLE entries (
    chat_key INTEGER NOT NULL,
    term INTEGER NOT NULL,
    position INTEGER NOT NULL,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    data TEXT NOT NULL,
    prompt TEXT,
    PRIMARY KEY (chat_key, term, position),
    FOREIGN KEY (chat_key, term) REFERENCES terms ON DELETE CASCADE
) STRICT;

CREATE INDEX entries_by_prompt ON entries (chat_key, prompt) WHERE prompt IS NOT NULL;

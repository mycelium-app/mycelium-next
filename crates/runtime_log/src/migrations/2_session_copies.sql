CREATE TABLE session_copies (
    key INTEGER PRIMARY KEY,
    chat_key INTEGER NOT NULL REFERENCES chats ON DELETE CASCADE,
    outline TEXT NOT NULL,
    is_complete INTEGER NOT NULL
) STRICT;

CREATE INDEX session_copies_by_chat ON session_copies (chat_key);

CREATE TABLE session_chunks (
    chat_key INTEGER NOT NULL REFERENCES chats ON DELETE CASCADE,
    chunk TEXT NOT NULL,
    content BLOB NOT NULL,
    PRIMARY KEY (chat_key, chunk)
) STRICT;

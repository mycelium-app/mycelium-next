CREATE TABLE chats (
    id INTEGER PRIMARY KEY,
    chat TEXT NOT NULL UNIQUE,
    chat_group TEXT NOT NULL,
    position INTEGER NOT NULL,
    term INTEGER NOT NULL
) STRICT;

CREATE TABLE texts (
    id INTEGER PRIMARY KEY,
    chat INTEGER NOT NULL REFERENCES chats ON DELETE CASCADE,
    source TEXT NOT NULL,
    position INTEGER NOT NULL,
    term INTEGER NOT NULL,
    at INTEGER NOT NULL,
    waiting_prompt TEXT,
    open_message TEXT
) STRICT;

CREATE INDEX texts_of_a_chat ON texts (chat, source);
CREATE UNIQUE INDEX waiting_prompts ON texts (chat, waiting_prompt) WHERE waiting_prompt IS NOT NULL;
CREATE UNIQUE INDEX open_messages ON texts (chat, open_message) WHERE open_message IS NOT NULL;

CREATE VIRTUAL TABLE words USING fts5 (text, tokenize = 'unicode61 remove_diacritics 2');
INSERT INTO words (words, rank) VALUES ('secure-delete', 1);

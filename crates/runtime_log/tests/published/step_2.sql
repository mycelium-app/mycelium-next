PRAGMA foreign_keys=OFF;
BEGIN TRANSACTION;
CREATE TABLE chats (
    key INTEGER PRIMARY KEY,
    chat TEXT NOT NULL UNIQUE,
    state_version INTEGER NOT NULL,
    state TEXT NOT NULL,
    bookmark TEXT
) STRICT;
INSERT INTO chats VALUES(1,'0198a000-0000-7000-8000-000000000101',1,'{"group":"0198a000-0000-7000-8000-000000000001","folder":{"chosen":"/work/atlas"},"tags":["home","work"],"chosen_agent":{"harness":"claude","model":"opus"},"newest":{"position":12,"term":1},"last_active":2000,"queue":[{"prompt":"0198a000-0000-7000-8000-000000000202","position":12}],"agent":{"harness":"claude","model":null,"folder":"/work/atlas"},"session":{"session":"session-1","harness":"claude"},"turn":null,"interrupted":{"prompts":["0198a000-0000-7000-8000-000000000201"],"unfinished_tool_calls":[{"tool_call":"push","position":8}]},"open_requests":[],"first_unreadable":null,"agent_title":"Login page","first_prompt_title":"Hello","process":"gone","failed":true}',NULL);
INSERT INTO chats VALUES(2,'0198a000-0000-7000-8000-000000000102',1,'{"group":"0198a000-0000-7000-8000-000000000001","folder":{"chosen":"/work/atlas"},"tags":["work"],"chosen_agent":{"harness":"claude","model":"opus"},"newest":{"position":9,"term":1},"last_active":2000,"queue":[],"agent":{"harness":"claude","model":null,"folder":"/work/atlas"},"session":{"session":"session-1","harness":"claude"},"turn":null,"interrupted":null,"open_requests":[],"first_unreadable":null,"agent_title":null,"first_prompt_title":"Hello","process":"ready","failed":true}',NULL);
INSERT INTO chats VALUES(3,'0198a000-0000-7000-8000-000000000103',1,'{"group":"0198a000-0000-7000-8000-000000000001","folder":{"chosen":"/work/atlas"},"tags":["work"],"chosen_agent":{"harness":"claude","model":"opus"},"newest":{"position":7,"term":1},"last_active":2000,"queue":[],"agent":{"harness":"claude","model":null,"folder":"/work/atlas"},"session":{"session":"session-1","harness":"claude"},"turn":{"prompts":["0198a000-0000-7000-8000-000000000205"],"unfinished_tool_calls":[],"finished_tool_calls":[]},"interrupted":null,"open_requests":[{"request":1,"position":6},{"request":2,"position":7}],"first_unreadable":null,"agent_title":null,"first_prompt_title":"Hello","process":"ready","failed":false}',NULL);
CREATE TABLE terms (
    chat_key INTEGER NOT NULL REFERENCES chats ON DELETE CASCADE,
    term INTEGER NOT NULL,
    after_position INTEGER,
    after_term INTEGER,
    PRIMARY KEY (chat_key, term),
    CHECK ((after_position IS NULL) = (after_term IS NULL)),
    CHECK (after_term IS NULL OR after_term < term)
) STRICT, WITHOUT ROWID;
INSERT INTO terms VALUES(1,1,NULL,NULL);
INSERT INTO terms VALUES(2,1,NULL,NULL);
INSERT INTO terms VALUES(3,1,NULL,NULL);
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
INSERT INTO entries VALUES(1,1,1,1000,'chat_created','{"group":"0198a000-0000-7000-8000-000000000001","folder":{"chosen":"/work/atlas"},"tags":["work"],"agent":{"harness":"claude","model":"opus"}}',NULL);
INSERT INTO entries VALUES(1,1,2,2000,'prompt_queued','{"prompt":"0198a000-0000-7000-8000-000000000201","content":[{"text":"Hello","type":"text"}]}','0198a000-0000-7000-8000-000000000201');
INSERT INTO entries VALUES(1,1,3,2000,'tags_changed','{"tags":["home","work"]}',NULL);
INSERT INTO entries VALUES(1,1,4,2000,'agent_starting','{"harness":"claude","model":null,"folder":"/work/atlas"}',NULL);
INSERT INTO entries VALUES(1,1,5,2000,'session_ready','{"session":"session-1","origin":"new","setup":{}}',NULL);
INSERT INTO entries VALUES(1,1,6,2000,'prompt_accepted','{"prompt":"0198a000-0000-7000-8000-000000000201","message_id":"message-1"}','0198a000-0000-7000-8000-000000000201');
INSERT INTO entries VALUES(1,1,7,2000,'acp_message','{"from":"agent","message":{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session-1","update":{"sessionUpdate":"session_info_update","title":"Login page"}}}}',NULL);
INSERT INTO entries VALUES(1,1,8,2000,'acp_message','{"from":"agent","message":{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session-1","update":{"sessionUpdate":"tool_call","title":"Push","toolCallId":"push"}}}}',NULL);
INSERT INTO entries VALUES(1,1,9,2000,'acp_message','{"from":"agent","message":{"id":1,"jsonrpc":"2.0","method":"session/request_permission","params":{"sessionId":"session-1","title":"Run the tests"}}}',NULL);
INSERT INTO entries VALUES(1,1,10,2000,'acp_message','{"from":"client","message":{"id":1,"jsonrpc":"2.0","result":{}}}',NULL);
INSERT INTO entries VALUES(1,1,11,2000,'agent_exited','{"cause":"crashed","detail":"exit code 1"}',NULL);
INSERT INTO entries VALUES(1,1,12,2000,'prompt_queued','{"prompt":"0198a000-0000-7000-8000-000000000202","content":[{"text":"Hello","type":"text"}]}','0198a000-0000-7000-8000-000000000202');
INSERT INTO entries VALUES(2,1,1,1000,'chat_created','{"group":"0198a000-0000-7000-8000-000000000001","folder":{"chosen":"/work/atlas"},"tags":["work"],"agent":{"harness":"claude","model":"opus"}}',NULL);
INSERT INTO entries VALUES(2,1,2,2000,'prompt_queued','{"prompt":"0198a000-0000-7000-8000-000000000203","content":[{"text":"Hello","type":"text"}]}','0198a000-0000-7000-8000-000000000203');
INSERT INTO entries VALUES(2,1,3,2000,'agent_starting','{"harness":"claude","model":null,"folder":"/work/atlas"}',NULL);
INSERT INTO entries VALUES(2,1,4,2000,'session_ready','{"session":"session-1","origin":"new","setup":{}}',NULL);
INSERT INTO entries VALUES(2,1,5,2000,'prompt_accepted','{"prompt":"0198a000-0000-7000-8000-000000000203","message_id":"message-1"}','0198a000-0000-7000-8000-000000000203');
INSERT INTO entries VALUES(2,1,6,2000,'acp_message','{"from":"agent","message":{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session-1","update":{"content":{"text":"Hi","type":"text"},"messageId":"message-1","sessionUpdate":"agent_message_chunk"}}}}',NULL);
INSERT INTO entries VALUES(2,1,7,2000,'turn_ended','{"outcome":{"out_of_usage":{"resets_at":9000}}}',NULL);
INSERT INTO entries VALUES(2,1,8,2000,'prompt_queued','{"prompt":"0198a000-0000-7000-8000-000000000204","content":[{"text":"Hello","type":"text"}]}','0198a000-0000-7000-8000-000000000204');
INSERT INTO entries VALUES(2,1,9,2000,'prompt_withdrawn','{"prompt":"0198a000-0000-7000-8000-000000000204"}','0198a000-0000-7000-8000-000000000204');
INSERT INTO entries VALUES(3,1,1,1000,'chat_created','{"group":"0198a000-0000-7000-8000-000000000001","folder":{"chosen":"/work/atlas"},"tags":["work"],"agent":{"harness":"claude","model":"opus"}}',NULL);
INSERT INTO entries VALUES(3,1,2,2000,'prompt_queued','{"prompt":"0198a000-0000-7000-8000-000000000205","content":[{"text":"Hello","type":"text"}]}','0198a000-0000-7000-8000-000000000205');
INSERT INTO entries VALUES(3,1,3,2000,'agent_starting','{"harness":"claude","model":null,"folder":"/work/atlas"}',NULL);
INSERT INTO entries VALUES(3,1,4,2000,'session_ready','{"session":"session-1","origin":"new","setup":{}}',NULL);
INSERT INTO entries VALUES(3,1,5,2000,'prompt_accepted','{"prompt":"0198a000-0000-7000-8000-000000000205","message_id":"message-1"}','0198a000-0000-7000-8000-000000000205');
INSERT INTO entries VALUES(3,1,6,2000,'acp_message','{"from":"agent","message":{"id":1,"jsonrpc":"2.0","method":"session/request_permission","params":{"sessionId":"session-1","title":"Run the tests"}}}',NULL);
INSERT INTO entries VALUES(3,1,7,2000,'acp_message','{"from":"agent","message":{"id":2,"jsonrpc":"2.0","method":"elicitation/create","params":{}}}',NULL);
CREATE INDEX entries_by_prompt ON entries (chat_key, prompt) WHERE prompt IS NOT NULL;
COMMIT;
PRAGMA user_version=1;

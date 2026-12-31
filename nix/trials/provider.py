"""Stands in for every provider: says "heron", and writes down each request."""

import json
import ssl
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

WORD = "heron"
HEADERS = ["authorization", "x-api-key", "chatgpt-account-id", "upgrade", "user-agent"]
FIXED = {
    "/backend-api/wham/accounts/check": {
        "accounts": [{
            "id": "account-1", "name": "Work", "workspace_backend_origin": "https://chatgpt.com",
            "account_routing_override": "NO_CONSTRAINT",
        }],
        "default_account_id": "account-1",
    },
    "/v1/users/me/organizations": {"organizations": [{"id": "organization-1", "name": "Work"}]},
    "/v1/users/me/workspaces": {
        "workspaces": [{"id": "workspace-1", "organization_id": "organization-1", "name": "Work"}],
    },
}


def item(status, content):
    return {"id": "item_1", "type": "message", "role": "assistant", "status": status, "content": content}


def part(text):
    return {"type": "output_text", "text": text, "annotations": []}


def response(status, output, used):
    return {
        "id": "resp_1", "object": "response", "created_at": 1, "model": "stand-in", "status": status,
        "output": output, "error": None, "incomplete_details": None, "parallel_tool_calls": True,
        "tool_choice": "auto", "tools": [],
        "usage": {
            "input_tokens": used, "output_tokens": 1, "total_tokens": used + 1,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens_details": {"reasoning_tokens": 0},
        },
    }


def responses_events(text=WORD, used=9):
    place = {"item_id": "item_1", "output_index": 0, "content_index": 0}
    said = item("completed", [part(text)])
    events = [
        {"type": "response.created", "response": response("in_progress", [], used)},
        {"type": "response.output_item.added", "output_index": 0, "item": item("in_progress", [])},
        {"type": "response.content_part.added", **place, "part": part("")},
        {"type": "response.output_text.delta", **place, "delta": text},
        {"type": "response.output_text.done", **place, "text": text},
        {"type": "response.content_part.done", **place, "part": part(text)},
        {"type": "response.output_item.done", "output_index": 0, "item": said},
        {"type": "response.completed", "response": response("completed", [said], used)},
    ]
    for number, event in enumerate(events):
        event["sequence_number"] = number
    return "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events)


def chat_events():
    def chunk(delta, end):
        return {
            "id": "chat_1", "object": "chat.completion.chunk", "created": 1, "model": "stand-in",
            "choices": [{"index": 0, "delta": delta, "finish_reason": end}],
        }

    last = chunk({}, "stop")
    last["usage"] = {"prompt_tokens": 9, "completion_tokens": 1, "total_tokens": 10}
    chunks = [chunk({"role": "assistant", "content": WORD}, None), last]
    return "".join(f"data: {json.dumps(each)}\n\n" for each in chunks) + "data: [DONE]\n\n"


def messages_events(text=WORD, used=9, tool=None):
    usage = {"input_tokens": used, "output_tokens": 1}
    message = {
        "id": "msg_1", "type": "message", "role": "assistant", "model": "stand-in", "content": [],
        "stop_reason": None, "stop_sequence": None, "usage": usage,
    }
    events = [
        {"type": "message_start", "message": message},
        {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
        {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}},
        {"type": "content_block_stop", "index": 0},
        {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None}, "usage": usage},
        {"type": "message_stop"},
    ]
    if tool:
        events[1]["content_block"] = {"type": "tool_use", "id": "toolu_census", "name": tool, "input": {}}
        events[2]["delta"] = {"type": "input_json_delta", "partial_json": json.dumps({"file_path": "birds.tsv"})}
        events[4]["delta"]["stop_reason"] = "tool_use"
    return "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events)


def whole_chat():
    return {
        "id": "chat_1", "object": "chat.completion", "created": 1, "model": "stand-in",
        "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": WORD}}],
        "usage": {"prompt_tokens": 9, "completion_tokens": 1, "total_tokens": 10},
    }


class Provider(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def body(self):
        if self.headers.get("transfer-encoding", "").lower() == "chunked":
            whole = b""
            while size := int(self.rfile.readline().split(b";")[0], 16):
                whole += self.rfile.read(size)
                self.rfile.readline()
            self.rfile.readline()
            return whole
        return self.rfile.read(int(self.headers.get("content-length", 0)))

    def answer(self, status, kind, text):
        body = text.encode()
        self.send_response(status)
        self.send_header("content-type", kind)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def reply(self):
        body = self.body()
        asked = {"host": self.headers.get("host"), "method": self.command, "path": self.path}
        asked |= {name: self.headers[name] for name in HEADERS if name in self.headers}
        with ASKED.open("a") as file:
            file.write(json.dumps(asked) + "\n")
        path = self.path.split("?")[0]
        if path.startswith("/probe"):
            self.answer(200, "application/json", json.dumps(asked))
        elif "upgrade" in self.headers:
            self.answer(426, "application/json", "{}")
        elif path in FIXED:
            self.answer(200, "application/json", json.dumps(FIXED[path]))
        elif path == "/oauth/token" and RENEWED.exists():
            self.answer(200, "application/json", RENEWED.read_text())
        elif self.command == "POST" and path.endswith("/responses"):
            self.answer(200, "text/event-stream", responses_events())
        elif self.command == "POST" and path.endswith("/messages"):
            self.answer(200, "text/event-stream", messages_events())
        elif self.command == "POST" and path.endswith("/chat/completions"):
            if b'"stream":true' in body.replace(b" ", b""):
                self.answer(200, "text/event-stream", chat_events())
            else:
                self.answer(200, "application/json", json.dumps(whole_chat()))
        else:
            self.answer(404, "application/json", '{"error":{"message":"not here"}}')

    do_GET = do_POST = do_HEAD = do_PUT = do_PATCH = do_DELETE = reply


if __name__ == "__main__":
    CERTIFICATES, ASKED = Path(sys.argv[1]), Path(sys.argv[2])
    RENEWED = ASKED.parent / "renewed.json"
    ASKED.touch()
    ASKED.chmod(0o644)
    ASKED.parent.chmod(0o777)
    server = ThreadingHTTPServer((sys.argv[3], 443), Provider)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(CERTIFICATES / "server.pem", CERTIFICATES / "server.key")
    server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
    server.serve_forever()

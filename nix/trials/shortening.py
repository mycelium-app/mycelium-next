"""Run python3 -B nix/trials/shortening.py [summary] with packaged agents on PATH.

Generate the optional summary with bash nix/trials/shortening.sh > summary.
"""

import json
import os
import subprocess
import sys
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path

from provider import Provider, messages_events, responses_events


HANDOVER = Path(sys.argv[1]).read_text().strip() if len(sys.argv) > 1 else "We counted 417 birds"
CUT = threading.Event()
RESUMED = set()


class Census(Provider):
    def do_GET(self):
        self.answer(200, "application/json", json.dumps({"data": [{"id": "large"}]}))

    def do_POST(self):
        body = json.loads(self.body())
        claude = "messages" in self.path
        turns = body.get("messages", body.get("input", []))
        history = json.dumps(turns, ensure_ascii=False)
        main = "Use UTC dates" in str(body)
        if not main:
            history = ""
        summary = "takes over this chat" in history
        first = "Count the birds" in history and not summary
        resumed = "Carry on counting" in history
        if resumed and not summary:
            image = "with the image" in history
            if json.dumps(HANDOVER, ensure_ascii=False)[1:-1] in history and (not image or "iVBORw0KGgo" in history):
                RESUMED.add((claude, image))
        if claude and "Find the census file" in history and "This chat continues from" not in history and not summary:
            if "toolu_census" not in history:
                self.answer(200, "text/event-stream", messages_events(used=949_999, tool="Read"))
                return
        events = messages_events if claude else responses_events
        text = HANDOVER if summary else "heron"
        used = (799_999 if claude else 206_719) if first else 9
        if "toolu_census" in history and not summary:
            self.close_connection = True
            CUT.wait(30)
            return
        if summary and "Find the census file" in history:
            CUT.set()
        self.answer(200, "text/event-stream", events(text, used))


with ThreadingHTTPServer(("127.0.0.1", 0), Census) as server:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    os.environ["CENSUS_PROVIDER"] = f"http://127.0.0.1:{server.server_port}/v1"
    result = subprocess.run([
        "cargo", "test", "-j4", "-p", "runtime_server", "--test", "api_keys",
        "packaged_agents", "--", "--ignored", "--nocapture",
    ])
    server.shutdown()
    if result.returncode:
        raise SystemExit(result.returncode)
    assert RESUMED == {(True, True), (True, False), (False, True), (False, False)}, RESUMED
    assert CUT.is_set()

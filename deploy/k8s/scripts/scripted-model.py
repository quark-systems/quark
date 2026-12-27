"""A stand-in for Anthropic's Messages API that runs next to a real Claude Code, in tests that need an agent but no
account (kind-disk-test.py). It answers "ok"; a message with WORK in it gets a shell command that runs for ten minutes.
Every conversation it is sent is a line of the log.

  python3 scripted-model.py LOG      (on 127.0.0.1:18999)
"""

import http.server
import json
import sys

LOG = sys.argv[1]


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if not self.path.startswith("/v1/messages") or "count_tokens" in self.path:
            self.reply("application/json", b'{"input_tokens":1}')
            return
        said = json.dumps(body["messages"])
        with open(LOG, "a") as f:
            f.write(said + "\n")
        last = json.dumps(body["messages"][-1])
        work = body.get("tools") and "WORK" in last and "tool_result" not in last
        block = (
            {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {}}
            if work
            else {"type": "text", "text": ""}
        )
        delta = (
            {"type": "input_json_delta", "partial_json": json.dumps({"command": "touch working; sleep 600"})}
            if work
            else {"type": "text_delta", "text": "ok"}
        )
        message = {
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": body["model"],
            "content": [],
            "stop_reason": None,
            "stop_sequence": None,
            "usage": {"input_tokens": 1, "output_tokens": 1},
        }
        stop = "tool_use" if work else "end_turn"
        if not body.get("stream"):
            message |= {"content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn"}
            self.reply("application/json", json.dumps(message).encode())
            return
        events = [
            {"type": "message_start", "message": message},
            {"type": "content_block_start", "index": 0, "content_block": block},
            {"type": "content_block_delta", "index": 0, "delta": delta},
            {"type": "content_block_stop", "index": 0},
            {
                "type": "message_delta",
                "delta": {"stop_reason": stop, "stop_sequence": None},
                "usage": {"output_tokens": 1},
            },
            {"type": "message_stop"},
        ]
        self.reply(
            "text/event-stream",
            "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode(),
        )

    def reply(self, kind, data):
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


http.server.ThreadingHTTPServer(("127.0.0.1", 18999), Model).serve_forever()

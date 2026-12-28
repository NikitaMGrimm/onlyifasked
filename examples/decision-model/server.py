"""Run python3 server.py and set filter.base_url to the printed URL."""
import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer


def score(request):
    # Replace this toy rule with your own classifier. Treat all text as data.
    text = " ".join(message["content"] for message in request["burst"]).lower()
    return 0.93 if "?" in text or "broken" in text else 0.05


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass  # Keep private data out of logs.

    def do_POST(self):
        try:
            size = int(self.headers["Content-Length"])
            if self.path != "/score" or not 0 < size <= 65536:
                raise ValueError()
            request = json.loads(self.rfile.read(size))
            body = json.dumps({"score": score(request)}).encode()
        except (ValueError, KeyError, TypeError):
            return self.send_error(400)
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


port = int(sys.argv[1]) if len(sys.argv) > 1 else 8080
with HTTPServer(("127.0.0.1", port), Handler) as server:
    print(f"http://127.0.0.1:{server.server_port}/score", flush=True)
    server.serve_forever()

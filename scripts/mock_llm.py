"""常驻的假 OpenAI 服务端，供手动调试与截图使用。

用法：python scripts/mock_llm.py [端口，默认 8012]
"""

import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8012

GOOD_SCRIPT = """```python
def tick(ctx):
    me = ctx['me']
    enemies = ctx['enemies']
    bullets = ctx['bullets']

    target = None
    best = 999999.0
    for e in enemies:
        if e['alive'] and e['dist'] < best:
            best = e['dist']
            target = e

    move = 1
    turn = 0.0
    for b in bullets:
        if b['threatening'] and b['dist'] < 220:
            cross = (b['vx'] * (me['y'] - b['y']) - b['vy'] * (me['x'] - b['x']))
            turn = 15.0 if cross > 0 else -15.0
            break

    fire = False
    turret = me['turret']
    if target is not None:
        dx = target['x'] - me['x']
        dy = target['y'] - me['y']
        turret = math.degrees(math.atan2(dy, dx)) % 360
        fire = me['cooldown'] == 0

    return {'move': move, 'turn': turn, 'turret': turret, 'fire': fire}
```"""


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        n = int(self.headers.get("content-length", 0))
        self.rfile.read(n)
        resp = {
            "id": "mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": GOOD_SCRIPT}}],
        }
        data = json.dumps(resp).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


print(f"mock LLM on http://127.0.0.1:{PORT}/v1", flush=True)
HTTPServer(("127.0.0.1", PORT), Handler).serve_forever()

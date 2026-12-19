"""内置 Agent 端到端测试：用假 OpenAI 服务端验证「模型思考 → 提取代码 → 提交 → 门禁」全链路。

为什么不接真模型：验证的是**管道**（提示词拼装、代码块提取、staging 试跑、失败回喂），
这些用假服务端能 100% 确定性地覆盖。真模型的输出质量是另一回事。

假服务端可切换三种行为：
- /good  ：返回一份合法的躲避+开火脚本
- /bad   ：返回带 import 的违规脚本（应被 AST 拦下，错误回喂给模型）
- /nocode：返回一段解释文字，没有代码块
"""

import json
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer

BASE = "http://localhost:8011"
MOCK_PORT = 8012

GOOD_SCRIPT = """这是我的策略：
```python
def tick(ctx):
    me = ctx['me']
    mem = ctx['memory']
    enemies = ctx['enemies']
    bullets = ctx['bullets']

    # 找最近敌人
    target = None
    best = 999999.0
    for e in enemies:
        if not e['alive']:
            continue
        d = e['dist']
        if d < best:
            best = d
            target = e

    # 躲子弹：朝垂直方向走
    move = 1
    turn = 0.0
    for b in bullets:
        if not b['threatening']:
            continue
        if b['dist'] > 200:
            continue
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

    mem['last'] = me['x']
    return {'move': move, 'turn': turn, 'turret': turret, 'fire': fire}
```
希望这版能活下来。"""

BAD_SCRIPT = """```python
import os
def tick(ctx):
    return {'move': 1, 'turn': 0, 'turret': 0, 'fire': False}
```"""

NO_CODE = "抱歉，我需要更多信息才能写出脚本。"


class Handler(BaseHTTPRequestHandler):
    mode = "good"

    def log_message(self, *a):
        pass

    def do_POST(self):
        n = int(self.headers.get("content-length", 0))
        body = json.loads(self.rfile.read(n).decode() or "{}")

        # 记录收到的提示词，供测试断言
        msgs = body.get("messages", [])
        with open("/tmp/mock_last_req.json", "w", encoding="utf-8") as f:
            json.dump(body, f, ensure_ascii=False)

        if self.path.startswith("/v1/chat/completions"):
            if Handler.mode == "good":
                content = GOOD_SCRIPT
            elif Handler.mode == "bad":
                content = BAD_SCRIPT
            else:
                content = NO_CODE
            resp = {
                "id": "mock",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": content}}],
            }
        else:
            self.send_response(404)
            self.end_headers()
            return

        data = json.dumps(resp).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def start_mock():
    srv = HTTPServer(("127.0.0.1", MOCK_PORT), Handler)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv


# ---------------------------------------------------------------- HTTP 小工具
def raw(method, path, body=None, headers=None):
    data = json.dumps(body).encode() if body is not None else None
    r = urllib.request.Request(BASE + path, data=data, method=method)
    r.add_header("Content-Type", "application/json")
    for k, v in (headers or {}).items():
        r.add_header(k, v)
    try:
        with urllib.request.urlopen(r, timeout=60) as x:
            return x.status, x.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()


def get(p):
    return json.loads(raw("GET", p)[1])


def post(p, b=None):
    return json.loads(raw("POST", p, b)[1])


def banner(t):
    print("\n" + "=" * 64)
    print(t)
    print("=" * 64)


ok_all = True


def check(cond, msg):
    global ok_all
    print(("  ✅ " if cond else "  ❌ ") + msg)
    if not cond:
        ok_all = False


srv = start_mock()
time.sleep(0.5)
MOCK_BASE = f"http://127.0.0.1:{MOCK_PORT}/v1"

banner("1) 建大厅 + 绑定 2 台内置 Agent")
post("/api/match/setup", {"difficulty": "easy", "tanks": 2, "seed": 3141})
Handler.mode = "good"
for i in range(2):
    r = post(f"/api/tanks/{i}/agent", {
        "base_url": MOCK_BASE, "api_key": "mock-key",
        "protocol": "openai", "model": f"mock-model-{i+1}",
    })
    check(r.get("ok"), f"{i+1} 号绑定内置 Agent -> {r.get('message', r.get('error'))}")

banner("2) 绑定即视为已接入（不需要 MCP 握手）")
time.sleep(1.5)
st = get("/api/state")
check(all(t["agent_connected"] for t in st["tanks"]), "所有坦克 agent_connected=True")
check(all(t["builtin_agent"] for t in st["tanks"]), "builtin_agent=True")
print("  坦克名:", [t["name"] for t in st["tanks"]])

banner("3) 等模型交第一版脚本（大厅阶段）")
deadline = time.time() + 45
while time.time() < deadline:
    st = get("/api/state")
    if not st["without_custom_script"]:
        break
    time.sleep(2)
st = get("/api/state")
check(not st["without_custom_script"], f"两台都交上脚本 (without_custom_script={st['without_custom_script']})")
for t in st["tanks"]:
    a = t["agent"]
    print(f"  {t['name']}: v{t['active_version']} status={a['status']} rounds={a['rounds']} "
          f"submitted={a['submitted']} 耗时={a['last_latency_ms']}ms")
    check(t["active_version"] >= 2, f"{t['name']} 脚本已升级到 v{t['active_version']}")
    check(a["submitted"] >= 1, f"{t['name']} Agent 提交计数 >= 1")
    check(a["status"] == "ok", f"{t['name']} Agent 状态 ok")

banner("4) 提示词内容核对（模型实际收到了什么）")
try:
    req = json.load(open("/tmp/mock_last_req.json", encoding="utf-8"))
    sysmsg = next((m["content"] for m in req["messages"] if m["role"] == "system"), "")
    usermsg = next((m["content"] for m in req["messages"] if m["role"] == "user"), "")
    check("一击必杀" in sysmsg, "系统提示词含规则：一击必杀")
    check("反弹" in sysmsg, "系统提示词含规则：子弹反弹")
    check("ctx['memory']" in sysmsg, "系统提示词含 ctx 字段说明")
    check("禁止" in sysmsg and "import" in sysmsg, "系统提示词含禁用语法")
    check("号坦克" in usermsg, "用户消息含自身编号")
    check("当前正在运行的脚本" in usermsg, "用户消息带上当前脚本供迭代")
    check(req.get("max_tokens", 0) >= 2000, f"max_tokens 足够写脚本 ({req.get('max_tokens')})")
except Exception as e:
    check(False, f"读取模型请求失败: {e}")

banner("5) 模型交违规脚本 —— 应被拦下且错误回喂")
Handler.mode = "bad"
r = post("/api/tanks/0/agent/think")
check(not r.get("ok"), f"违规脚本被拒：{str(r.get('error'))[:90]}")
st = get("/api/state")
t0 = st["tanks"][0]
check(t0["active_version"] >= 2, f"旧版本仍在运行 (v{t0['active_version']})，对局未受影响")

# 下一轮循环应把拒绝原因喂回模型
Handler.mode = "good"
time.sleep(1)
post("/api/tanks/0/agent/think")

banner("6) 模型没输出代码块 —— 应报错而不是崩溃")
Handler.mode = "nocode"
r = post("/api/tanks/0/agent/think")
check(not r.get("ok"), f"无代码块被识别：{str(r.get('error'))[:80]}")

banner("7) 门禁放行 + 开打")
Handler.mode = "good"
# 0 号刚才被 nocode 覆盖了状态，确认脚本还在
st = get("/api/state")
if st["without_custom_script"]:
    post("/api/tanks/0/agent/think")
    time.sleep(1)
st = get("/api/state")
check(not st["without_custom_script"], f"脚本齐备 {st['without_custom_script']}")
check(st["can_start"], "can_start=True")
r = post("/api/match/start")
check(r.get("ok"), f"开打成功 {r.get('error', '')}")

banner("8) 开打后 Agent 持续迭代")
time.sleep(24)
st = get("/api/state")
for t in st["tanks"]:
    a = t["agent"]
    print(f"  {t['name']}: alive={t['alive']} v{t['active_version']} rounds={a['rounds']} "
          f"submitted={a['submitted']} status={a['status']}")
check(st["started"], "对局进行中")
check(any(t["agent"]["rounds"] >= 2 for t in st["tanks"]), "Agent 开打后仍在迭代")

banner("9) 停用 Agent")
r = raw("DELETE", "/api/tanks/0/agent")[1]
check(json.loads(r).get("ok"), "停用成功")
st = get("/api/state")
check(not st["tanks"][0]["agent"]["enabled"], "0 号 Agent 已停用")

print("\n" + "=" * 64)
print("全部通过" if ok_all else "有失败项")
print("=" * 64)
sys.exit(0 if ok_all else 1)

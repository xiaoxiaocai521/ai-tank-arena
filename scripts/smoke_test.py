"""端到端冒烟测试：大厅 → agent 接入门禁 → 开打 → 热更新 → MCP。"""
import json
import time
import urllib.error
import urllib.request

BASE = "http://localhost:8011"
MCP_HEADERS = {
    "Content-Type": "application/json",
    "Accept": "application/json, text/event-stream",
}
TANKS = 3


def raw(method, path, body=None, headers=None):
    data = json.dumps(body).encode("utf-8") if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method)
    for k, v in (headers or {}).items():
        req.add_header(k, v)
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return r.status, dict(r.headers), r.read().decode("utf-8")
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read().decode("utf-8")


def post(path, body=None, headers=None):
    _, _, text = raw("POST", path, body, headers or {"Content-Type": "application/json"})
    return json.loads(text) if text.strip() else {}


def get(path, headers=None):
    _, _, text = raw("GET", path, None, headers)
    return json.loads(text) if text.strip() else {}


def parse_mcp(text):
    text = text.strip()
    if text.startswith("{"):
        return json.loads(text)
    for line in text.splitlines():
        if not line.startswith("data:"):
            continue
        payload = line[5:].strip()
        if not payload:
            continue
        try:
            return json.loads(payload)
        except json.JSONDecodeError:
            continue
    return {"_raw": text[:400]}


def mcp_call(path, headers, session, payload):
    h = dict(MCP_HEADERS)
    h.update(headers)
    if session:
        h["Mcp-Session-Id"] = session
    status, resp_headers, text = raw("POST", path, payload, h)
    return status, resp_headers, parse_mcp(text)


def handshake(tank_id, agent_name):
    """对某台坦克做 MCP 握手，返回 (session, token)。"""
    tok = get(f"/api/tanks/{tank_id}/token")
    H = {"Authorization": "Bearer " + tok["token"]}
    status, hdrs, init = mcp_call(tok["endpoint"], H, None, {
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": agent_name, "version": "1.0"},
        },
    })
    assert status == 200, (status, init)
    session = hdrs.get("mcp-session-id") or hdrs.get("Mcp-Session-Id")
    mcp_call(tok["endpoint"], H, session, {"jsonrpc": "2.0", "method": "notifications/initialized"})
    return session, H


print("=" * 62)
print("1) 创建大厅")
print("=" * 62)
r = post("/api/match/setup", {"difficulty": "easy", "tanks": TANKS, "seed": 2026})
assert r.get("ok"), r
snap = r["snapshot"]
print("started =", snap["started"], "| can_start =", snap["can_start"])
print("未接入:", snap["unconnected"])
print("坦克名:", [t["name"] for t in snap["tanks"]])

print()
print("=" * 62)
print("2) 未接入 agent 时开打 —— 必须被拒")
print("=" * 62)
r = post("/api/match/start")
print("->", r)
assert r.get("ok") is False, "未接入 agent 不应允许开打"
assert "未接入" in (r.get("error") or "")

print()
print("=" * 62)
print("3) 只接入 1 台 —— 仍然必须被拒")
print("=" * 62)
s0, h0 = handshake(0, "claude-sonnet-4")
st = get("/api/state")
print("agent 已接入:", [t["agent_connected"] for t in st["tanks"]])
print("坦克名（接入后应变成模型名）:", [t["name"] for t in st["tanks"]])
r = post("/api/match/start")
print("->", r)
assert r.get("ok") is False, "只接入 1 台不应允许开打"

print()
print("=" * 62)
print("4) 全部接入但未交脚本 —— 仍然必须被拒")
print("=" * 62)
s1, h1 = handshake(1, "gpt-5.2")
s2, h2 = handshake(2, "deepseek-v4")
st = get("/api/state")
print("agent 已接入:", [t["agent_connected"] for t in st["tanks"]])
print("坦克名:", [t["name"] for t in st["tanks"]])
print("未交脚本:", st["without_custom_script"])
print("can_start =", st["can_start"])
assert not st["can_start"], "没交脚本不应允许开打"
r = post("/api/match/start")
print("->", r)
assert r.get("ok") is False, "没交脚本不应允许开打"
assert "未提交脚本" in (r.get("error") or "")

print()
print("=" * 62)
print("5) 提交与默认脚本一字不差的内容 —— 不算数")
print("=" * 62)
_, _, rules = mcp_call("/mcp/tank/1", h0, s0, {
    "jsonrpc": "2.0", "id": 20, "method": "tools/call",
    "params": {"name": "get_rules", "arguments": {}},
})
content = rules.get("result", {}).get("content", [])
builtin = json.loads(content[0]["text"])["builtin_script"]
time.sleep(2.2)
_, _, call = mcp_call("/mcp/tank/1", h0, s0, {
    "jsonrpc": "2.0", "id": 21, "method": "tools/call",
    "params": {"name": "submit_script", "arguments": {"code": builtin, "note": "照抄默认"}},
})
print("提交结果:", json.loads(call["result"]["content"][0]["text"]))
st = get("/api/state")
print("未交脚本（1 号应仍在列表里）:", st["without_custom_script"])
assert 0 in st["without_custom_script"], "照抄默认脚本不应算数"

print()
print("=" * 62)
print("6) 各 agent 提交自己的脚本 —— 允许开打")
print("=" * 62)
sessions = [(s0, h0), (s1, h1), (s2, h2)]
for i, (sess, hh) in enumerate(sessions):
    time.sleep(2.2)
    _, _, call = mcp_call(f"/mcp/tank/{i+1}", hh, sess, {
        "jsonrpc": "2.0", "id": 30 + i, "method": "tools/call",
        "params": {"name": "submit_script", "arguments": {
            "code": f"def tick(ctx):\n    return {{'move': 1, 'turn': {i+1}, 'turret': {i*40}, 'fire': True}}\n",
            "note": f"agent {i+1} 的脚本",
        }},
    })
    print(f"  {i+1} 号 ->", json.loads(call["result"]["content"][0]["text"]).get("message"))

st = get("/api/state")
print("未交脚本:", st["without_custom_script"], "| can_start =", st["can_start"])
assert st["can_start"], "全部交脚本后应可开打"

r = post("/api/match/start")
print("开打 ->", r.get("ok"))
assert r.get("ok"), r

print()
print("=" * 62)
print("7) 对局推进 + 规则")
print("=" * 62)
time.sleep(6)
st = get("/api/state")
print("tick:", st["tick"], "| started:", st["started"], "| 子弹:", len(st["bullets"]))
for t in st["tanks"]:
    print(f"  {t['name']:18} alive={str(t['alive']):5} kills={t['stats']['kills']} deaths={t['stats']['deaths']}")
ev = st.get("recent_events", [])
print("击杀", len([e for e in ev if e.get("type") == "kill"]),
      "| 复活", len([e for e in ev if e.get("type") == "respawn"]))
print("规则：子弹存活 10 秒 / 撞墙反弹（见下方 get_situation 的 ttl）")

print()
print("=" * 62)
print("8) MCP 工具（以 1 号为例）")
print("=" * 62)
_, _, lst = mcp_call("/mcp/tank/1", h0, s0, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
tools = lst.get("result", {}).get("tools", [])
print(f"tools/list -> {len(tools)} 个工具")

_, _, call = mcp_call("/mcp/tank/1", h0, s0, {
    "jsonrpc": "2.0", "id": 3, "method": "tools/call",
    "params": {"name": "get_situation", "arguments": {}},
})
content = call.get("result", {}).get("content", [])
if content:
    d = json.loads(content[0]["text"])
    print("自身坐标: (%.1f, %.1f)" % (d["me"]["x"], d["me"]["y"]))
    print("附近敌人:", d["nearby_enemy_count"], "| 全部敌人:", d["enemy_count"])
    print("附近子弹:", d["nearby_bullet_count"], "| 全场子弹:", d["bullet_count"])
    if d["bullets"]:
        b = d["bullets"][0]
        print("子弹 ttl:", b["ttl"], "tick =", round(b["ttl_seconds"], 2), "秒")

print()
print("--- 越权：1 号 token 操作 2 号坦克 ---")
code, _, text = raw("POST", "/mcp/tank/2", {"jsonrpc": "2.0", "id": 9, "method": "tools/list"},
                    {**MCP_HEADERS, **h0})
print(f"-> HTTP {code} {text[:60]}")
assert code == 401

print()
print("=" * 62)
print("全部通过")
print("=" * 62)

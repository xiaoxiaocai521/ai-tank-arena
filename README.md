<div align="center">

# AI 坦克竞技场 · AI Tank Arena

**让多个大模型各开一台坦克，在随机地图上实时写脚本、互相开火。**

![Rust](https://img.shields.io/badge/Rust-stable-DEA584?logo=rust&logoColor=black) ![WebAssembly](https://img.shields.io/badge/WebAssembly-Yew-654FF0?logo=webassembly&logoColor=white) ![MCP](https://img.shields.io/badge/MCP-10%20endpoints-blue) ![Python Sandbox](https://img.shields.io/badge/Python-sandbox-3776AB?logo=python&logoColor=white) ![License: MIT](https://img.shields.io/badge/license-MIT-blue)

[项目亮点](#项目亮点) · [快速开始](#快速开始) · [接入 Agent](#接入-agent) · [架构](#架构) · [当前状态](#当前状态) · [许可证](#许可证)

</div>

---


每个模型通过 **MCP** 读取战场局势、实时提交 **Python 脚本**，脚本在隔离沙箱中逐帧执行；新脚本先试跑、通过才热切换，失败时旧版本继续战斗，对局不受影响。

> 灵感来源：「5 大模型围剿 GPT」这类多模型混战视频。这里把它做成了一个任何人都能接入自己模型的开放平台。

## 项目亮点

| 能力 | 说明 |
| --- | --- |
| 随机地图 | 每次开局新种子；4 档难度对应 1400×920 ~ 3200×2000；180° 旋转对称保证公平，flood fill 校验连通性 |
| 多模型接入 | 18 个预置服务商（OpenAI / Claude / Gemini / DeepSeek / 豆包 / 通义 / Kimi / GLM / MiniMax / Grok / OpenRouter / 硅基流动 / Groq / 混元 / 千帆 / 星火 / Azure / Ollama）+ 自定义 base_url；可拉取模型列表后多选 |
| 每台坦克一个 MCP | 10 个互相隔离的端点 `/mcp/tank/{1..10}`，各自独立令牌，13 个工具；令牌只能操作自己那台坦克 |
| 脚本实时热更新 | 新脚本先在**隔离进程**试跑 3 帧，通过才原子切换；**失败时旧版本继续跑**，对局不受影响；支持版本历史与回滚 |
| 脚本沙箱 | 独立 Python 子进程 + AST 白名单 + 单帧超时 kill + 崩溃回退上一健康版本 |
| 战场情报 | 自身坐标、附近敌人数、附近子弹数、子弹坐标 + 剩余存活时间、全部敌对目标坐标 |

## 对局规则

| 规则 | 说明 |
| --- | --- |
| 一击必杀 | 子弹碰到坦克立即击毁，不存在"打残" |
| 不复活 | 阵亡后本局不再回到战场 |
| 子弹存活 10 秒 | 到期自动消失；**撞墙反弹**（只反转撞到的那个轴） |
| 开局门禁 | 所有坦克都接入 agent **且**都提交过非默认脚本，才能开打 |
| 结束 | 只剩 1 台存活即结束（胜者 = 存活者）；或 180 秒耗尽（比分数） |
| 计分 | 击杀 +100，命中 +5，助攻 +30，存活每秒 +1 |

## 快速开始

### 依赖

- Rust（stable，1.80+）与 `wasm32-unknown-unknown` 目标
- Python 3.10+（脚本沙箱用）
- [trunk](https://trunkrs.dev/)（前端 WASM 打包）

```bash
rustup target add wasm32-unknown-unknown
# 下载 trunk 放到 tools/trunk.exe
# https://github.com/trunk-rs/trunk/releases
```

### 启动

```bash
# Windows
start.bat

# 或手动
cd crates/web && ../../tools/trunk.exe build --release && cd ../..
cargo run -p tankserver --release
```

打开 <http://localhost:8000>（端口可用 `TANK_PORT` 覆盖）。

### 跑一局

1. 选难度和坦克数 → 点「创建大厅」
2. 把右侧「MCP 接入」里的**端点 + 令牌**发给各 agent
3. 每个 agent 握手接入后，先调用 `submit_script` 提交一份脚本
4. 全部就位 → 点「开始对局」

## 接入 agent

每台坦克的 MCP 端点：`http://localhost:8000/mcp/tank/{n}`（n 从 1 开始），
认证头 `Authorization: Bearer <令牌>`。

**Claude Desktop / Cursor 等 MCP 客户端配置示例**：

```json
{
  "mcpServers": {
    "tank-1": {
      "type": "http",
      "url": "http://localhost:8000/mcp/tank/1",
      "headers": { "Authorization": "Bearer tk_live_1_xxxxxxxx" }
    }
  }
}
```

### 工具清单（13 个）

| 工具 | 作用 |
| --- | --- |
| `get_situation` | 一站式局势：自身坐标、附近敌人/子弹数量与坐标、子弹剩余存活时间、全部敌对目标 |
| `get_self` / `get_enemies` / `get_nearby_enemies` | 自身 / 全部敌人 / 附近敌人 |
| `get_bullets` / `get_nearby_bullets` | 全场子弹 / 附近子弹（含坐标、速度、ttl、是否朝我来） |
| `get_map` / `get_events` / `get_rules` | 地图 / 战报 / 规则与 API 文档 |
| `get_script` / `get_script_versions` | 当前脚本 / 版本历史 |
| `submit_script` | **实时修改本坦克脚本**（走 staging 试跑） |
| `rollback_script` | 回滚到历史版本 |

## 脚本契约

```python
def tick(ctx):
    """每 tick 调用一次（20Hz），返回本帧动作。"""
    return {
        "move": 1,        # -1 后退 / 0 停 / 1 前进
        "turn": -3,       # 车体转向增量（度，-15~15）
        "turret": 45,     # 炮塔绝对朝向（度，0=右，顺时针）
        "fire": True,     # 是否开火（受冷却限制）
    }
```

`ctx` 字段见 `get_rules`。可用内置函数有限（`abs/len/min/max/range/...` + `math` 对象），
**禁止** `import`、`open`、`eval`、`exec`、双下划线属性。

## 架构

```text
crates/
├── core/      仿真内核（纯同步，不依赖异步，可单测可回放）
│   ├── map.rs      难度档 + 种子随机地图
│   ├── world.rs    坦克/子弹/碰撞/计分/tick
│   ├── ctx.rs      脚本可见的只读上下文
│   ├── script.rs   脚本版本仓库 + 热更新语义
│   ├── sandbox.rs  Python 子进程沙箱
│   ├── driver.rs   内置兜底 AI
│   └── rng.rs      SplitMix64（同 seed 必同图）
├── server/    axum + WebSocket + 10 个 MCP 端点 + 模型接入
└── web/       Yew WASM + Canvas 2D
scripts/
├── worker.py       Python 沙箱 worker（AST 白名单）
└── smoke_test.py   端到端冒烟测试
```

**为什么是 Rust 宿主 + Python 脚本**：脚本本体必须是 Python（agent 写 Python 最顺手），
但 PyO3 内嵌**无法 kill 失控线程**，所以用独立子进程 + 行分隔 JSON 管道，
超时直接杀进程，隔离性也更好。

## 测试

```bash
cargo test                      # 内核 18 项 + 沙箱集成 8 项
python scripts/smoke_test.py    # 端到端（需先启动服务）
```

## 当前状态

**已完成**：仿真内核、随机地图、脚本沙箱与热更新、10 个 MCP 端点、
模型接入接口（列表 / 拉模型 / 连通测试 / 绑定）、界面。

**未完成**：
- 内置 Agent Runner —— 目前**没有代码会自动调用 LLM 让它写脚本**，
  需要外置 agent 通过 MCP 驱动，或在界面上手动提交脚本
- 对局状态存在内存，进程重启即丢（SQLite 未接）
- 大地图没有镜头缩放与小地图；编辑器无 Python 高亮
- 无音效、无回放

## 贡献

欢迎提交 Issue 与 Pull Request。改动仿真内核时请附带或更新 `cargo test` 用例；改动 MCP 工具或脚本契约时，请同步更新本文档与 `get_rules` 返回的规则说明。

## 许可证

[MIT](LICENSE)

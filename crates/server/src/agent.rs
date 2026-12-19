//! 内置 Agent（需求 7）：让绑定的模型**真正上场写脚本**。
//!
//! 设计取舍：
//! - **不用 function calling**：18 家服务商的工具调用格式各不相同，兼容成本高且不稳定。
//!   改用「提示词要求输出 ```python 代码块」+ 服务端自己解析，模型覆盖率 100%。
//! - **与外置 Agent 共用同一套提交通道**：都走 `Match::submit_script`，
//!   所以 staging 试跑、失败回退、版本记录一条不落，内置 Agent 没有任何特权。
//! - **两阶段节奏**：大厅阶段先出一版保命脚本（一击必杀规则下不能等），
//!   开打后按间隔持续迭代。
//! - **崩溃不拖累对局**：单次思考失败只记 `last_error`，下轮重试。

use crate::llm::{chat, ChatMsg, Protocol};
use crate::state::Shared;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;



/// 单次思考产出的脚本最多允许多少轮对话（1 = 只要代码，不要解释）。
const MAX_TOKENS: u32 = 4096;
/// 开打后的思考间隔（秒）。一击必杀下不能太慢。
const THINK_INTERVAL_SECS: u64 = 20;
/// 大厅阶段的重试间隔（秒）——等模型出第一版。
const LOBBY_RETRY_SECS: u64 = 8;
/// 单台 Agent 的最大连续失败次数，超过就停手，避免烧钱。
const MAX_CONSECUTIVE_FAILS: u32 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_proto")]
    pub protocol: Protocol,
    pub model: String,
    /// 可选显示名，默认取模型名
    #[serde(default)]
    pub display_name: Option<String>,
}

fn default_proto() -> Protocol {
    Protocol::Openai
}

/// Agent 运行态，挂在槽位上供界面展示。
#[derive(Debug, Clone, Default, Serialize)]
pub struct AgentRuntime {
    /// 是否启用内置 Agent
    pub enabled: bool,
    /// 当前状态：idle / thinking / ok / error
    pub status: String,
    /// 已完成的思考轮次
    pub rounds: u32,
    /// 成功提交的脚本数
    pub submitted: u32,
    /// 连续失败次数
    pub fails: u32,
    /// 最近一次错误
    pub last_error: Option<String>,
    /// 最近一次模型输出的摘要（便于界面看它在想什么）
    pub last_thought: Option<String>,
    /// 最近一次思考耗时（毫秒）
    pub last_latency_ms: u64,
}

/// 绑定内置 Agent 到某台坦克。
#[derive(Debug, Deserialize)]
pub struct BindAgentReq {
    #[serde(flatten)]
    pub config: AgentConfig,
}

// ------------------------------------------------------------------ 提示词

/// 系统提示词（需求 7：主要内容是生成 python 脚本，躲避子弹，消灭敌对小坦克）。
fn system_prompt() -> String {
    format!(
        r#"你是 AI 坦克竞技场里的**坦克驾驶员 AI**。你的唯一任务是写出一个 Python 函数 `tick(ctx)`，
它每帧被调用一次，决定这台坦克怎么走、炮塔朝哪、什么时候开火。

## 对局规则（务必记牢）
- **一击必杀**：任何一发子弹碰到你，你就直接阵亡。不存在「打残」这种状态。
- **不复活**：阵亡后本局不再回来。
- **子弹存活 {ttl} 秒**，撞墙会**反弹**（不是消失）。所以墙后面也不安全。
- 自己的子弹不会打到自己。
- 只剩 1 台存活或时间耗尽即结束。

## 你的目标（按优先级）
1. **活下去** —— 躲避优先级高于一切。任何朝你飞来的子弹都必须先规避。
2. **消灭敌人** —— 炮塔对准敌人并开火。
3. **别闲着** —— 保持移动，不要卡在墙角。

## tick(ctx) 的返回值
返回一个 dict，四个键：
- `move`：-1 后退 / 0 停 / 1 前进
- `turn`：车体转向增量（度），范围 -15 ~ 15
- `turret`：炮塔**绝对**朝向（度），0 = 正右方，顺时针增加
- `fire`：bool，是否开火（有冷却）

## ctx 里有什么
- `ctx['me']`：id, name, x, y, heading(车体朝向), turret, cooldown, radius, speed, alive
- `ctx['enemies']`：全部敌人列表，每项有 x, y, dist, alive
- `ctx['nearby_enemies']`：附近敌人，按 dist 升序
- `ctx['bullets']`：**全场**子弹，每项有 x, y, vx, vy, ttl(剩余 tick), dist, threatening(是否朝你来)
- `ctx['nearby_bullets']`：附近子弹，按 dist 升序
- `ctx['walls']`：墙体矩形 x, y, w, h
- `ctx['map']`：width, height
- `ctx['tick']`、`ctx['time_left']`
- `ctx['memory']`：**跨帧保留的字典**，你可以自由读写，用来存状态（比如上一帧的位置）

## 可用语法（严格限制，超出会被拒绝）
- 只能用：def / if / elif / else / for / while / return / 赋值 / 算术 / 比较 / 布尔运算 / 三元表达式 / 列表推导 / lambda
- 内置函数仅限：abs all any bool dict enumerate float int len list max min pow range reversed round set sorted str sum tuple zip
- 数学用 `math` 对象：math.sin / cos / atan2 / hypot / sqrt / radians / degrees / pi / floor / ceil / fabs
- **禁止**：import 任何模块、open / eval / exec / print、双下划线属性（如 `__class__`）

## 躲子弹的正确做法
判断一发子弹是否威胁你：看它到你的连线方向与它的速度方向是否接近（夹角小）且距离在缩短。
如果威胁，朝**垂直于子弹飞行方向**的一侧移动，而不是顺着或逆着它跑。

## 输出格式（严格遵守）
**只输出一个 ```python 代码块**，里面是完整的脚本，不要任何解释文字、不要多个代码块。
脚本必须包含 `def tick(ctx):`，且所有分支都要 return 一个完整 dict。

示例结构（你可以参考，但请写得更聪明）：
```python
def tick(ctx):
    me = ctx['me']
    mem = ctx['memory']
    # 1) 躲子弹
    # 2) 瞄准开火
    return {{'move': 1, 'turn': 0, 'turret': 0, 'fire': False}}
```
"#,
        ttl = tankcore::BULLET_TTL_SECONDS
    )
}

/// 把当前局势压成给模型的「用户消息」。
fn user_prompt(tank_id: usize, situation: &Value, current_code: &str, last_error: Option<&str>) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "你是 {} 号坦克。现在是第 {} 帧，剩余 {:.0} 秒。\n\n",
        tank_id + 1,
        situation["tick"].as_u64().unwrap_or(0),
        situation["time_left"].as_f64().unwrap_or(0.0)
    ));

    let enemy_count = situation["enemy_count"].as_u64().unwrap_or(0);
    let bullet_count = situation["bullet_count"].as_u64().unwrap_or(0);
    s.push_str(&format!(
        "场上还有 {} 台敌人，{} 发子弹在飞。\n",
        enemy_count, bullet_count
    ));

    if let Some(me) = situation["me"].as_object() {
        s.push_str(&format!(
            "你的位置 ({:.0}, {:.0})，车体朝向 {:.0}°，炮塔朝向 {:.0}°，开火冷却 {} tick。\n",
            me.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
            me.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0),
            me.get("heading").and_then(|v| v.as_f64()).unwrap_or(0.0),
            me.get("turret").and_then(|v| v.as_f64()).unwrap_or(0.0),
            me.get("cooldown").and_then(|v| v.as_u64()).unwrap_or(0),
        ));
    }

    // 最近的几个敌人给坐标，让模型有战场感知
    if let Some(list) = situation["enemies"].as_array() {
        let alive: Vec<&Value> = list.iter().filter(|e| e["alive"] == json!(true)).collect();
        if !alive.is_empty() {
            s.push_str("\n存活敌人（坐标 / 距离）：\n");
            for e in alive.iter().take(8) {
                s.push_str(&format!(
                    "- {} ({:.0}, {:.0}) 距离 {:.0}\n",
                    e["name"].as_str().unwrap_or("?"),
                    e["x"].as_f64().unwrap_or(0.0),
                    e["y"].as_f64().unwrap_or(0.0),
                    e["dist"].as_f64().unwrap_or(0.0),
                ));
            }
        }
    }

    s.push_str(&format!(
        "\n地图尺寸 {}×{}，墙体 {} 块。\n",
        situation["map"]["width"].as_f64().unwrap_or(0.0),
        situation["map"]["height"].as_f64().unwrap_or(0.0),
        situation["walls"].as_array().map(|a| a.len()).unwrap_or(0),
    ));

    if let Some(err) = last_error {
        s.push_str(&format!(
            "\n⚠️ 你上一次提交的脚本被拒了，原因：\n{}\n请针对这个错误修正后重新输出完整脚本。\n",
            err
        ));
    }

    if !current_code.trim().is_empty() {
        // 只给前 200 行，避免上下文爆炸
        let preview: String = current_code.lines().take(200).collect::<Vec<_>>().join("\n");
        s.push_str(&format!(
            "\n当前正在运行的脚本（你可以改进它，或者推翻重写）：\n```python\n{}\n```\n",
            preview
        ));
    }

    s.push_str("\n现在，输出一个**完整的、比当前版本更强**的 `tick(ctx)` 脚本。只输出代码块。");
    s
}

// ------------------------------------------------------------------ 代码块解析

/// 从模型输出里提取 ```python 代码块。
///
/// 模型很爱在代码块前后加解释文字，甚至偶尔用 ```py 或裸 ```，
/// 所以按 fence 逐个找，取第一个能通过静态校验的。
pub fn extract_code(text: &str) -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();

    // 收集所有 fence 内容
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        // 跳过语言标记行
        let body_start = match after.find('\n') {
            Some(i) => i + 1,
            None => break,
        };
        let body = &after[body_start..];
        match body.find("```") {
            Some(end) => {
                candidates.push(body[..end].to_string());
                rest = &body[end + 3..];
            }
            None => {
                // 没闭合的 fence：整段都算
                candidates.push(body.to_string());
                break;
            }
        }
    }

    // 没有 fence：模型直接吐了裸代码
    if candidates.is_empty() && text.contains("def tick") {
        candidates.push(text.to_string());
    }

    // 优先返回看起来最像脚本的
    for c in candidates {
        let t = c.trim();
        if t.contains("def tick") {
            return Some(t.to_string());
        }
    }
    None
}

/// 判断提交失败是不是「限流」造成的。
///
/// 限流是我们自己的 2 秒门禁，模型没写错任何东西——
/// 若把它计入失败次数，Agent 会被误判「连续失败 5 次」而停手（真实踩过这个坑）。
fn is_rate_limited(err: &str) -> bool {
    err.contains("太频繁") || err.contains("不足 2 秒")
}

// ------------------------------------------------------------------ 错误诊断

/// 把 reqwest 的天书错误翻译成人话。
///
/// 裸的 `error sending request for url (...)` 根本看不出是 key 错了、
/// 地址写错了还是断网了——用户只会一脸问号。
fn explain_llm_error(raw: &str, cfg: &AgentConfig) -> String {
    let base = format!("调用模型 {} 失败：", cfg.model);
    let lower = raw.to_lowercase();

    if lower.contains("error sending request") || lower.contains("connect") {
        format!(
            "{}连不上 {}。请检查 base_url 是否正确、网络是否可达（本地服务要确认已启动）。原始错误：{}",
            base, cfg.base_url, raw
        )
    } else if lower.contains("401") || lower.contains("unauthorized") {
        format!(
            "{}API Key 被拒绝（401）。请确认 key 有效且与该服务商匹配。",
            base
        )
    } else if lower.contains("403") || lower.contains("forbidden") {
        format!("{}无权限（403）。key 可能没有该模型的访问权限。", base)
    } else if lower.contains("404") || lower.contains("not found") {
        format!(
            "{}接口或模型不存在（404）。请确认 base_url 结尾是否正确、模型名 `{}` 是否拼对。",
            base, cfg.model
        )
    } else if lower.contains("429") || lower.contains("rate") {
        format!("{}触发限流（429）。请稍后重试或换用其他模型。", base)
    } else if lower.contains("timeout") || lower.contains("timed out") {
        format!("{}请求超时。模型思考超过 120 秒，或网络过慢。", base)
    } else {
        format!("{}{}", base, raw)
    }
}

// ------------------------------------------------------------------ 思考一轮

struct ThinkResult {
    code: Option<String>,
    thought: String,
    latency_ms: u64,
}

/// 让模型思考一轮，返回要提交的脚本。
async fn think_once(
    state: &Shared,
    tank_id: usize,
    cfg: &AgentConfig,
    last_error: Option<String>,
) -> Result<ThinkResult, String> {
    // 取局势与当前脚本（持锁时间极短）
    let (situation, current_code) = {
        let guard = state.game();
        let m = guard.as_ref().ok_or_else(|| "尚未创建大厅".to_string())?;
        if tank_id >= m.slots.len() {
            return Err("坦克不存在".into());
        }
        if !m.world.tanks[tank_id].alive && m.started {
            return Err("本坦克已阵亡".into());
        }
        let ctx = tankcore::build_ctx(&m.world, tank_id, &json!({}));
        let code = m.slots[tank_id]
            .registry
            .active_code()
            .unwrap_or("")
            .to_string();
        (ctx, code)
    };

    let messages = vec![
        ChatMsg {
            role: "system".into(),
            content: system_prompt(),
        },
        ChatMsg {
            role: "user".into(),
            content: user_prompt(tank_id, &situation, &current_code, last_error.as_deref()),
        },
    ];

    let started = std::time::Instant::now();
    let text = match chat(
        &cfg.base_url,
        &cfg.api_key,
        cfg.protocol,
        &cfg.model,
        &messages,
        MAX_TOKENS,
    )
    .await
    {
        Ok(t) => t,
        Err(e) => return Err(explain_llm_error(&e, cfg)),
    };
    let latency_ms = started.elapsed().as_millis() as u64;

    let code = extract_code(&text);
    // 留一段摘要给界面
    let thought: String = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with("```"))
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(240)
        .collect();

    Ok(ThinkResult {
        code,
        thought,
        latency_ms,
    })
}

// ------------------------------------------------------------------ 主循环

/// 启动某台坦克的内置 Agent 循环。
///
/// 用 `AgentHandle` 记录当前循环的取消令牌：重新绑定时先取消旧循环，
/// 否则新旧两个循环会同时操作同一台坦克（日志里表现为交替成功/失败）。
pub fn spawn_agent(state: Shared, tank_id: usize, cfg: AgentConfig) {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut guard = state.game();
        if let Some(m) = guard.as_mut() {
            if let Some(slot) = m.slots.get_mut(tank_id) {
                // 取消上一任循环
                if let Some(old) = slot.agent_cancel.replace(cancel.clone()) {
                    old.store(true, Ordering::SeqCst);
                }
            }
        }
    }
    tokio::spawn(async move {
        agent_loop(state, tank_id, cfg, cancel).await;
    });
}

async fn agent_loop(state: Shared, tank_id: usize, cfg: AgentConfig, cancel: Arc<AtomicBool>) {
    let mut last_error: Option<String> = None;
    let mut fails: u32 = 0;

    loop {
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        // 检查是否被停用 / 对局是否结束 / 坦克是否阵亡
        let (should_run, started) = {
            let guard = state.game();
            match guard.as_ref() {
                Some(m) if tank_id < m.slots.len() => {
                    let rt = &m.slots[tank_id].agent;
                    let alive = m.world.tanks[tank_id].alive;
                    (
                        rt.enabled && !m.world.finished && (alive || !m.started),
                        m.started,
                    )
                }
                _ => (false, false),
            }
        };
        if !should_run {
            return;
        }

        set_status(&state, tank_id, "thinking", None);

        match think_once(&state, tank_id, &cfg, last_error.clone()).await {
            Ok(res) => {
                fails = 0;
                update_runtime(&state, tank_id, |rt| {
                    rt.last_thought = Some(res.thought.clone());
                    rt.last_latency_ms = res.latency_ms;
                    rt.rounds += 1;
                    rt.last_error = None;
                });

                match res.code {
                    Some(code) => {
                        // 提交走和 MCP 完全相同的通道
                        let submit = submit(&state, tank_id, code, &cfg.model).await;
                        match submit {
                            Ok(v) => {
                                last_error = None;
                                update_runtime(&state, tank_id, |rt| {
                                    rt.submitted += 1;
                                    rt.status = "ok".into();
                                });
                                tracing::info!(
                                    tank = tank_id + 1,
                                    model = %cfg.model,
                                    version = v,
                                    latency_ms = res.latency_ms,
                                    "内置 Agent 提交脚本成功"
                                );
                            }
                            Err(e) => {
                                // 脚本被拒：把原因喂回给模型下一轮修正。
                                // 但「提交太频繁」是我们自己的限流，不是模型写错了，
                                // 不该计入失败次数、更不该烧掉重试额度。
                                let rate_limited = is_rate_limited(&e);
                                if rate_limited {
                                    update_runtime(&state, tank_id, |rt| {
                                        rt.status = "ok".into();
                                    });
                                    tracing::debug!(tank = tank_id + 1, "提交被限流，跳过本轮");
                                } else {
                                    last_error = Some(e.clone());
                                    update_runtime(&state, tank_id, |rt| {
                                        rt.status = "error".into();
                                        rt.last_error = Some(e.clone());
                                    });
                                    tracing::warn!(
                                        tank = tank_id + 1,
                                        error = %e,
                                        "内置 Agent 脚本被拒，旧版本继续运行"
                                    );
                                }
                            }
                        }
                    }
                    None => {
                        let msg = "模型没有输出可用的 ```python 代码块".to_string();
                        last_error = Some(msg.clone());
                        fails += 1;
                        update_runtime(&state, tank_id, |rt| {
                            rt.status = "error".into();
                            rt.last_error = Some(msg.clone());
                            rt.fails = fails;
                        });
                    }
                }
            }
            Err(e) => {
                fails += 1;
                update_runtime(&state, tank_id, |rt| {
                    rt.status = "error".into();
                    rt.last_error = Some(e.clone());
                    rt.fails = fails;
                });
                tracing::warn!(tank = tank_id + 1, error = %e, "内置 Agent 思考失败");
            }
        }

        if fails >= MAX_CONSECUTIVE_FAILS {
            update_runtime(&state, tank_id, |rt| {
                rt.status = "error".into();
                rt.last_error = Some(format!(
                    "连续失败 {} 次，已停止以免继续消耗额度",
                    MAX_CONSECUTIVE_FAILS
                ));
            });
            return;
        }

        // 大厅阶段等第一版脚本要急一点；开打后按正常节奏。
        // 分片 sleep：否则 20 秒的整段等待里循环被杀不掉，重新绑定时新旧循环会并存。
        let wait = if started {
            THINK_INTERVAL_SECS
        } else {
            LOBBY_RETRY_SECS
        };
        for _ in 0..wait {
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
    }
}

/// 提交脚本。走 spawn_blocking，因为 staging 试跑要起 Python 子进程。
async fn submit(state: &Shared, tank_id: usize, code: String, model: &str) -> Result<u32, String> {
    let st = state.clone();
    let python = st.python.clone();
    let worker = st.worker_path.clone();
    let model = model.to_string();
    let note = format!("内置 Agent（{}）", model);

    let result = tokio::task::spawn_blocking(move || {
        let mut guard = st.game();
        let m = guard.as_mut().ok_or_else(|| "尚未创建大厅".to_string())?;
        m.submit_script(
            tank_id,
            code,
            format!("agent:{}", model),
            note,
            &python,
            &worker,
        )
    })
    .await;

    match result {
        Ok(r) => r,
        Err(e) => Err(format!("提交任务失败: {}", e)),
    }
}

fn set_status(state: &Shared, tank_id: usize, status: &str, err: Option<String>) {
    update_runtime(state, tank_id, |rt| {
        rt.status = status.to_string();
        if err.is_some() {
            rt.last_error = err;
        }
    });
}

fn update_runtime(state: &Shared, tank_id: usize, f: impl FnOnce(&mut AgentRuntime)) {
    let mut guard = state.game();
    if let Some(m) = guard.as_mut() {
        if let Some(slot) = m.slots.get_mut(tank_id) {
            f(&mut slot.agent);
        }
    }
}

// ------------------------------------------------------------------ 单次触发（调试/手动）

/// 手动触发一轮思考（不等循环）。
pub async fn think_now(
    state: &Shared,
    tank_id: usize,
    cfg: &AgentConfig,
) -> Result<Value, String> {
    let res = think_once(state, tank_id, cfg, None).await?;
    let Some(code) = res.code else {
        return Err("模型没有输出可用的 ```python 代码块".into());
    };
    let v = submit(state, tank_id, code, &cfg.model).await?;
    Ok(json!({
        "ok": true,
        "version": v,
        "latency_ms": res.latency_ms,
        "thought": res.thought,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_python_fenced_block() {
        let text = "好的，这是我的脚本：\n```python\ndef tick(ctx):\n    return {}\n```\n希望有用。";
        let code = extract_code(text).expect("应提取到代码");
        assert!(code.contains("def tick"));
        assert!(!code.contains("```"));
        assert!(!code.contains("好的"));
    }

    #[test]
    fn handles_bare_fence_and_py_tag() {
        for tag in ["```", "```py", "```python"] {
            let text = format!("{}\ndef tick(ctx):\n    return {{}}\n```", tag);
            let code = extract_code(&text).unwrap_or_else(|| panic!("{} 应能提取", tag));
            assert!(code.contains("def tick"), "tag={}", tag);
        }
    }

    #[test]
    fn handles_unclosed_fence() {
        let text = "```python\ndef tick(ctx):\n    return {'move': 1}";
        let code = extract_code(text).expect("未闭合的 fence 也应提取");
        assert!(code.contains("def tick"));
    }

    #[test]
    fn falls_back_to_bare_code() {
        let text = "def tick(ctx):\n    return {'move': 1, 'turn': 0, 'turret': 0, 'fire': False}";
        let code = extract_code(text).expect("裸代码应提取");
        assert!(code.contains("def tick"));
    }

    #[test]
    fn rejects_output_without_tick() {
        assert!(extract_code("抱歉，我无法完成这个任务。").is_none());
        assert!(extract_code("```python\nprint('hi')\n```").is_none());
    }

    /// 多个代码块时，应取第一个含 def tick 的，而不是前面解释用的片段
    #[test]
    fn picks_first_block_containing_tick() {
        let text = "```python\nimport os\n```\n\n真正的脚本：\n```python\ndef tick(ctx):\n    return {}\n```";
        let code = extract_code(text).expect("应提取");
        assert!(code.contains("def tick"));
        assert!(!code.contains("import os"));
    }

    /// 提示词必须包含规则要点与语法限制，缺一条模型就会写违规代码
    #[test]
    fn system_prompt_covers_critical_rules() {
        let p = system_prompt();
        for kw in [
            "一击必杀",
            "不复活",
            "反弹",
            "def tick",
            "ctx['memory']",
            "禁止",
            "import",
            "math",
            "```python",
        ] {
            assert!(p.contains(kw), "系统提示词缺少关键内容: {}", kw);
        }
    }

    /// 上下文必须带坐标与敌人信息，否则模型写不出有针对性的脚本
    #[test]
    fn user_prompt_includes_situation() {
        let situation = json!({
            "tick": 100,
            "time_left": 120.5,
            "enemy_count": 3,
            "bullet_count": 5,
            "me": {"x": 100.0, "y": 200.0, "heading": 45.0, "turret": 90.0, "cooldown": 10},
            "enemies": [{"name": "gpt-5", "x": 500.0, "y": 300.0, "dist": 412.0, "alive": true}],
            "map": {"width": 1800.0, "height": 1150.0},
            "walls": [{}, {}, {}],
        });
        let p = user_prompt(0, &situation, "def tick(ctx): pass", None);
        assert!(p.contains("1 号坦克"));
        assert!(p.contains("gpt-5"));
        assert!(p.contains("1800"));
        assert!(p.contains("def tick"), "应带上当前脚本供模型参考");
    }

    /// 上次被拒的原因必须回喂给模型，否则它会一直重复同一个错误
    #[test]
    fn user_prompt_feeds_back_rejection_reason() {
        let situation =
            json!({"tick": 1, "time_left": 100.0, "me": {}, "enemies": [], "map": {}, "walls": []});
        let p = user_prompt(0, &situation, "", Some("禁止 import"));
        assert!(p.contains("被拒"));
        assert!(p.contains("禁止 import"));
    }

    fn cfg() -> AgentConfig {
        AgentConfig {
            base_url: "https://api.example.com/v1".into(),
            api_key: "k".into(),
            protocol: Protocol::Openai,
            model: "some-model".into(),
            display_name: None,
        }
    }

    /// 错误信息必须说人话：指出是网络、key、模型名还是限流
    #[test]
    fn llm_errors_are_explained_in_plain_language() {
        let c = cfg();
        let cases = [
            ("error sending request for url (http://x)", "连不上"),
            ("上游返回 401 Unauthorized", "API Key 被拒绝"),
            ("上游返回 403 Forbidden", "无权限"),
            ("上游返回 404 Not Found", "模型不存在"),
            ("上游返回 429 Too Many Requests", "限流"),
            ("operation timed out", "超时"),
        ];
        for (raw, expect) in cases {
            let msg = explain_llm_error(raw, &c);
            assert!(msg.contains(expect), "原始={} 应提示「{}」，实际={}", raw, expect, msg);
            assert!(msg.contains(&c.model), "错误信息应带上模型名: {}", msg);
        }
    }

    /// 未知错误不能吞掉原文，否则出问题没法排查
    #[test]
    fn unknown_llm_error_keeps_original() {
        let msg = explain_llm_error("上游返回 500：internal boom", &cfg());
        assert!(msg.contains("500"));
        assert!(msg.contains("internal boom"));
    }

    /// 限流是我们自己的门禁，不是模型写错了——不能算作失败、不能烧重试额度。
    /// 曾经因为这个 bug，Agent 被误判「连续失败 5 次」而停手。
    #[test]
    fn rate_limit_is_not_counted_as_failure() {
        for e in ["提交太频繁，距上次提交不足 2 秒", "提交太频繁"] {
            assert!(is_rate_limited(e), "应识别为限流: {}", e);
        }
        for e in ["脚本包含被禁止的内容：`import`", "试跑第 1 帧失败", "staging worker 启动失败"] {
            assert!(!is_rate_limited(e), "不应识别为限流: {}", e);
        }
    }
}

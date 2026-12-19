//! 对局状态、脚本提交（含 staging 试跑）、主循环。

use serde::Serialize;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tankcore::sandbox::Sandbox;
use tankcore::{
    build_ctx, driver::autopilot, rng::Rng, Difficulty, ScriptRegistry, World, BUILTIN_SCRIPT,
    TICK_RATE,
};
use tokio::sync::broadcast;

/// 新脚本必须连续试跑成功的帧数。
const STAGING_TICKS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverKind {
    /// Python 脚本驱动
    Script,
    /// 内置兜底 AI（Rust）
    Autopilot,
}

#[derive(Serialize)]
pub struct TankSlot {
    pub id: usize,
    pub name: String,
    pub driver: DriverKind,
    /// 绑定的模型，格式 `provider/model`；未绑定为 None
    pub model: Option<String>,
    /// 本槽位的 MCP 令牌
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub active_version: u32,
    pub last_error: Option<String>,
    /// 是否已有 agent 通过 MCP 握手接入本槽位
    pub agent_connected: bool,
    /// agent 自报名称（MCP clientInfo.name）
    pub agent_name: Option<String>,
    /// 握手时间（Unix 秒）
    pub agent_connected_at: u64,
    /// 内置 Agent 配置（含密钥，**不序列化给前端**）
    #[serde(skip)]
    pub agent_config: Option<crate::agent::AgentConfig>,
    /// 内置 Agent 运行态（序列化给前端展示）
    pub agent: crate::agent::AgentRuntime,
    /// 内置 Agent 循环的取消令牌：重新绑定时用它停掉上一任循环，
    /// 否则新旧两个循环会同时操作同一台坦克。
    #[serde(skip)]
    pub agent_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    #[serde(skip)]
    pub registry: ScriptRegistry,
    #[serde(skip)]
    pub sandbox: Option<Sandbox>,
}

pub struct Match {
    pub world: World,
    pub slots: Vec<TankSlot>,
    pub paused: bool,
    /// 大厅阶段为 false；**所有坦克接入 agent 后**才能置 true 开打
    pub started: bool,
    pub seed: u64,
    pub difficulty: Difficulty,
    /// 最近战报（供 MCP get_events 与界面事件流使用）。
    pub event_log: std::collections::VecDeque<tankcore::GameEvent>,
}

impl Match {
    /// 尚未接入 agent 的坦克编号
    pub fn unconnected(&self) -> Vec<usize> {
        self.slots
            .iter()
            .filter(|s| !s.agent_connected)
            .map(|s| s.id)
            .collect()
    }

    /// 还没提交「非默认脚本」的坦克编号。
    /// 按**内容**比对：提交一份和内置示例一字不差的脚本不算数。
    pub fn without_custom_script(&self) -> Vec<usize> {
        self.slots
            .iter()
            .filter(|s| {
                !matches!(s.registry.active_code(), Some(code) if code != BUILTIN_SCRIPT)
            })
            .map(|s| s.id)
            .collect()
    }

    pub fn can_start(&self) -> bool {
        !self.slots.is_empty()
            && self.slots.iter().all(|s| s.agent_connected)
            && self.without_custom_script().is_empty()
    }

    /// 开打。**必须所有坦克都接入 agent 且都交过非默认脚本**（用户需求）。
    pub fn start(&mut self) -> Result<(), String> {
        if self.started {
            return Err("对局已经开始".into());
        }
        let unconnected = self.unconnected();
        if !unconnected.is_empty() {
            let names: Vec<String> = unconnected.iter().map(|&i| format!("{}号", i + 1)).collect();
            return Err(format!(
                "还有 {} 台坦克未接入 agent：{}。",
                unconnected.len(),
                names.join("、")
            ));
        }
        let no_script = self.without_custom_script();
        if !no_script.is_empty() {
            let names: Vec<String> = no_script.iter().map(|&i| format!("{}号", i + 1)).collect();
            return Err(format!(
                "还有 {} 台坦克未提交脚本（当前仍是默认示例脚本）：{}。请让 agent 先调用 submit_script。",
                no_script.len(),
                names.join("、")
            ));
        }
        self.started = true;
        Ok(())
    }

    /// agent 握手成功。坦克显示名改为模型名（需求：接入 agent 的坦克显示为模型名称）。
    pub fn mark_agent_connected(&mut self, tank_id: usize, agent_name: String) {
        let Some(slot) = self.slots.get_mut(tank_id) else {
            return;
        };
        slot.agent_connected = true;
        slot.agent_name = Some(agent_name.clone());
        slot.agent_connected_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.apply_display_name(tank_id, &agent_name);
    }

    /// 显示名优先级：绑定的模型 > agent 自报名称
    fn apply_display_name(&mut self, tank_id: usize, agent_name: &str) {
        let Some(slot) = self.slots.get_mut(tank_id) else {
            return;
        };
        let display = match slot.model.as_deref() {
            Some(m) => m.rsplit('/').next().unwrap_or(m).to_string(),
            None => agent_name.to_string(),
        };
        slot.name = display.clone();
        if let Some(t) = self.world.tanks.get_mut(tank_id) {
            t.name = display;
        }
    }
    /// 绑定内置 Agent。
    ///
    /// **绑定即视为「已接入」**：内置 Agent 不走 MCP 握手，但它是真正的 agent，
    /// 不该被 `agent_connected` 门禁拦在门外。
    pub fn bind_agent(&mut self, tank_id: usize, cfg: crate::agent::AgentConfig) -> Result<(), String> {
        if tank_id >= self.slots.len() {
            return Err("坦克不存在".into());
        }
        let model = cfg.model.clone();
        let display = cfg
            .display_name
            .clone()
            .unwrap_or_else(|| model.rsplit('/').next().unwrap_or(&model).to_string());

        let slot = &mut self.slots[tank_id];
        slot.model = Some(model.clone());
        slot.agent_config = Some(cfg);
        slot.agent.enabled = true;
        slot.agent.status = "idle".into();
        slot.agent.last_error = None;
        slot.agent.fails = 0;

        // 复用 MCP 那套显示名逻辑
        slot.name = display.clone();
        if let Some(t) = self.world.tanks.get_mut(tank_id) {
            t.name = display;
        }
        self.mark_agent_connected(tank_id, format!("内置:{}", model));
        Ok(())
    }

    /// 停用内置 Agent（不影响已接入状态，脚本继续跑）。
    pub fn disable_agent(&mut self, tank_id: usize) -> Result<(), String> {
        let slot = self.slots.get_mut(tank_id).ok_or_else(|| "坦克不存在".to_string())?;
        slot.agent.enabled = false;
        slot.agent.status = "idle".into();
        // 真正终止后台循环：只置 enabled 的话，正在 sleep 的那一轮醒来还会再想一次。
        if let Some(c) = slot.agent_cancel.take() {
            c.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(())
    }

    /// 终止所有内置 Agent 后台循环（新建大厅 / 停止对局时调用）。
    pub fn cancel_all_agents(&mut self) {
        for slot in &mut self.slots {
            if let Some(c) = slot.agent_cancel.take() {
                c.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            slot.agent.enabled = false;
        }
    }

    pub fn new(
        seed: u64,
        difficulty: Difficulty,
        tank_count: usize,
        python: &str,
        worker_path: &str,
    ) -> Match {
        let count = tank_count.clamp(1, 10);
        let world = World::new(seed, difficulty, count);
        let mut slots = Vec::with_capacity(count);
        for i in 0..count {
            let mut registry = ScriptRegistry::new();
            let mut sandbox = Sandbox::spawn(python, worker_path).ok();
            let mut last_error = None;
            let loaded = match sandbox.as_mut() {
                Some(sb) => match sb.load(BUILTIN_SCRIPT) {
                    Ok(()) => {
                        registry.record_applied(
                            BUILTIN_SCRIPT.to_string(),
                            "builtin".into(),
                            "内置示例脚本".into(),
                        );
                        true
                    }
                    Err(e) => {
                        last_error = Some(format!("内置脚本加载失败: {}", e));
                        false
                    }
                },
                None => {
                    last_error = Some("Python worker 启动失败".into());
                    false
                }
            };
            if !loaded {
                sandbox = None;
            }
            slots.push(TankSlot {
                id: i,
                name: world.tanks[i].name.clone(),
                driver: if loaded {
                    DriverKind::Script
                } else {
                    DriverKind::Autopilot
                },
                model: None,
                token: Some(new_token(i, seed)),
                active_version: registry.active_version(),
                last_error,
                agent_connected: false,
                agent_name: None,
                agent_connected_at: 0,
                agent_config: None,
                agent: crate::agent::AgentRuntime::default(),
                agent_cancel: None,
                registry,
                sandbox,
            });
        }
        Match {
            world,
            slots,
            paused: false,
            started: false,
            seed,
            difficulty,
            event_log: std::collections::VecDeque::with_capacity(256),
        }
    }

    /// 提交新脚本。**只有通过 staging 试跑才切换生效版本**，
    /// 失败时旧版本继续跑（需求 4）。
    pub fn submit_script(
        &mut self,
        tank_id: usize,
        code: String,
        author: String,
        note: String,
        python: &str,
        worker_path: &str,
    ) -> Result<u32, String> {
        if tank_id >= self.slots.len() {
            return Err("坦克不存在".into());
        }
        let slot = &mut self.slots[tank_id];
        if let Err(e) = slot.registry.check_rate() {
            return Err(e);
        }

        let fail = |slot: &mut TankSlot, code: String, author: String, note: String, err: String| {
            slot.last_error = Some(err.clone());
            slot.registry.record_rejected(code, author, note, err.clone());
            err
        };

        // ---- staging：独立 worker 加载 + 连续试跑，正式 worker 完全不受影响 ----
        let ctx = build_ctx(&self.world, tank_id, &json!({}));
        let mut staging = match Sandbox::spawn(python, worker_path) {
            Ok(s) => s,
            Err(e) => {
                return Err(fail(
                    slot,
                    code,
                    author,
                    note,
                    format!("staging worker 启动失败: {}", e),
                ))
            }
        };
        if let Err(e) = staging.load(&code) {
            return Err(fail(slot, code, author, note, e));
        }
        for i in 0..STAGING_TICKS {
            if let Err(e) = staging.tick(&ctx) {
                return Err(fail(
                    slot,
                    code,
                    author,
                    note,
                    format!("试跑第 {} 帧失败: {}", i + 1, e),
                ));
            }
        }
        drop(staging);

        // ---- 切换：正式 worker 加载新脚本 ----
        if slot.sandbox.is_none() {
            match Sandbox::spawn(python, worker_path) {
                Ok(sb) => slot.sandbox = Some(sb),
                Err(e) => {
                    return Err(fail(slot, code, author, note, format!("worker 启动失败: {}", e)))
                }
            }
        }
        let sb = slot.sandbox.as_mut().unwrap();
        if let Err(e) = sb.load(&code) {
            // 正式 worker 加载失败时它仍持有旧脚本，对局不受影响
            return Err(fail(slot, code, author, note, e));
        }
        slot.driver = DriverKind::Script;
        slot.last_error = None;
        let v = slot.registry.record_applied(code, author, note);
        slot.active_version = v;
        Ok(v)
    }

    pub fn rollback_script(
        &mut self,
        tank_id: usize,
        version: u32,
        python: &str,
        worker_path: &str,
    ) -> Result<(), String> {
        if tank_id >= self.slots.len() {
            return Err("坦克不存在".into());
        }
        let slot = &mut self.slots[tank_id];
        let code = slot
            .registry
            .get(version)
            .map(|v| v.code.clone())
            .ok_or_else(|| format!("版本 v{} 不存在", version))?;
        slot.registry.rollback(version)?;
        if slot.sandbox.is_none() {
            slot.sandbox = Sandbox::spawn(python, worker_path).ok();
        }
        if let Some(sb) = slot.sandbox.as_mut() {
            sb.load(&code)?;
        }
        slot.active_version = version;
        slot.last_error = None;
        Ok(())
    }

    /// 推进一帧：取脚本动作 → 兜底 → world.step()
    pub fn step(&mut self) {
        let n = self.slots.len();
        for i in 0..n {
            let ctx = build_ctx(&self.world, i, &json!({}));
            let slot = &mut self.slots[i];
            let action = match slot.driver {
                DriverKind::Script => match slot.sandbox.as_mut() {
                    Some(sb) => match sb.tick(&ctx) {
                        Ok(a) => a,
                        Err(e) => {
                            slot.last_error = Some(e);
                            // 崩溃/超时：回退到上一个健康版本
                            if let Some(good) = slot.registry.last_good_code().map(|s| s.to_string())
                            {
                                if sb.recover(&good).is_ok() {
                                    slot.active_version = slot.registry.last_good_version();
                                    slot.registry.fallback_to_last_good();
                                } else {
                                    slot.driver = DriverKind::Autopilot;
                                }
                            } else {
                                slot.driver = DriverKind::Autopilot;
                            }
                            autopilot(&self.world, i)
                        }
                    },
                    None => {
                        slot.driver = DriverKind::Autopilot;
                        autopilot(&self.world, i)
                    }
                },
                DriverKind::Autopilot => autopilot(&self.world, i),
            };
            self.world.set_action(i, action);
        }
        self.world.step();
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let events = self.world.events.clone();
        let tanks: Vec<_> = self
            .world
            .tanks
            .iter()
            .map(|t| {
                let slot = &self.slots[t.id];
                json!({
                    "id": t.id,
                    "name": t.name,
                    "color": t.color,
                    "x": t.x,
                    "y": t.y,
                    "heading": t.heading,
                    "turret": t.turret,
                    "alive": t.alive,
                    "cooldown": t.cooldown,
                    "stats": t.stats,
                    "driver": slot.driver,
                    "model": slot.model,
                    "active_version": slot.active_version,
                    "last_error": slot.last_error,
                    "agent_connected": slot.agent_connected,
                    "agent_name": slot.agent_name,
                    "agent": slot.agent,
                    "builtin_agent": slot.agent_config.is_some(),
                })
            })
            .collect();
        json!({
            "type": "snapshot",
            "tick": self.world.tick,
            "time_left": self.world.time_left(),
            "finished": self.world.finished,
            "paused": self.paused,
            "started": self.started,
            "can_start": self.can_start(),
            "unconnected": self.unconnected(),
            "without_custom_script": self.without_custom_script(),
            "seed": self.seed,
            "difficulty": self.difficulty,
            "tick_rate": TICK_RATE,
            "tanks": tanks,
            "bullets": self.world.bullets,
            "events": events,
            "recent_events": self.event_log.iter().cloned().collect::<Vec<_>>(),
            "leaderboard": self.world.leaderboard(),
        })
    }

    pub fn map_json(&self) -> serde_json::Value {
        json!({
            "seed": self.seed,
            "difficulty": self.difficulty,
            "width": self.world.map.width,
            "height": self.world.map.height,
            "cell": self.world.map.cell,
            "cols": self.world.map.cols,
            "rows": self.world.map.rows,
            "walls": self.world.map.walls,
            "spawns": self.world.map.spawns,
        })
    }
}

pub struct AppState {
    pub game: Mutex<Option<Match>>,
    pub tx: broadcast::Sender<String>,
    pub python: String,
    pub worker_path: String,
}

impl AppState {
    /// 取对局锁。
    ///
    /// **不要用 `lock().unwrap()`**：任何一处持锁 panic 都会毒化 Mutex，
    /// 之后每个 handler / MCP 工具都会连环 panic，服务直接报废。
    /// 这里从毒化中恢复，宁可拿到可能不一致的状态，也不要整体雪崩。
    pub fn game(&self) -> std::sync::MutexGuard<'_, Option<Match>> {
        self.game.lock().unwrap_or_else(|e| {
            tracing::error!("对局锁已毒化（此前有线程 panic），继续运行");
            e.into_inner()
        })
    }
}

pub type Shared = Arc<AppState>;

pub fn new_token(slot: usize, seed: u64) -> String {
    let mut rng = Rng::new(
        seed ^ (slot as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0),
    );
    let mut hex = String::new();
    for _ in 0..4 {
        hex.push_str(&format!("{:016x}", rng.next_u64()));
    }
    format!("tk_live_{}_{}", slot + 1, &hex[..40])
}

/// 主循环：固定 20Hz。
pub fn run_loop(state: Shared) {
    let period = Duration::from_millis(1000 / TICK_RATE as u64);
    let mut next = Instant::now();
    loop {
        next += period;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }

        let mut guard = state.game();
        let Some(m) = guard.as_mut() else {
            continue;
        };
        // 大厅阶段（未开打）不推进仿真
        if !m.started || m.paused || m.world.finished {
            continue;
        }
        // 主循环是整个对局的心脏：这里 panic 会让对局直接冻结。
        // 脚本与 MCP 都是外部输入，兜住 panic 继续跑，而不是整局报废。
        let stepped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| m.step()));
        if stepped.is_err() {
            tracing::error!("tick 推进时 panic，已跳过本帧");
            continue;
        }
        let events = m.world.drain_events();
        for e in &events {
            m.event_log.push_back(e.clone());
            if m.event_log.len() > 200 {
                m.event_log.pop_front();
            }
        }
        let mut snap = m.snapshot();
        snap["events"] = serde_json::to_value(&events).unwrap_or(json!([]));
        drop(guard);

        let _ = state.tx.send(snap.to_string());
    }
}

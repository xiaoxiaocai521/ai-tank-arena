//! 每台坦克一个独立 MCP Server（需求 5、6）。
//!
//! - 10 个端点：`/mcp/tank/{1..10}`，各自独立 token，只允许操作自己那台坦克。
//! - 工具集覆盖：自身坐标、附近敌人数、附近子弹数、子弹坐标 + 存活时间、
//!   全部敌对目标坐标、实时提交/回滚脚本。

use crate::state::Shared;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use rmcp::handler::server::{tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{InitializeRequestParams, InitializeResult, ServerCapabilities, ServerConfig};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{schemars, tool, tool_handler, tool_router, ErrorData as McpError, ServerHandler};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use tankcore::{build_ctx, NEARBY_RADIUS};

pub const MAX_TANKS: usize = 10;

pub fn endpoint_for(tank_id: usize) -> String {
    format!("/mcp/tank/{}", tank_id + 1)
}

// ------------------------------------------------------------------ 参数

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RadiusArg {
    /// 判定半径（像素），不填默认 320
    pub radius: Option<f32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SubmitArg {
    /// 完整的 Python 脚本，必须定义 tick(ctx)
    pub code: String,
    /// 本次修改说明
    pub note: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RollbackArg {
    pub version: u32,
}

// ------------------------------------------------------------------ 服务

#[derive(Clone)]
pub struct TankMcp {
    tank_id: usize,
    state: Shared,
    tool_router: ToolRouter<TankMcp>,
}

impl TankMcp {
    pub fn new(tank_id: usize, state: Shared) -> Self {
        TankMcp {
            tank_id,
            state,
            tool_router: Self::tool_router(),
        }
    }

    fn with_world<T>(&self, f: impl FnOnce(&crate::state::Match) -> T) -> Result<T, String> {
        let guard = self.state.game();
        let m = guard.as_ref().ok_or_else(|| "尚未开局".to_string())?;
        if self.tank_id >= m.slots.len() {
            return Err("本槽位未启用".into());
        }
        Ok(f(m))
    }

    fn ctx(&self) -> Result<Value, String> {
        self.with_world(|m| build_ctx(&m.world, self.tank_id, &json!({})))
    }

    fn ok(v: Value) -> String {
        v.to_string()
    }

    fn fail(msg: impl Into<String>) -> String {
        json!({"ok": false, "error": msg.into()}).to_string()
    }
}

#[tool_router]
impl TankMcp {
    /// 一站式局势：自身坐标、附近几个人、附近多少子弹、子弹坐标与存活时间、全部敌对目标坐标。
    #[tool(
        name = "get_situation",
        description = "获取当前完整局势：自身坐标/朝向/血量、附近敌人数量与坐标、附近子弹数量与坐标、每发子弹的剩余存活时间、全部敌对目标坐标。建议每次决策前先调用。"
    )]
    fn get_situation(&self) -> String {
        match self.ctx() {
            Ok(c) => Self::ok(json!({
                "ok": true,
                "tank_id": self.tank_id,
                "tick": c["tick"],
                "time_left": c["time_left"],
                "me": c["me"],
                "nearby_enemy_count": c["nearby_enemy_count"],
                "nearby_enemies": c["nearby_enemies"],
                "nearby_bullet_count": c["nearby_bullet_count"],
                "nearby_bullets": c["nearby_bullets"],
                "enemy_count": c["enemy_count"],
                "enemies": c["enemies"],
                "bullet_count": c["bullet_count"],
                "bullets": c["bullets"],
                "nearby_radius": NEARBY_RADIUS,
                "map": c["map"],
            })),
            Err(e) => Self::fail(e),
        }
    }

    #[tool(name = "get_self", description = "获取自身详细状态：坐标、朝向、炮塔朝向、血量、冷却。")]
    fn get_self(&self) -> String {
        match self.ctx() {
            Ok(c) => Self::ok(json!({"ok": true, "me": c["me"]})),
            Err(e) => Self::fail(e),
        }
    }

    #[tool(name = "get_enemies", description = "获取全部敌对目标的坐标与状态（含阵亡标记）。")]
    fn get_enemies(&self) -> String {
        match self.ctx() {
            Ok(c) => Self::ok(json!({
                "ok": true,
                "enemy_count": c["enemy_count"],
                "enemies": c["enemies"],
            })),
            Err(e) => Self::fail(e),
        }
    }

    #[tool(
        name = "get_nearby_enemies",
        description = "获取附近敌人的数量与列表，按距离升序。"
    )]
    fn get_nearby_enemies(&self, Parameters(arg): Parameters<RadiusArg>) -> String {
        match self.ctx() {
            Ok(c) => {
                let r = arg.radius.unwrap_or(NEARBY_RADIUS);
                let list: Vec<Value> = c["enemies"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter(|e| e["dist"].as_f64().unwrap_or(0.0) <= r as f64)
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                Self::ok(json!({
                    "ok": true,
                    "radius": r,
                    "nearby_enemy_count": list.len(),
                    "nearby_enemies": list,
                }))
            }
            Err(e) => Self::fail(e),
        }
    }

    #[tool(
        name = "get_bullets",
        description = "获取全场所有子弹：坐标、速度矢量、剩余存活 tick、归属、是否朝本坦克飞来。"
    )]
    fn get_bullets(&self) -> String {
        match self.ctx() {
            Ok(c) => Self::ok(json!({
                "ok": true,
                "bullet_count": c["bullet_count"],
                "bullets": c["bullets"],
            })),
            Err(e) => Self::fail(e),
        }
    }

    #[tool(
        name = "get_nearby_bullets",
        description = "获取附近子弹的数量与列表（含坐标与剩余存活时间），按距离升序。"
    )]
    fn get_nearby_bullets(&self, Parameters(arg): Parameters<RadiusArg>) -> String {
        match self.ctx() {
            Ok(c) => {
                let r = arg.radius.unwrap_or(NEARBY_RADIUS);
                let list: Vec<Value> = c["bullets"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter(|b| b["dist"].as_f64().unwrap_or(0.0) <= r as f64)
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                Self::ok(json!({
                    "ok": true,
                    "radius": r,
                    "nearby_bullet_count": list.len(),
                    "nearby_bullets": list,
                }))
            }
            Err(e) => Self::fail(e),
        }
    }

    #[tool(name = "get_map", description = "获取地图尺寸与全部墙体矩形。")]
    fn get_map(&self) -> String {
        match self.with_world(|m| m.map_json()) {
            Ok(v) => Self::ok(json!({"ok": true, "map": v})),
            Err(e) => Self::fail(e),
        }
    }

    #[tool(name = "get_script", description = "获取本坦克当前生效的脚本及其版本号。")]
    fn get_script(&self) -> String {
        match self.with_world(|m| {
            let s = &m.slots[self.tank_id];
            json!({
                "ok": true,
                "active_version": s.active_version,
                "code": s.registry.active_code().unwrap_or(""),
                "driver": s.driver,
                "last_error": s.last_error,
            })
        }) {
            Ok(v) => Self::ok(v),
            Err(e) => Self::fail(e),
        }
    }

    #[tool(name = "get_script_versions", description = "列出本坦克脚本的历史版本（含被拒版本及原因）。")]
    fn get_script_versions(&self) -> String {
        match self.with_world(|m| {
            let s = &m.slots[self.tank_id];
            json!({
                "ok": true,
                "active_version": s.active_version,
                "versions": s.registry.versions(),
            })
        }) {
            Ok(v) => Self::ok(v),
            Err(e) => Self::fail(e),
        }
    }

    /// 实时修改脚本。走 staging 试跑，失败时旧版本继续跑。
    #[tool(
        name = "submit_script",
        description = "提交新的 Python 脚本（必须定义 tick(ctx)）。新脚本会先在隔离进程试跑 3 帧，通过后立即生效；失败时当前版本继续运行，不会中断对局。"
    )]
    async fn submit_script(&self, Parameters(arg): Parameters<SubmitArg>) -> String {
        let state = self.state.clone();
        let tank_id = self.tank_id;
        let python = state.python.clone();
        let worker = state.worker_path.clone();
        let note = arg.note.unwrap_or_else(|| "Agent 提交".into());
        let code = arg.code;

        let result = tokio::task::spawn_blocking(move || {
            let mut guard = state.game();
            let m = guard.as_mut().ok_or_else(|| "尚未开局".to_string())?;
            m.submit_script(tank_id, code, "agent:mcp".into(), note, &python, &worker)
        })
        .await;

        match result {
            Ok(Ok(v)) => Self::ok(json!({
                "ok": true,
                "applied": true,
                "version": v,
                "message": format!("已生效，当前版本 v{}", v),
            })),
            Ok(Err(e)) => Self::ok(json!({
                "ok": false,
                "applied": false,
                "error": e,
                "message": "提交被拒，旧版本继续运行。请根据 error 修正后重试。",
            })),
            Err(e) => Self::fail(format!("提交任务失败: {}", e)),
        }
    }

    #[tool(name = "rollback_script", description = "回滚到曾经生效过的历史版本。")]
    async fn rollback_script(&self, Parameters(arg): Parameters<RollbackArg>) -> String {
        let state = self.state.clone();
        let tank_id = self.tank_id;
        let python = state.python.clone();
        let worker = state.worker_path.clone();
        let version = arg.version;

        let result = tokio::task::spawn_blocking(move || {
            let mut guard = state.game();
            let m = guard.as_mut().ok_or_else(|| "尚未开局".to_string())?;
            m.rollback_script(tank_id, version, &python, &worker)
        })
        .await;

        match result {
            Ok(Ok(())) => Self::ok(json!({"ok": true, "active_version": version})),
            Ok(Err(e)) => Self::fail(e),
            Err(e) => Self::fail(format!("回滚任务失败: {}", e)),
        }
    }

    #[tool(name = "get_events", description = "获取最近战报：谁命中了谁、谁击毁了谁。")]
    fn get_events(&self) -> String {
        match self.with_world(|m| {
            json!({
                "ok": true,
                "events": m.event_log.iter().rev().take(50).collect::<Vec<_>>(),
            })
        }) {
            Ok(v) => Self::ok(v),
            Err(e) => Self::fail(e),
        }
    }

    #[tool(name = "get_rules", description = "获取游戏规则与脚本 API 文档。写脚本前务必先读。")]
    fn get_rules(&self) -> String {
        Self::ok(rules_json())
    }
}

#[tool_handler]
impl ServerHandler for TankMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            format!(
                "你是 {} 号坦克的驾驶员 AI。先调用 get_rules 学习脚本 API，再调用 get_situation 读取局势，\
                 然后用 submit_script 提交 tick(ctx) 脚本。目标：躲避子弹、消灭敌对坦克。",
                self.tank_id + 1
            ),
        )
    }

    /// 握手即视为「agent 已接入」。坦克显示名改为模型名，
    /// 并且这是**允许开局**的前提（所有坦克都握手后才能开打）。
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        let agent_name = request.client_info.name.clone();
        let snapshot = {
            let mut guard = self.state.game();
            match guard.as_mut() {
                Some(m) => {
                    m.mark_agent_connected(self.tank_id, agent_name.clone());
                    Some(m.snapshot())
                }
                None => None,
            }
        };
        if let Some(s) = snapshot {
            let _ = self.state.tx.send(s.to_string());
        }
        tracing::info!(
            tank = self.tank_id + 1,
            agent = %agent_name,
            "agent 已接入"
        );
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }
}

// ------------------------------------------------------------------ 路由与鉴权

#[derive(Clone)]
struct AuthCtx {
    state: Shared,
    tank_id: usize,
}

async fn auth_layer(State(auth): State<AuthCtx>, req: Request, next: Next) -> Response {
    let token = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(|s| s.trim().to_string())
        .or_else(|| {
            req.uri().query().and_then(|q| {
                q.split('&')
                    .find_map(|kv| kv.strip_prefix("token=").map(|s| s.to_string()))
            })
        });

    let expected = {
        let guard = auth.state.game();
        guard
            .as_ref()
            .and_then(|m| m.slots.get(auth.tank_id))
            .and_then(|s| s.token.clone())
    };

    match (token, expected) {
        (Some(t), Some(e)) if t == e => next.run(req).await,
        (Some(_), Some(_)) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "令牌无效"})),
        )
            .into_response(),
        (_, None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "该槽位未启用或尚未开局"})),
        )
            .into_response(),
        (None, Some(_)) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "缺少 Authorization: Bearer <token>"})),
        )
            .into_response(),
    }
}

/// 生成 10 个互相隔离的 MCP 端点。
pub fn router(state: Shared) -> Router<Shared> {
    let mut router: Router<Shared> = Router::new();
    for tank_id in 0..MAX_TANKS {
        let st = state.clone();
        let svc = StreamableHttpService::new(
            move || Ok(TankMcp::new(tank_id, st.clone())),
            Arc::new(LocalSessionManager::default()),
            StreamableHttpServerConfig::default(),
        );
        let auth = AuthCtx {
            state: state.clone(),
            tank_id,
        };
        router = router.nest_service(
            &endpoint_for(tank_id),
            Router::new().fallback_service(svc).layer(
                axum::middleware::from_fn_with_state(auth, auth_layer),
            ),
        );
    }
    router
}

// ------------------------------------------------------------------ 规则文档

pub async fn rules() -> Json<Value> {
    Json(rules_json())
}

pub fn rules_json() -> Value {
    json!({
        "ok": true,
        "objective": "活下来并击毁敌对坦克。击杀 +100，命中 +5，助攻 +30，存活每秒 +1。",
        "rules": {
            "one_hit_kill": "一击必杀：子弹碰到坦克立即击毁，不存在打残。",
            "no_respawn": "不复活：阵亡后本局不再回到战场，请珍惜每一次暴露。",
            "bullet_ttl": format!("子弹存活 {} 秒：发射后 ttl 个 tick 自动消失（见 bullets[].ttl 与 ttl_seconds）。", tankcore::BULLET_TTL_SECONDS),
            "bullet_bounce": "子弹撞墙反弹而不是消失：只反转撞到的那个轴（撞侧面反 vx，撞上下反 vy，撞角两个都反）。反弹回来的子弹仍会击毁任何坦克（发射者自己除外）。",
            "match_end": "只剩 1 台存活或时间耗尽即结束，胜者为存活者（时间耗尽则比分数）。",
            "fire_cooldown": format!("开火冷却 {} tick（约 {:.1} 秒）", tankcore::FIRE_COOLDOWN, tankcore::FIRE_COOLDOWN as f32 / tankcore::TICK_RATE as f32),
            "self_hit": "自己的子弹不会打到自己。"
        },
        "tick_rate": tankcore::TICK_RATE,
        "script_contract": {
            "signature": "def tick(ctx) -> dict",
            "return": {"move": "-1|0|1", "turn": "车体转向增量(度, -15~15)", "turret": "炮塔绝对朝向(度, 0=右, 顺时针)", "fire": "bool"},
            "note": "每 tick 调用一次；返回值会被钳制到合法范围。"
        },
        "ctx": {
            "me": "id, name, x, y, heading, turret, hp, alive, cooldown, radius, speed",
            "enemies": "全部敌对目标：id, name, x, y, hp, alive, heading, turret, dist（alive=false 表示已阵亡，不会再动）",
            "nearby_enemies": "附近敌人（按 dist 升序）",
            "enemy_count / nearby_enemy_count": "数量",
            "bullets": "全场子弹：id, owner, x, y, vx, vy, ttl(剩余 tick), ttl_seconds, dist, threatening(是否朝我来)",
            "nearby_bullets": "附近子弹（按 dist 升序）",
            "bullet_count / nearby_bullet_count": "数量",
            "walls": "墙体矩形 x, y, w, h",
            "map": "width, height, cell",
            "tick / time_left": "当前帧 / 剩余秒数",
            "memory": "跨帧保留的字典，可自由读写"
        },
        "forbidden": [
            "import 任何模块",
            "open / eval / exec / compile / print",
            "双下划线属性（如 __class__）",
            "读写文件、网络、子进程"
        ],
        "available": "内置函数限 abs/all/any/bool/dict/enumerate/float/int/len/list/max/min/pow/range/reversed/round/set/sorted/str/sum/tuple/zip；另有 math 对象（sin/cos/atan2/hypot/sqrt/radians/degrees/pi 等）",
        "limits": "单帧耗时硬上限约 120ms，超时进程会被杀死并回退上一健康版本；提交最小间隔 2 秒。",
        "strategy_hint": "既然一击必杀且不复活，躲避优先级高于开火：任何一发 threatening=true 的子弹都必须先规避。",
        "workflow": [
            "1. get_rules —— 了解 API 与规则（首次必读）",
            "2. get_situation —— 读取局势",
            "3. submit_script —— 提交脚本；被拒时旧版本继续跑，按 error 修正重试",
            "4. get_events / get_script —— 复盘"
        ],
        "builtin_script": tankcore::BUILTIN_SCRIPT,
    })
}

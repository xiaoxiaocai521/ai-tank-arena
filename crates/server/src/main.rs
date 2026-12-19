//! AI 坦克竞技场 · 后端入口。

mod agent;
mod llm;
mod mcp;
mod state;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use state::{run_loop, AppState, DriverKind, Match, Shared};
use std::sync::{Arc, Mutex};
use tankcore::{Difficulty, TICK_RATE};
use tokio::sync::broadcast;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

#[derive(Deserialize)]
struct StartReq {
    difficulty: Option<String>,
    tanks: Option<usize>,
    seed: Option<u64>,
}

#[derive(Deserialize)]
struct SubmitReq {
    code: String,
    #[serde(default)]
    note: String,
    #[serde(default)]
    author: String,
}

#[derive(Deserialize)]
struct RollbackReq {
    version: u32,
}

fn err(msg: impl Into<String>) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"ok": false, "error": msg.into()})),
    )
}

fn ok(v: serde_json::Value) -> Json<serde_json::Value> {
    Json(v)
}

#[tokio::main]
async fn main() {
    // 让 panic 落到日志里：之前出现过一次 exit 101（Rust panic 退出码）但没有留下现场。
    std::panic::set_hook(Box::new(|info| {
        eprintln!("[PANIC] {}", info);
        tracing::error!("panic: {}", info);
    }));

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let python = std::env::var("TANK_PYTHON").unwrap_or_else(|_| "python".to_string());
    let worker_path = std::env::var("TANK_WORKER")
        .unwrap_or_else(|_| resolve_worker_path());

    let (tx, _rx) = broadcast::channel::<String>(64);
    let state: Shared = Arc::new(AppState {
        game: Mutex::new(None),
        tx,
        python: python.clone(),
        worker_path: worker_path.clone(),
    });

    {
        let s = state.clone();
        std::thread::spawn(move || run_loop(s));
    }

    let dist = resolve_dist();

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/state", get(get_state))
        .route("/api/map", get(get_map))
        .route("/api/match/setup", post(setup_match))
        .route("/api/match/start", post(start_match))
        .route("/api/match/stop", post(stop_match))
        .route("/api/match/pause", post(pause_match))
        .route("/api/tanks/{id}/script", get(get_script).post(submit_script))
        .route("/api/tanks/{id}/script/rollback", post(rollback_script))
        .route("/api/tanks/{id}/token", get(get_token).post(rotate_token))
        .route("/api/providers", get(llm::list_providers))
        .route("/api/providers/test", post(llm::test_provider))
        .route("/api/providers/models", post(llm::fetch_models))
        .route("/api/tanks/{id}/model", post(llm::bind_model))
        .route("/api/tanks/{id}/agent", post(bind_agent).delete(stop_agent))
        .route("/api/tanks/{id}/agent/think", post(think_now))
        .route("/api/rules", get(mcp::rules))
        .route("/ws", get(ws_handler))
        .merge(mcp::router(state.clone()))
        .fallback_service(ServeDir::new(&dist).not_found_service(ServeFile::new(
            dist.join("index.html"),
        )))
        .layer(CorsLayer::permissive())
        .with_state(state.clone());

    let port: u16 = std::env::var("TANK_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8000);
    let addr = format!("0.0.0.0:{}", port);
    tracing::info!("AI 坦克竞技场已启动: http://localhost:{}", port);
    tracing::info!("python = {}, worker = {}", python, worker_path);

    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}

fn resolve_worker_path() -> String {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let candidates = [
        cwd.join("scripts/worker.py"),
        cwd.join("../scripts/worker.py"),
        cwd.join("../../scripts/worker.py"),
    ];
    for c in candidates {
        if c.exists() {
            // 注意：不能用 fs::canonicalize —— Windows 上它返回 `\\?\D:\...` 逐字路径，
            // Python 打不开这种形式，worker 会立刻退出。
            return c.to_string_lossy().to_string();
        }
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        for up in ["../../../scripts/worker.py", "../../scripts/worker.py"] {
            let p = dir.join(up);
            if p.exists() {
                return p.to_string_lossy().to_string();
            }
        }
    }
    "scripts/worker.py".to_string()
}

fn resolve_dist() -> std::path::PathBuf {
    for c in ["crates/web/dist", "../web/dist", "dist"] {
        let p = std::path::Path::new(c);
        if p.exists() {
            return p.to_path_buf();
        }
    }
    std::path::PathBuf::from("crates/web/dist")
}

async fn health() -> Json<serde_json::Value> {
    ok(json!({"ok": true, "tick_rate": TICK_RATE}))
}

async fn get_state(State(state): State<Shared>) -> Json<serde_json::Value> {
    let guard = state.game();
    match guard.as_ref() {
        Some(m) => ok(m.snapshot()),
        None => ok(json!({"type": "idle"})),
    }
}

async fn get_map(State(state): State<Shared>) -> Json<serde_json::Value> {
    let guard = state.game();
    match guard.as_ref() {
        Some(m) => ok(m.map_json()),
        None => ok(json!({"error": "尚未开局"})),
    }
}

/// 创建大厅：生成地图 + 槽位 + 每台坦克的 MCP 令牌。**此时不开打**，
/// 要等所有坦克都接入 agent 后才能调用 /api/match/start。
async fn setup_match(
    State(state): State<Shared>,
    Json(req): Json<StartReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let difficulty = req
        .difficulty
        .as_deref()
        .and_then(Difficulty::parse)
        .unwrap_or(Difficulty::Normal);
    let tanks = req.tanks.unwrap_or(5).clamp(1, 10);
    // 需求 1：每次打开都是随机地图；也允许手动指定种子复现。
    let seed = req.seed.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
    });

    let python = state.python.clone();
    let worker = state.worker_path.clone();
    let m = tokio::task::spawn_blocking(move || {
        Match::new(seed, difficulty, tanks, &python, &worker)
    })
    .await
    .map_err(|e| err(format!("创建大厅失败: {}", e)))?;

    let snapshot = m.snapshot();
    let map = m.map_json();
    {
        let mut guard = state.game();
        // 新开大厅前先终止上一局残留的 Agent 循环，
        // 否则旧循环会继续往新对局的同号坦克上提交脚本。
        if let Some(old) = guard.as_mut() {
            old.cancel_all_agents();
        }
        *guard = Some(m);
    }
    let _ = state.tx.send(snapshot.to_string());
    Ok(ok(json!({"ok": true, "snapshot": snapshot, "map": map})))
}

/// 开打。**必须所有坦克都接入 agent**，否则拒绝。
async fn start_match(
    State(state): State<Shared>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let snapshot = {
        let mut guard = state.game();
        let m = guard.as_mut().ok_or_else(|| err("尚未创建大厅，请先点「创建大厅」"))?;
        m.start().map_err(err)?;
        m.snapshot()
    };
    let _ = state.tx.send(snapshot.to_string());
    Ok(ok(json!({"ok": true, "snapshot": snapshot})))
}

async fn stop_match(State(state): State<Shared>) -> Json<serde_json::Value> {
    let mut guard = state.game();
    // 停对局必须连内置 Agent 循环一起停，否则它会继续调模型烧额度。
    if let Some(m) = guard.as_mut() {
        m.cancel_all_agents();
    }
    *guard = None;
    ok(json!({"ok": true}))
}

async fn pause_match(State(state): State<Shared>) -> Json<serde_json::Value> {
    let mut guard = state.game();
    if let Some(m) = guard.as_mut() {
        m.paused = !m.paused;
        return ok(json!({"ok": true, "paused": m.paused}));
    }
    ok(json!({"ok": false, "error": "尚未开局"}))
}

async fn get_script(
    State(state): State<Shared>,
    Path(id): Path<usize>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let guard = state.game();
    let m = guard.as_ref().ok_or_else(|| err("尚未开局"))?;
    let slot = m.slots.get(id).ok_or_else(|| err("坦克不存在"))?;
    Ok(ok(json!({
        "ok": true,
        "tank": id,
        "active_version": slot.active_version,
        "code": slot.registry.active_code().unwrap_or(""),
        "driver": slot.driver,
        "last_error": slot.last_error,
        "versions": slot.registry.versions(),
    })))
}

async fn submit_script(
    State(state): State<Shared>,
    Path(id): Path<usize>,
    Json(req): Json<SubmitReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let python = state.python.clone();
    let worker = state.worker_path.clone();
    let code = req.code;
    let note = req.note;
    let author = if req.author.is_empty() {
        "manual".to_string()
    } else {
        req.author
    };

    let result = tokio::task::spawn_blocking(move || {
        let mut guard = state.game();
        let m = guard.as_mut().ok_or_else(|| "尚未开局".to_string())?;
        m.submit_script(id, code, author, note, &python, &worker)
    })
    .await
    .map_err(|e| err(format!("提交失败: {}", e)))?;

    match result {
        Ok(v) => Ok(ok(json!({"ok": true, "version": v}))),
        Err(e) => Err(err(e)),
    }
}

async fn rollback_script(
    State(state): State<Shared>,
    Path(id): Path<usize>,
    Json(req): Json<RollbackReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let python = state.python.clone();
    let worker = state.worker_path.clone();
    let version = req.version;
    let result = tokio::task::spawn_blocking(move || {
        let mut guard = state.game();
        let m = guard.as_mut().ok_or_else(|| "尚未开局".to_string())?;
        m.rollback_script(id, version, &python, &worker)
    })
    .await
    .map_err(|e| err(format!("回滚失败: {}", e)))?;

    match result {
        Ok(()) => Ok(ok(json!({"ok": true, "active_version": version}))),
        Err(e) => Err(err(e)),
    }
}

async fn get_token(
    State(state): State<Shared>,
    Path(id): Path<usize>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let guard = state.game();
    let m = guard.as_ref().ok_or_else(|| err("尚未开局"))?;
    let slot = m.slots.get(id).ok_or_else(|| err("坦克不存在"))?;
    Ok(ok(json!({
        "ok": true,
        "tank": id,
        "token": slot.token,
        "endpoint": mcp::endpoint_for(id),
    })))
}

async fn rotate_token(
    State(state): State<Shared>,
    Path(id): Path<usize>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let mut guard = state.game();
    let m = guard.as_mut().ok_or_else(|| err("尚未开局"))?;
    let seed = m.seed;
    let slot = m.slots.get_mut(id).ok_or_else(|| err("坦克不存在"))?;
    let token = state::new_token(id, seed);
    slot.token = Some(token.clone());
    Ok(ok(json!({"ok": true, "token": token, "endpoint": mcp::endpoint_for(id)})))
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<Shared>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, state))
}

// ------------------------------------------------------------------ 内置 Agent

/// 绑定内置 Agent 并立即启动思考循环。
async fn bind_agent(
    State(state): State<Shared>,
    Path(id): Path<usize>,
    Json(req): Json<agent::BindAgentReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if req.config.base_url.trim().is_empty() {
        return Err(err("base_url 不能为空"));
    }
    if req.config.model.trim().is_empty() {
        return Err(err("model 不能为空"));
    }

    let cfg = req.config;
    let snapshot = {
        let mut guard = state.game();
        let m = guard.as_mut().ok_or_else(|| err("尚未创建大厅"))?;
        m.bind_agent(id, cfg.clone()).map_err(err)?;
        m.snapshot()
    };
    let _ = state.tx.send(snapshot.to_string());

    // 启动后台循环：大厅阶段立刻出第一版脚本
    agent::spawn_agent(state.clone(), id, cfg.clone());

    Ok(ok(json!({
        "ok": true,
        "tank": id,
        "model": cfg.model,
        "message": "内置 Agent 已绑定并启动，大厅阶段会先出一版保命脚本",
    })))
}

async fn stop_agent(
    State(state): State<Shared>,
    Path(id): Path<usize>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let snapshot = {
        let mut guard = state.game();
        let m = guard.as_mut().ok_or_else(|| err("尚未创建大厅"))?;
        m.disable_agent(id).map_err(err)?;
        m.snapshot()
    };
    let _ = state.tx.send(snapshot.to_string());
    Ok(ok(json!({"ok": true, "tank": id, "message": "内置 Agent 已停止"})))
}

/// 手动触发一轮思考（不等循环），用于调试。
async fn think_now(
    State(state): State<Shared>,
    Path(id): Path<usize>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let cfg = {
        let guard = state.game();
        let m = guard.as_ref().ok_or_else(|| err("尚未创建大厅"))?;
        m.slots
            .get(id)
            .and_then(|s| s.agent_config.clone())
            .ok_or_else(|| err("该坦克未绑定内置 Agent"))?
    };
    agent::think_now(&state, id, &cfg).await.map(ok).map_err(err)
}

async fn handle_ws(mut socket: WebSocket, state: Shared) {
    let mut rx = state.tx.subscribe();
    // 连上先推一帧当前状态。注意：锁不能跨 await，否则 future 不是 Send。
    let initial = {
        let guard = state.game();
        guard.as_ref().map(|m| m.snapshot().to_string())
    };
    if let Some(text) = initial {
        if socket.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Ok(text) => {
                        if socket.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

/// 供内部模块复用的驱动方式判断。
pub fn is_script_driver(d: DriverKind) -> bool {
    d == DriverKind::Script
}

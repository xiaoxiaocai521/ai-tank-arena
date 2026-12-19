use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Stats {
    pub score: i32,
    pub kills: i32,
    pub deaths: i32,
    pub damage: i32,
    pub shots: i32,
    pub hits: i32,
    pub alive_ticks: u64,
}

impl Stats {
    pub fn accuracy(&self) -> f32 {
        if self.shots == 0 {
            0.0
        } else {
            self.hits as f32 / self.shots as f32 * 100.0
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TankDto {
    pub id: usize,
    pub name: String,
    pub color: String,
    pub x: f32,
    pub y: f32,
    pub heading: f32,
    pub turret: f32,
    pub alive: bool,
    pub cooldown: u32,
    pub stats: Stats,
    pub driver: String,
    pub model: Option<String>,
    pub active_version: u32,
    pub last_error: Option<String>,
    #[serde(default)]
    pub agent_connected: bool,
    #[serde(default)]
    pub agent_name: Option<String>,
    /// 内置 Agent 运行态
    #[serde(default)]
    pub agent: AgentRuntimeDto,
    #[serde(default)]
    pub builtin_agent: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct AgentRuntimeDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub rounds: u32,
    #[serde(default)]
    pub submitted: u32,
    #[serde(default)]
    pub fails: u32,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_thought: Option<String>,
    #[serde(default)]
    pub last_latency_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct BulletDto {
    pub id: u64,
    pub owner: usize,
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub ttl: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Snapshot {
    pub tick: u64,
    pub time_left: f32,
    pub finished: bool,
    pub paused: bool,
    /// 大厅阶段为 false；所有坦克接入 agent 后才置 true
    #[serde(default)]
    pub started: bool,
    #[serde(default)]
    pub can_start: bool,
    #[serde(default)]
    pub unconnected: Vec<usize>,
    /// 还没提交非默认脚本的坦克
    #[serde(default)]
    pub without_custom_script: Vec<usize>,
    pub seed: u64,
    pub difficulty: String,
    pub tick_rate: u32,
    pub tanks: Vec<TankDto>,
    pub bullets: Vec<BulletDto>,
    #[serde(default)]
    pub events: Vec<Value>,
    /// 最近战报（服务端事件日志），供界面事件流显示
    #[serde(default)]
    pub recent_events: Vec<Value>,
    #[serde(default)]
    pub leaderboard: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct WallDto {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MapDto {
    pub seed: u64,
    pub difficulty: String,
    pub width: f32,
    pub height: f32,
    pub cell: f32,
    pub cols: usize,
    pub rows: usize,
    pub walls: Vec<WallDto>,
    pub spawns: Vec<(f32, f32)>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct VersionDto {
    pub version: u32,
    pub code: String,
    pub author: String,
    pub note: String,
    pub status: String,
    pub error: Option<String>,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ScriptResp {
    pub ok: bool,
    pub active_version: u32,
    pub code: String,
    pub driver: String,
    pub last_error: Option<String>,
    pub versions: Vec<VersionDto>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TokenDto {
    pub ok: bool,
    pub tank: usize,
    pub token: Option<String>,
    pub endpoint: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ProviderDto {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub protocol: String,
    pub preset: bool,
    pub hint: String,
}

pub fn difficulty_label(d: &str) -> &'static str {
    match d {
        "easy" => "简单",
        "normal" => "普通",
        "hard" => "困难",
        "hell" => "地狱",
        _ => "未知",
    }
}

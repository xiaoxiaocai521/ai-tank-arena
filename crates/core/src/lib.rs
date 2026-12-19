//! AI 坦克竞技场 · 仿真内核。
//!
//! - [`map`]      难度档位 + 种子随机地图（180° 旋转对称、连通性校验）
//! - [`world`]    坦克/子弹/碰撞/计分/tick 循环
//! - [`ctx`]      脚本可见的只读战场上下文
//! - [`script`]   脚本版本仓库 + 热更新语义
//! - [`sandbox`]  Python 子进程沙箱
//! - [`driver`]   内置兜底 AI

pub mod ctx;
pub mod driver;
pub mod map;
pub mod rng;
pub mod sandbox;
pub mod script;
pub mod world;

pub use ctx::{build_ctx, NEARBY_RADIUS};
pub use map::{Difficulty, DifficultySpec, GameMap, WallRect, CELL};
pub use script::{quick_static_check, ScriptRegistry, ScriptVersion};
pub use world::{
    Action, Bullet, GameEvent, Stats, Tank, World, ASSIST_WINDOW_TICKS, BULLET_DAMAGE,
    BULLET_RADIUS, BULLET_TTL_SECONDS, BULLET_TTL_TICKS, FIRE_COOLDOWN, MATCH_SECONDS, MAX_HP,
    TANK_RADIUS, TICK_RATE,
};

/// 内置示例脚本：开局即可用，也是内置 Agent 的「安全网」。
pub const BUILTIN_SCRIPT: &str = r#"# 内置示例脚本：躲子弹 + 追最近的敌人
# 可用字段见 get_rules；ctx.memory 是跨帧保留的字典

def tick(ctx):
    me = ctx["me"]
    if not me["alive"]:
        return {"move": 0, "turn": 0, "turret": 0, "fire": False}

    # ---- 1. 躲子弹：找最快打到我的那一发 ----
    dodge = None
    for b in ctx["nearby_bullets"]:
        if not b["threatening"]:
            continue
        dist = max(b["dist"], 1.0)
        speed = math.hypot(b["vx"], b["vy"]) or 1.0
        tti = dist / speed
        if dodge is None or tti < dodge[0]:
            dodge = (tti, b["vx"] / speed, b["vy"] / speed)

    move = 0
    turn = 0.0
    if dodge is not None:
        ux, uy = dodge[1], dodge[2]
        px, py = -uy, ux                      # 垂直于弹道
        target = math.degrees(math.atan2(py, px))
        diff = (target - me["heading"] + 180) % 360 - 180
        turn = max(-15.0, min(15.0, diff))
        if abs(diff) < 50:
            move = 1

    # ---- 2. 瞄准最近敌人 ----
    turret = me["turret"]
    fire = False
    enemies = [e for e in ctx["enemies"] if e["alive"]]
    if enemies:
        target_enemy = min(enemies, key=lambda e: e["dist"])
        turret = math.degrees(math.atan2(
            target_enemy["y"] - me["y"], target_enemy["x"] - me["x"]))
        if target_enemy["dist"] < 500 and me["cooldown"] == 0:
            fire = True

    # ---- 3. 没威胁就巡游，撞墙转向 ----
    if move == 0 and dodge is None:
        move = 1
        rad = math.radians(me["heading"])
        ax = me["x"] + math.cos(rad) * 26
        ay = me["y"] + math.sin(rad) * 26
        if ax < 30 or ay < 30 or ax > ctx["map"]["width"] - 30 or ay > ctx["map"]["height"] - 30:
            turn = 12.0
        else:
            for w in ctx["walls"]:
                if w["x"] - 18 < ax < w["x"] + w["w"] + 18 and w["y"] - 18 < ay < w["y"] + w["h"] + 18:
                    turn = 12.0
                    break

    return {"move": move, "turn": turn, "turret": turret, "fire": fire}
"#;

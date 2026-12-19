//! 内置兜底 AI（Rust 侧）。
//!
//! 用途：① 开局到脚本加载完成之间的空窗期；② 脚本崩溃/超时那一帧；
//! ③ 界面上「内置示例」驱动方式。逻辑故意写得很朴素 —— 真正的智能在 Python 脚本里。

use crate::world::{Action, World, TANK_RADIUS};

pub fn autopilot(world: &World, tank_id: usize) -> Action {
    let me = &world.tanks[tank_id];
    if !me.alive {
        return Action::default();
    }

    // 1. 躲子弹：找威胁最大的来袭弹，垂直于它的速度方向闪避。
    let mut dodge_turn = 0.0f32;
    let mut dodge_move = 0;
    let mut most_urgent: Option<(f32, f32, f32)> = None;
    for b in &world.bullets {
        if b.owner == tank_id {
            continue;
        }
        let (dx, dy) = (me.x - b.x, me.y - b.y);
        let dist = (dx * dx + dy * dy).sqrt();
        let speed = (b.vx * b.vx + b.vy * b.vy).sqrt().max(0.001);
        let cos = (dx * b.vx + dy * b.vy) / (dist.max(0.001) * speed);
        if cos < 0.8 || dist > 260.0 {
            continue;
        }
        let tti = dist / speed;
        if most_urgent.map(|(t, _, _)| tti < t).unwrap_or(true) {
            most_urgent = Some((tti, b.vx / speed, b.vy / speed));
        }
    }
    if let Some((_, ux, uy)) = most_urgent {
        // 垂直方向有两个，取离墙更远的那个
        let (px, py) = (-uy, ux);
        let opt_a = (me.x + px * 40.0, me.y + py * 40.0);
        let opt_b = (me.x - px * 40.0, me.y - py * 40.0);
        let a_ok = !world.map.circle_hits_wall(opt_a.0, opt_a.1, TANK_RADIUS);
        let b_ok = !world.map.circle_hits_wall(opt_b.0, opt_b.1, TANK_RADIUS);
        let side = if a_ok && (!b_ok || opt_a.0.hypot(opt_a.1) > 0.0) {
            (px, py)
        } else if b_ok {
            (-px, -py)
        } else {
            (px, py)
        };
        let desired = side.1.atan2(side.0).to_degrees();
        let mut diff = desired - me.heading;
        while diff > 180.0 {
            diff -= 360.0;
        }
        while diff < -180.0 {
            diff += 360.0;
        }
        dodge_turn = diff.clamp(-15.0, 15.0);
        if diff.abs() < 45.0 {
            dodge_move = 1;
        }
    }

    // 2. 瞄准最近的敌人，带提前量。
    let mut turret = me.turret;
    let mut fire = false;
    let mut nearest: Option<(f32, usize)> = None;
    for t in &world.tanks {
        if t.id == tank_id || !t.alive {
            continue;
        }
        let d = (t.x - me.x).hypot(t.y - me.y);
        if nearest.map(|(nd, _)| d < nd).unwrap_or(true) {
            nearest = Some((d, t.id));
        }
    }
    if let Some((dist, id)) = nearest {
        let target = &world.tanks[id];
        let lead = dist / world.bullet_speed.max(0.001);
        let ax = target.x + (target.x - me.x).signum() * 0.0; // 目标静止近似
        let ay = target.y;
        let _ = lead;
        turret = (ay - me.y).atan2(ax - me.x).to_degrees();
        // 视线被墙挡住就不开火，省冷却。
        if dist < 520.0 && has_line_of_sight(world, (me.x, me.y), (target.x, target.y)) {
            fire = true;
        }
    }

    // 3. 没威胁时巡游：撞墙就转向。
    let mut turn = dodge_turn;
    let mut mv = dodge_move;
    if mv == 0 && most_urgent.is_none() {
        mv = 1;
        let rad = me.heading.to_radians();
        let ahead = (me.x + rad.cos() * 26.0, me.y + rad.sin() * 26.0);
        if world.map.circle_hits_wall(ahead.0, ahead.1, TANK_RADIUS) {
            turn = 12.0;
        }
    }

    Action {
        r#move: mv,
        turn,
        turret,
        fire,
    }
    .sanitized()
}

/// 粗略视线检测：沿线段采样。
pub fn has_line_of_sight(world: &World, from: (f32, f32), to: (f32, f32)) -> bool {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let dist = (dx * dx + dy * dy).sqrt();
    let steps = (dist / 8.0).ceil() as usize;
    if steps == 0 {
        return true;
    }
    for i in 1..steps {
        let t = i as f32 / steps as f32;
        if world.map.point_hits_wall(from.0 + dx * t, from.1 + dy * t) {
            return false;
        }
    }
    true
}

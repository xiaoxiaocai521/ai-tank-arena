//! 为某台坦克构造脚本可见的只读上下文（需求 5 的数据来源）。
//! 全是纯数据，没有对象引用，脚本拿不到仿真内部状态。

use crate::world::{World, TANK_RADIUS, TICK_RATE};
use serde_json::{json, Value};

/// "附近" 的判定半径（像素）。
pub const NEARBY_RADIUS: f32 = 320.0;

pub fn build_ctx(world: &World, tank_id: usize, memory: &Value) -> Value {
    let me = &world.tanks[tank_id];
    let me_alive = me.alive;

    let mut enemies = Vec::new();
    let mut nearby_enemies = Vec::new();
    for t in &world.tanks {
        if t.id == tank_id {
            continue;
        }
        let dist = ((t.x - me.x).powi(2) + (t.y - me.y).powi(2)).sqrt();
        let item = json!({
            "id": t.id,
            "name": t.name,
            "x": round1(t.x),
            "y": round1(t.y),
            "hp": t.hp,
            "alive": t.alive,
            "heading": round1(t.heading),
            "turret": round1(t.turret),
            "dist": round1(dist),
        });
        if t.alive {
            enemies.push(item.clone());
            if dist <= NEARBY_RADIUS {
                nearby_enemies.push(item);
            }
        }
    }
    nearby_enemies.sort_by(|a, b| f_of(a, "dist").partial_cmp(&f_of(b, "dist")).unwrap());

    let mut bullets = Vec::new();
    let mut nearby_bullets = Vec::new();
    for b in &world.bullets {
        let dist = ((b.x - me.x).powi(2) + (b.y - me.y).powi(2)).sqrt();
        // 子弹是否朝我飞来：速度方向与「子弹→我」方向夹角小于 30°。
        let (dx, dy) = (me.x - b.x, me.y - b.y);
        let speed = (b.vx * b.vx + b.vy * b.vy).sqrt().max(0.0001);
        let cos = (dx * b.vx + dy * b.vy) / (dist.max(0.0001) * speed);
        let threatening = b.owner != tank_id && cos > 0.866;
        let item = json!({
            "id": b.id,
            "owner": b.owner,
            "x": round1(b.x),
            "y": round1(b.y),
            "vx": round2(b.vx),
            "vy": round2(b.vy),
            "ttl": b.ttl,
            "ttl_seconds": round2(b.ttl as f32 / TICK_RATE as f32),
            "dist": round1(dist),
            "threatening": threatening,
        });
        bullets.push(item.clone());
        if dist <= NEARBY_RADIUS {
            nearby_bullets.push(item);
        }
    }
    nearby_bullets.sort_by(|a, b| f_of(a, "dist").partial_cmp(&f_of(b, "dist")).unwrap());

    let walls: Vec<Value> = world
        .map
        .walls
        .iter()
        .map(|w| json!({"x": w.x, "y": w.y, "w": w.w, "h": w.h}))
        .collect();

    json!({
        "tick": world.tick,
        "time_left": round2(world.time_left()),
        "tick_rate": TICK_RATE,
        "map": {
            "width": world.map.width,
            "height": world.map.height,
            "cell": world.map.cell,
        },
        "me": {
            "id": me.id,
            "name": me.name,
            "x": round1(me.x),
            "y": round1(me.y),
            "heading": round1(me.heading),
            "turret": round1(me.turret),
            "hp": me.hp,
            "alive": me_alive,
            "cooldown": me.cooldown,
            "radius": TANK_RADIUS,
            "speed": world.tank_speed,
        },
        "enemies": enemies,
        "nearby_enemies": nearby_enemies,
        "enemy_count": enemies.len(),
        "nearby_enemy_count": nearby_enemies.len(),
        "bullets": bullets,
        "nearby_bullets": nearby_bullets,
        "bullet_count": bullets.len(),
        "nearby_bullet_count": nearby_bullets.len(),
        "walls": walls,
        "memory": memory.clone(),
    })
}

fn f_of(v: &Value, key: &str) -> f32 {
    v.get(key).and_then(|x| x.as_f64()).unwrap_or(0.0) as f32
}

fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::Difficulty;

    #[test]
    fn ctx_contains_required_fields() {
        let w = World::new(11, Difficulty::Easy, 3);
        let ctx = build_ctx(&w, 0, &json!({}));
        assert!(ctx.get("me").is_some());
        assert_eq!(ctx["enemy_count"].as_u64().unwrap(), 2);
        assert!(ctx.get("bullets").is_some());
        assert!(ctx.get("walls").is_some());
        assert_eq!(ctx["memory"], json!({}));
    }
}

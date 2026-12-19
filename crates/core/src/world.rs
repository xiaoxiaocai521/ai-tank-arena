//! 仿真内核：坦克、子弹、碰撞、计分、tick 循环。
//! 纯同步、纯数据，不依赖 tokio，方便测试与回放。

use crate::map::{Difficulty, GameMap};
use serde::{Deserialize, Serialize};

pub const TICK_RATE: u32 = 20;
pub const TANK_RADIUS: f32 = 16.0;
pub const BULLET_RADIUS: f32 = 3.5;
pub const MAX_HP: i32 = 100;
/// **一击必杀**：子弹碰到即击毁，伤害等于满血。
pub const BULLET_DAMAGE: i32 = MAX_HP;
/// 开火冷却（tick）。
pub const FIRE_COOLDOWN: u32 = 30;
/// 助攻判定窗口（tick）。**不复活**后不再需要复活等待。
pub const ASSIST_WINDOW_TICKS: u64 = 120;
/// 最大同时在场子弹数。
pub const MAX_BULLETS: usize = 200;
/// 子弹存活时间：10 秒（用户 2026-12-19 定稿，不再随难度变化）。
pub const BULLET_TTL_SECONDS: u32 = 10;
pub const BULLET_TTL_TICKS: u32 = BULLET_TTL_SECONDS * TICK_RATE;
/// 单局时长（秒）。
pub const MATCH_SECONDS: u64 = 180;

pub const SCORE_KILL: i32 = 100;
pub const SCORE_HIT: i32 = 5;
pub const SCORE_ASSIST: i32 = 30;
pub const SCORE_SURVIVE_PER_SEC: i32 = 1;
pub const SCORE_LAST_HIT_BONUS: i32 = 50;

/// 脚本每 tick 返回的动作。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Action {
    /// -1 后退 / 0 停 / 1 前进
    #[serde(default)]
    pub r#move: i32,
    /// 车体转向增量（度，-15~15）
    #[serde(default)]
    pub turn: f32,
    /// 炮塔绝对朝向（度，0 = 右，顺时针）
    #[serde(default)]
    pub turret: f32,
    #[serde(default)]
    pub fire: bool,
}

impl Action {
    pub fn sanitized(self) -> Action {
        let mv = self.r#move.clamp(-1, 1);
        let turn = if self.turn.is_finite() {
            self.turn.clamp(-15.0, 15.0)
        } else {
            0.0
        };
        let turret = if self.turret.is_finite() {
            normalize_deg(self.turret)
        } else {
            0.0
        };
        Action {
            r#move: mv,
            turn,
            turret,
            fire: self.fire,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Stats {
    pub score: i32,
    pub kills: i32,
    pub deaths: i32,
    pub damage: i32,
    pub shots: i32,
    pub hits: i32,
    pub alive_ticks: u64,
}

impl Default for Stats {
    fn default() -> Self {
        Stats {
            score: 0,
            kills: 0,
            deaths: 0,
            damage: 0,
            shots: 0,
            hits: 0,
            alive_ticks: 0,
        }
    }
}

impl Stats {
    pub fn accuracy(&self) -> f32 {
        if self.shots == 0 {
            0.0
        } else {
            self.hits as f32 / self.shots as f32
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Tank {
    pub id: usize,
    pub name: String,
    pub color: String,
    pub x: f32,
    pub y: f32,
    /// 车体朝向（度）
    pub heading: f32,
    /// 炮塔朝向（度）
    pub turret: f32,
    pub hp: i32,
    pub cooldown: u32,
    pub alive: bool,
    pub stats: Stats,
    /// 本 tick 的动作（由脚本或内置 AI 写入）
    #[serde(skip)]
    pub action: Action,
    /// 最近一次伤害来源（用于助攻判定）
    #[serde(skip)]
    recent_attackers: Vec<(usize, u64)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Bullet {
    pub id: u64,
    pub owner: usize,
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    /// 剩余存活 tick
    pub ttl: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GameEvent {
    Fire { tick: u64, tank: usize },
    Hit { tick: u64, attacker: usize, victim: usize, damage: i32 },
    Kill { tick: u64, attacker: usize, victim: usize },
    MatchEnd { tick: u64, winner: Option<usize> },
}

#[derive(Debug, Clone, Serialize)]
pub struct World {
    pub map: GameMap,
    pub difficulty: Difficulty,
    pub tanks: Vec<Tank>,
    pub bullets: Vec<Bullet>,
    pub tick: u64,
    pub finished: bool,
    pub bullet_speed: f32,
    pub bullet_ttl: u32,
    pub tank_speed: f32,
    pub duration_ticks: u64,
    #[serde(skip)]
    next_bullet_id: u64,
    #[serde(skip)]
    pub events: Vec<GameEvent>,
}

impl World {
    pub fn new(seed: u64, difficulty: Difficulty, tank_count: usize) -> World {
        let map = GameMap::generate(seed, difficulty);
        let spec = difficulty.spec();
        let count = tank_count.clamp(1, 10);
        let palette = [
            "#e5484d", "#3e63dd", "#12a594", "#d4a017", "#8e4ec6", "#f76b15", "#2b9eb3",
            "#d6409f", "#5b8c5a", "#6b7280",
        ];
        let mut tanks = Vec::with_capacity(count);
        for i in 0..count {
            let (sx, sy) = map.spawns[i % map.spawns.len()];
            tanks.push(Tank {
                id: i,
                name: format!("坦克{}", i + 1),
                color: palette[i % palette.len()].to_string(),
                x: sx,
                y: sy,
                heading: 0.0,
                turret: 0.0,
                hp: MAX_HP,
                cooldown: 0,
                alive: true,
                stats: Stats::default(),
                action: Action::default(),
                recent_attackers: Vec::new(),
            });
        }
        World {
            map,
            difficulty,
            tanks,
            bullets: Vec::new(),
            tick: 0,
            finished: false,
            bullet_speed: spec.bullet_speed,
            bullet_ttl: BULLET_TTL_TICKS,
            tank_speed: spec.tank_speed,
            duration_ticks: MATCH_SECONDS * TICK_RATE as u64,
            next_bullet_id: 1,
            events: Vec::new(),
        }
    }

    pub fn time_left(&self) -> f32 {
        let used = self.tick as f32 / TICK_RATE as f32;
        (MATCH_SECONDS as f32 - used).max(0.0)
    }

    pub fn set_action(&mut self, tank_id: usize, action: Action) {
        if let Some(t) = self.tanks.get_mut(tank_id) {
            t.action = action.sanitized();
        }
    }

    pub fn drain_events(&mut self) -> Vec<GameEvent> {
        std::mem::take(&mut self.events)
    }

    /// 推进一帧。
    pub fn step(&mut self) {
        if self.finished {
            return;
        }
        self.tick += 1;
        let tick = self.tick;

        // 规则：**不复活**。阵亡的坦克本局不再回到战场。
        // （原「1. 复活」逻辑已移除，存活判定见下方结束条件）

        // 2. 移动与转向
        for i in 0..self.tanks.len() {
            if !self.tanks[i].alive {
                continue;
            }
            let action = self.tanks[i].action;
            let speed = self.tank_speed;
            {
                let t = &mut self.tanks[i];
                t.heading = normalize_deg(t.heading + action.turn);
                t.turret = normalize_deg(action.turret);
                if t.cooldown > 0 {
                    t.cooldown -= 1;
                }
                t.stats.alive_ticks += 1;
                if t.stats.alive_ticks % TICK_RATE as u64 == 0 {
                    t.stats.score += SCORE_SURVIVE_PER_SEC;
                }
            }
            let (dx, dy) = if action.r#move > 0 {
                let rad = self.tanks[i].heading.to_radians();
                (rad.cos() * speed, rad.sin() * speed)
            } else if action.r#move < 0 {
                let rad = self.tanks[i].heading.to_radians();
                (-rad.cos() * speed * 0.6, -rad.sin() * speed * 0.6)
            } else {
                (0.0, 0.0)
            };
            if dx != 0.0 || dy != 0.0 {
                // 分轴移动，撞墙时沿墙滑动。
                let (x, y) = (self.tanks[i].x, self.tanks[i].y);
                if !self.map.circle_hits_wall(x + dx, y, TANK_RADIUS) {
                    self.tanks[i].x = x + dx;
                }
                if !self.map.circle_hits_wall(self.tanks[i].x, y + dy, TANK_RADIUS) {
                    self.tanks[i].y = y + dy;
                }
            }
        }

        // 3. 坦克互相推挤
        for i in 0..self.tanks.len() {
            for j in (i + 1)..self.tanks.len() {
                if !self.tanks[i].alive || !self.tanks[j].alive {
                    continue;
                }
                let dx = self.tanks[j].x - self.tanks[i].x;
                let dy = self.tanks[j].y - self.tanks[i].y;
                let d2 = dx * dx + dy * dy;
                let min = TANK_RADIUS * 2.0;
                if d2 < min * min && d2 > 0.0001 {
                    let d = d2.sqrt();
                    let push = (min - d) / 2.0;
                    let nx = dx / d;
                    let ny = dy / d;
                    let (ix, iy) = (self.tanks[i].x - nx * push, self.tanks[i].y - ny * push);
                    let (jx, jy) = (self.tanks[j].x + nx * push, self.tanks[j].y + ny * push);
                    if !self.map.circle_hits_wall(ix, iy, TANK_RADIUS) {
                        self.tanks[i].x = ix;
                        self.tanks[i].y = iy;
                    }
                    if !self.map.circle_hits_wall(jx, jy, TANK_RADIUS) {
                        self.tanks[j].x = jx;
                        self.tanks[j].y = jy;
                    }
                }
            }
        }

        // 4. 开火
        for i in 0..self.tanks.len() {
            if !self.tanks[i].alive || !self.tanks[i].action.fire {
                continue;
            }
            if self.tanks[i].cooldown > 0 || self.bullets.len() >= MAX_BULLETS {
                continue;
            }
            let rad = self.tanks[i].turret.to_radians();
            let (mx, my) = (
                self.tanks[i].x + rad.cos() * (TANK_RADIUS + 4.0),
                self.tanks[i].y + rad.sin() * (TANK_RADIUS + 4.0),
            );
            // 炮口在墙里就不发射，避免隔墙刷伤害。
            if self.map.point_hits_wall(mx, my) {
                continue;
            }
            let id = self.next_bullet_id;
            self.next_bullet_id += 1;
            self.bullets.push(Bullet {
                id,
                owner: i,
                x: mx,
                y: my,
                vx: rad.cos() * self.bullet_speed,
                vy: rad.sin() * self.bullet_speed,
                ttl: self.bullet_ttl,
            });
            self.tanks[i].cooldown = FIRE_COOLDOWN;
            self.tanks[i].stats.shots += 1;
            self.events.push(GameEvent::Fire { tick, tank: i });
        }

        // 5. 子弹推进与命中（撞墙反弹，不消失）
        let mut survivors: Vec<Bullet> = Vec::with_capacity(self.bullets.len());
        let bullets = std::mem::take(&mut self.bullets);
        for mut b in bullets {
            if b.ttl == 0 {
                continue;
            }
            b.ttl -= 1;

            let nx = b.x + b.vx;
            let ny = b.y + b.vy;
            if self.map.point_hits_wall(nx, ny) {
                // 判定是哪个轴撞的墙：只撞 X 面就反 vx，只撞 Y 面就反 vy，
                // 两个都撞（或斜角）就两个都反。反弹后本帧不再前进，避免卡进墙里。
                let hit_x = self.map.point_hits_wall(nx, b.y);
                let hit_y = self.map.point_hits_wall(b.x, ny);
                if hit_x && !hit_y {
                    b.vx = -b.vx;
                } else if hit_y && !hit_x {
                    b.vy = -b.vy;
                } else {
                    b.vx = -b.vx;
                    b.vy = -b.vy;
                }
                survivors.push(b);
                continue;
            }
            b.x = nx;
            b.y = ny;

            let mut hit = false;
            for i in 0..self.tanks.len() {
                if i == b.owner || !self.tanks[i].alive {
                    continue;
                }
                let dx = self.tanks[i].x - b.x;
                let dy = self.tanks[i].y - b.y;
                let r = TANK_RADIUS + BULLET_RADIUS;
                if dx * dx + dy * dy <= r * r {
                    hit = true;
                    self.apply_damage(b.owner, i, BULLET_DAMAGE);
                    break;
                }
            }
            if !hit {
                survivors.push(b);
            }
        }
        self.bullets = survivors;

        // 6. 结束判定
        //    - 时间到；或
        //    - 不复活规则下只剩 1 台存活（单坦克局不触发）
        let alive: Vec<usize> = self.tanks.iter().filter(|t| t.alive).map(|t| t.id).collect();
        let last_standing = self.tanks.len() > 1 && alive.len() <= 1;
        if self.tick >= self.duration_ticks || last_standing {
            self.finished = true;
            let winner = if alive.len() == 1 {
                Some(alive[0])
            } else {
                self.tanks
                    .iter()
                    .max_by_key(|t| t.stats.score)
                    .map(|t| t.id)
            };
            self.events.push(GameEvent::MatchEnd { tick, winner });
        }
    }

    fn apply_damage(&mut self, attacker: usize, victim: usize, damage: i32) {
        let tick = self.tick;
        let hp = self.tanks[victim].hp - damage;
        self.tanks[victim].hp = hp.max(0);
        if let Some(a) = self.tanks.get_mut(attacker) {
            a.stats.hits += 1;
            a.stats.damage += damage;
            a.stats.score += SCORE_HIT;
        }
        self.tanks[victim]
            .recent_attackers
            .retain(|&(_, t)| tick.saturating_sub(t) < ASSIST_WINDOW_TICKS);
        self.tanks[victim].recent_attackers.push((attacker, tick));
        self.events.push(GameEvent::Hit {
            tick,
            attacker,
            victim,
            damage,
        });
        if hp <= 0 {
            // 一击必杀：命中即阵亡，且不再复活
            self.tanks[victim].alive = false;
            self.tanks[victim].stats.deaths += 1;
            if let Some(a) = self.tanks.get_mut(attacker) {
                a.stats.kills += 1;
                a.stats.score += SCORE_KILL;
            }
            // 助攻
            let assists: Vec<usize> = self.tanks[victim]
                .recent_attackers
                .iter()
                .map(|&(id, _)| id)
                .filter(|&id| id != attacker)
                .collect();
            for id in assists {
                if let Some(t) = self.tanks.get_mut(id) {
                    t.stats.score += SCORE_ASSIST;
                }
            }
            self.events.push(GameEvent::Kill {
                tick,
                attacker,
                victim,
            });
        }
    }

    /// 排行榜（分数降序）。
    pub fn leaderboard(&self) -> Vec<usize> {
        let mut ids: Vec<usize> = (0..self.tanks.len()).collect();
        ids.sort_by(|&a, &b| {
            self.tanks[b]
                .stats
                .score
                .cmp(&self.tanks[a].stats.score)
                .then(self.tanks[b].stats.kills.cmp(&self.tanks[a].stats.kills))
        });
        ids
    }
}

pub fn normalize_deg(mut d: f32) -> f32 {
    d %= 360.0;
    if d < 0.0 {
        d += 360.0;
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_generates_for_all_difficulties() {
        for d in Difficulty::all() {
            let map = GameMap::generate(12345, d);
            assert!(map.spawns.len() >= 10, "{:?} spawns", d);
            assert!(!map.walls.is_empty());
            for &(x, y) in &map.spawns {
                assert!(
                    !map.circle_hits_wall(x, y, TANK_RADIUS),
                    "spawn in wall {:?}",
                    d
                );
            }
        }
    }

    #[test]
    fn map_is_deterministic_per_seed() {
        let a = GameMap::generate(999, Difficulty::Normal);
        let b = GameMap::generate(999, Difficulty::Normal);
        assert_eq!(a.walls.len(), b.walls.len());
        assert_eq!(a.spawns, b.spawns);
    }

    #[test]
    fn world_runs_and_bullets_fly() {
        let mut w = World::new(42, Difficulty::Easy, 4);
        for _ in 0..200 {
            w.set_action(
                0,
                Action {
                    r#move: 1,
                    turn: 1.0,
                    turret: 0.0,
                    fire: true,
                },
            );
            w.step();
        }
        assert!(w.tick == 200);
        assert!(w.tanks[0].stats.shots > 0);
    }

    #[test]
    fn score_and_kill_work() {
        let mut w = World::new(7, Difficulty::Easy, 2);
        // 把两台坦克摆到空旷处面对面
        let (ax, ay) = w.map.spawns[0];
        let (bx, by) = w.map.spawns[1];
        w.tanks[0].x = ax;
        w.tanks[0].y = ay;
        w.tanks[1].x = ax + 60.0;
        w.tanks[1].y = ay;
        if w.map.circle_hits_wall(w.tanks[1].x, w.tanks[1].y, TANK_RADIUS) {
            return; // 该种子下恰好有墙，跳过
        }
        for _ in 0..400 {
            w.set_action(
                0,
                Action {
                    r#move: 0,
                    turn: 0.0,
                    turret: 0.0,
                    fire: true,
                },
            );
            w.step();
        }
        assert!(w.tanks[0].stats.hits > 0 || w.tanks[1].stats.deaths > 0);
    }

    /// 规则：一击必杀 —— 命中即阵亡，不存在「打残」。
    #[test]
    fn one_hit_kill() {
        assert_eq!(BULLET_DAMAGE, MAX_HP, "子弹伤害必须等于满血");
        let mut w = World::new(7, Difficulty::Easy, 2);
        w.tanks[1].x = w.tanks[0].x + 60.0;
        w.tanks[1].y = w.tanks[0].y;
        if w.map.circle_hits_wall(w.tanks[1].x, w.tanks[1].y, TANK_RADIUS) {
            return;
        }
        let mut killed = false;
        for _ in 0..200 {
            w.set_action(
                0,
                Action {
                    r#move: 0,
                    turn: 0.0,
                    turret: 0.0,
                    fire: true,
                },
            );
            w.step();
            if !w.tanks[1].alive {
                killed = true;
                assert_eq!(w.tanks[1].hp, 0);
                break;
            }
        }
        assert!(killed, "一次命中就必须击毁");
    }

    /// 规则：不复活 —— 阵亡后本局永不回到战场。
    #[test]
    fn no_respawn() {
        let mut w = World::new(7, Difficulty::Easy, 3);
        w.tanks[1].x = w.tanks[0].x + 60.0;
        w.tanks[1].y = w.tanks[0].y;
        if w.map.circle_hits_wall(w.tanks[1].x, w.tanks[1].y, TANK_RADIUS) {
            return;
        }
        for _ in 0..100 {
            w.set_action(
                0,
                Action {
                    r#move: 0,
                    turn: 0.0,
                    turret: 0.0,
                    fire: true,
                },
            );
            w.step();
            if !w.tanks[1].alive {
                break;
            }
        }
        assert!(!w.tanks[1].alive, "前置：1 号应被击毁");
        // 再跑 300 tick（15 秒），远超旧的复活等待
        for _ in 0..300 {
            w.step();
        }
        assert!(!w.tanks[1].alive, "阵亡后不得复活");
        assert_eq!(w.tanks[1].stats.deaths, 1);
    }

    /// 规则：只剩 1 台存活即结束，且胜者是存活者。
    #[test]
    fn match_ends_when_one_left() {
        let mut w = World::new(11, Difficulty::Easy, 2);
        w.tanks[1].x = w.tanks[0].x + 60.0;
        w.tanks[1].y = w.tanks[0].y;
        if w.map.circle_hits_wall(w.tanks[1].x, w.tanks[1].y, TANK_RADIUS) {
            return;
        }
        for _ in 0..300 {
            w.set_action(
                0,
                Action {
                    r#move: 0,
                    turn: 0.0,
                    turret: 0.0,
                    fire: true,
                },
            );
            w.step();
            if w.finished {
                break;
            }
        }
        assert!(w.finished, "只剩一台时应结束对局");
        assert!(w.tanks[0].alive);
        let end = w
            .events
            .iter()
            .find(|e| matches!(e, GameEvent::MatchEnd { .. }));
        assert!(end.is_some(), "应发出 MatchEnd 事件");
        if let Some(GameEvent::MatchEnd { winner, .. }) = end {
            assert_eq!(*winner, Some(0), "胜者应是存活的那台");
        }
    }

    /// 规则：子弹有存活时间，到期自动消失。
    #[test]
    fn bullets_expire_after_ttl() {
        let mut w = World::new(3, Difficulty::Easy, 2);
        // 清空场地干扰：只留 0 号开火，1 号挪远避免命中
        w.tanks[1].x = w.map.width - 80.0;
        w.tanks[1].y = w.map.height - 80.0;
        w.set_action(
            0,
            Action {
                r#move: 0,
                turn: 0.0,
                turret: 0.0,
                fire: true,
            },
        );
        w.step();
        assert!(!w.bullets.is_empty(), "应发射出子弹");
        let ttl = w.bullets[0].ttl;
        assert!(ttl > 0 && ttl <= w.bullet_ttl);

        // 不再开火，等子弹自然消失
        for _ in 0..(w.bullet_ttl + 5) {
            w.set_action(0, Action::default());
            w.step();
        }
        assert!(w.bullets.is_empty(), "子弹到期后必须消失");
    }

    /// 规则：子弹存活 10 秒（= 200 tick），与难度无关。
    #[test]
    fn bullet_ttl_is_ten_seconds() {
        assert_eq!(BULLET_TTL_SECONDS, 10);
        assert_eq!(BULLET_TTL_TICKS, 10 * TICK_RATE);
        for d in Difficulty::all() {
            let w = World::new(1, d, 2);
            assert_eq!(w.bullet_ttl, BULLET_TTL_TICKS, "{:?} 的子弹存活应为 10 秒", d);
        }
    }

    /// 规则：子弹撞墙反弹，而不是消失。
    #[test]
    fn bullets_bounce_off_walls() {
        // 单坦克局：子弹不会命中任何坦克（忽略发射者），便于单独观察反弹
        let mut w = World::new(5, Difficulty::Easy, 1);
        w.bullets.push(Bullet {
            id: 9001,
            owner: 0,
            x: 60.0,
            y: 200.0,
            vx: -8.0,
            vy: 0.0,
            ttl: BULLET_TTL_TICKS,
        });

        let mut bounced = false;
        for _ in 0..30 {
            w.step();
            match w.bullets.iter().find(|b| b.id == 9001) {
                Some(b) => {
                    if b.vx > 0.0 {
                        bounced = true;
                        break;
                    }
                }
                None => break,
            }
        }
        assert!(bounced, "子弹撞墙应反弹（vx 取反）");
        let b = w
            .bullets
            .iter()
            .find(|b| b.id == 9001)
            .expect("反弹后子弹不应消失");
        assert!(b.vx > 0.0, "反弹后应朝反方向飞");
        assert!(!w.map.point_hits_wall(b.x, b.y), "子弹不应卡在墙里");
    }

    /// 规则：反弹只反转撞到的那个轴（贴墙横向飞不应改变 vy）。
    #[test]
    fn bounce_reflects_only_the_hit_axis() {
        let mut w = World::new(5, Difficulty::Easy, 1);
        w.bullets.push(Bullet {
            id: 9002,
            owner: 0,
            x: 60.0,
            y: 200.0,
            vx: -8.0,
            vy: 3.0,
            ttl: BULLET_TTL_TICKS,
        });
        let mut seen = false;
        for _ in 0..30 {
            w.step();
            if let Some(b) = w.bullets.iter().find(|b| b.id == 9002) {
                if b.vx > 0.0 {
                    assert!(b.vy > 0.0, "只撞 X 面时 vy 不应被反转");
                    seen = true;
                    break;
                }
            } else {
                break;
            }
        }
        assert!(seen, "应观察到撞 X 面反弹");
    }
}

//! Canvas 战场渲染器。
//!
//! 视觉对标参考图：浅灰战场 + 深色圆角墙体 + 彩色坦克 + 头顶模型名标签。
//! 注意：web-sys 的 Canvas API 全部是 f64，内部数学用 f32，调用处统一转换。

use crate::types::{MapDto, Snapshot};
use std::collections::HashMap;
use web_sys::CanvasRenderingContext2d;

const BG: &str = "#dcdcdc";
const WALL: &str = "#3a3a40";
const TEXT: &str = "#2b2b30";

#[derive(Default)]
pub struct RenderState {
    pub particles: Vec<Particle>,
    pub prev: HashMap<usize, (f32, f32)>,
    pub floaters: Vec<Floater>,
    pub last_tick: u64,
}

pub struct Particle {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub life: f32,
    pub max: f32,
    pub size: f32,
    pub color: String,
}

pub struct Floater {
    pub x: f32,
    pub y: f32,
    pub text: String,
    pub life: f32,
    pub color: String,
}

#[derive(Clone, Copy, PartialEq)]
pub struct View {
    pub scale: f32,
    pub ox: f32,
    pub oy: f32,
}

impl View {
    pub fn fit(cw: f32, ch: f32, map: &MapDto) -> View {
        let pad = 16.0;
        let sx = (cw - pad * 2.0) / map.width;
        let sy = (ch - pad * 2.0) / map.height;
        let scale = sx.min(sy).max(0.05);
        View {
            scale,
            ox: (cw - map.width * scale) / 2.0,
            oy: (ch - map.height * scale) / 2.0,
        }
    }
}

macro_rules! d {
    ($e:expr) => {
        $e as f64
    };
}

#[allow(unused_must_use)]
pub fn draw(
    ctx: &CanvasRenderingContext2d,
    cw: f32,
    ch: f32,
    snap: &Snapshot,
    map: &MapDto,
    view: View,
    selected: usize,
    st: &mut RenderState,
) {
    ctx.set_fill_style_str("#f4f4f6");
    ctx.fill_rect(0.0, 0.0, d!(cw), d!(ch));

    ctx.save();
    ctx.translate(d!(view.ox), d!(view.oy));
    ctx.scale(d!(view.scale), d!(view.scale));

    ctx.set_fill_style_str(BG);
    ctx.fill_rect(0.0, 0.0, d!(map.width), d!(map.height));

    // 墙体
    ctx.set_fill_style_str(WALL);
    for w in &map.walls {
        round_rect(ctx, w.x, w.y, w.w, w.h, 7.0);
        ctx.fill();
    }

    // 履带痕
    ctx.set_stroke_style_str("rgba(0,0,0,0.06)");
    ctx.set_line_width(6.0);
    for t in &snap.tanks {
        if let Some(&(px, py)) = st.prev.get(&t.id) {
            if t.alive && (px - t.x).abs() + (py - t.y).abs() > 0.5 {
                ctx.begin_path();
                ctx.move_to(d!(px), d!(py));
                ctx.line_to(d!(t.x), d!(t.y));
                ctx.stroke();
            }
        }
    }

    // 子弹
    for b in &snap.bullets {
        ctx.set_fill_style_str("rgba(0,0,0,0.18)");
        ctx.begin_path();
        ctx.arc(d!(b.x + 1.5), d!(b.y + 2.0), 4.2, 0.0, std::f64::consts::TAU);
        ctx.fill();

        ctx.set_fill_style_str("#2a2a2e");
        ctx.begin_path();
        ctx.arc(d!(b.x), d!(b.y), 3.5, 0.0, std::f64::consts::TAU);
        ctx.fill();

        ctx.set_stroke_style_str("rgba(60,60,66,0.35)");
        ctx.set_line_width(2.0);
        ctx.begin_path();
        ctx.move_to(d!(b.x), d!(b.y));
        ctx.line_to(d!(b.x - b.vx * 1.6), d!(b.y - b.vy * 1.6));
        ctx.stroke();
    }

    // 坦克
    for t in &snap.tanks {
        if !t.alive {
            ctx.set_fill_style_str("rgba(60,60,60,0.25)");
            ctx.begin_path();
            ctx.arc(d!(t.x), d!(t.y), 16.0, 0.0, std::f64::consts::TAU);
            ctx.fill();
            continue;
        }

        if t.id == selected {
            ctx.set_stroke_style_str("rgba(46,134,222,0.85)");
            ctx.set_line_width(2.5);
            ctx.begin_path();
            ctx.arc(d!(t.x), d!(t.y), 26.0, 0.0, std::f64::consts::TAU);
            ctx.stroke();
        }

        ctx.set_fill_style_str("rgba(0,0,0,0.16)");
        round_rect(ctx, t.x - 15.0, t.y - 13.0, 32.0, 32.0, 6.0);
        ctx.fill();

        // 车体
        ctx.save();
        ctx.translate(d!(t.x), d!(t.y));
        ctx.rotate(d!(t.heading.to_radians()));
        ctx.set_fill_style_str(&t.color);
        round_rect(ctx, -16.0, -13.0, 32.0, 26.0, 6.0);
        ctx.fill();
        ctx.set_fill_style_str("rgba(0,0,0,0.28)");
        ctx.fill_rect(-16.0, -13.0, 32.0, 5.0);
        ctx.fill_rect(-16.0, 8.0, 32.0, 5.0);
        ctx.restore();

        // 炮塔
        ctx.save();
        ctx.translate(d!(t.x), d!(t.y));
        ctx.rotate(d!(t.turret.to_radians()));
        ctx.set_fill_style_str("#2a2a2e");
        ctx.fill_rect(0.0, -2.5, 24.0, 5.0);
        ctx.set_fill_style_str(&shade(&t.color, 0.82));
        ctx.begin_path();
        ctx.arc(0.0, 0.0, 8.5, 0.0, std::f64::consts::TAU);
        ctx.fill();
        ctx.restore();

        // 头顶标签（规则：不显示血量 —— 一击必杀下血条没有意义）
        // 字号按视口缩放反向补偿：地图缩得再小，模型名也要看得清。
        let label_y = t.y - 34.0;
        let fs = (13.0 / view.scale).clamp(12.0, 30.0);
        ctx.set_font(&format!(
            "600 {:.1}px system-ui, -apple-system, 'Segoe UI', sans-serif",
            fs
        ));
        ctx.set_text_align("center");
        // 白描边，保证在墙体/坦克上也清晰
        ctx.set_line_width(3.0);
        ctx.set_stroke_style_str("rgba(255,255,255,0.85)");
        let _ = ctx.stroke_text(&t.name, d!(t.x), d!(label_y));
        ctx.set_fill_style_str(TEXT);
        let _ = ctx.fill_text(&t.name, d!(t.x), d!(label_y));
    }

    // 粒子
    for p in &mut st.particles {
        p.x += p.vx;
        p.y += p.vy;
        p.life -= 1.0;
        let a = (p.life / p.max).clamp(0.0, 1.0);
        ctx.set_global_alpha(a as f64);
        ctx.set_fill_style_str(&p.color);
        ctx.begin_path();
        ctx.arc(
            d!(p.x),
            d!(p.y),
            d!(p.size * (0.6 + 0.4 * a)),
            0.0,
            std::f64::consts::TAU,
        );
        ctx.fill();
    }
    ctx.set_global_alpha(1.0);
    st.particles.retain(|p| p.life > 0.0);

    // 飘字
    for f in &mut st.floaters {
        f.y -= 0.7;
        f.life -= 1.0;
        let a = (f.life / 40.0).clamp(0.0, 1.0);
        ctx.set_global_alpha(a as f64);
        ctx.set_font("700 14px system-ui, sans-serif");
        ctx.set_text_align("center");
        ctx.set_fill_style_str(&f.color);
        let _ = ctx.fill_text(&f.text, d!(f.x), d!(f.y));
    }
    ctx.set_global_alpha(1.0);
    st.floaters.retain(|f| f.life > 0.0);

    ctx.restore();

    for t in &snap.tanks {
        st.prev.insert(t.id, (t.x, t.y));
    }

    // 横幅
    if snap.finished {
        ctx.set_fill_style_str("rgba(20,20,24,0.55)");
        ctx.fill_rect(0.0, d!(ch / 2.0 - 46.0), d!(cw), 92.0);
        ctx.set_fill_style_str("#ffffff");
        ctx.set_font("700 26px system-ui, sans-serif");
        ctx.set_text_align("center");
        let winner = snap
            .leaderboard
            .first()
            .and_then(|&i| snap.tanks.get(i))
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "—".into());
        let _ = ctx.fill_text(
            &format!("对局结束 · 胜者 {}", winner),
            d!(cw / 2.0),
            d!(ch / 2.0 + 9.0),
        );
    } else if snap.paused {
        ctx.set_fill_style_str("rgba(20,20,24,0.4)");
        ctx.fill_rect(0.0, d!(ch / 2.0 - 34.0), d!(cw), 68.0);
        ctx.set_fill_style_str("#ffffff");
        ctx.set_font("700 22px system-ui, sans-serif");
        ctx.set_text_align("center");
        let _ = ctx.fill_text("已暂停", d!(cw / 2.0), d!(ch / 2.0 + 8.0));
    }
}

pub fn spawn_effects(st: &mut RenderState, snap: &Snapshot) {
    if snap.tick == st.last_tick {
        return;
    }
    st.last_tick = snap.tick;

    for e in &snap.events {
        let kind = e.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "fire" => {
                if let Some(id) = e.get("tank").and_then(|v| v.as_u64()) {
                    if let Some(t) = snap.tanks.get(id as usize) {
                        let rad = t.turret.to_radians();
                        for _ in 0..5 {
                            st.particles.push(Particle {
                                x: t.x + rad.cos() * 22.0,
                                y: t.y + rad.sin() * 22.0,
                                vx: rad.cos() * 2.0 + rand(-1.0, 1.0),
                                vy: rad.sin() * 2.0 + rand(-1.0, 1.0),
                                life: 10.0,
                                max: 10.0,
                                size: 4.0,
                                color: "#ffb347".into(),
                            });
                        }
                    }
                }
            }
            "hit" => {
                if let Some(id) = e.get("victim").and_then(|v| v.as_u64()) {
                    if let Some(t) = snap.tanks.get(id as usize) {
                        for _ in 0..8 {
                            st.particles.push(Particle {
                                x: t.x,
                                y: t.y,
                                vx: rand(-3.0, 3.0),
                                vy: rand(-3.0, 3.0),
                                life: 14.0,
                                max: 14.0,
                                size: 4.5,
                                color: "#ff7b54".into(),
                            });
                        }
                        st.floaters.push(Floater {
                            x: t.x,
                            y: t.y - 44.0,
                            text: "-20".into(),
                            life: 40.0,
                            color: "#d1242f".into(),
                        });
                    }
                }
            }
            "kill" => {
                if let Some(id) = e.get("victim").and_then(|v| v.as_u64()) {
                    if let Some(t) = snap.tanks.get(id as usize) {
                        for _ in 0..26 {
                            st.particles.push(Particle {
                                x: t.x,
                                y: t.y,
                                vx: rand(-5.0, 5.0),
                                vy: rand(-5.0, 5.0),
                                life: 26.0,
                                max: 26.0,
                                size: 6.0,
                                color: "#f85149".into(),
                            });
                        }
                        st.floaters.push(Floater {
                            x: t.x,
                            y: t.y - 50.0,
                            text: "击毁".into(),
                            life: 60.0,
                            color: "#d1242f".into(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

fn rand(lo: f32, hi: f32) -> f32 {
    let r = js_sys::Math::random() as f32;
    lo + (hi - lo) * r
}

#[allow(unused_must_use)]
fn round_rect(ctx: &CanvasRenderingContext2d, x: f32, y: f32, w: f32, h: f32, r: f32) {
    let r = r.min(w / 2.0).min(h / 2.0);
    ctx.begin_path();
    ctx.move_to(d!(x + r), d!(y));
    ctx.line_to(d!(x + w - r), d!(y));
    ctx.quadratic_curve_to(d!(x + w), d!(y), d!(x + w), d!(y + r));
    ctx.line_to(d!(x + w), d!(y + h - r));
    ctx.quadratic_curve_to(d!(x + w), d!(y + h), d!(x + w - r), d!(y + h));
    ctx.line_to(d!(x + r), d!(y + h));
    ctx.quadratic_curve_to(d!(x), d!(y + h), d!(x), d!(y + h - r));
    ctx.line_to(d!(x), d!(y + r));
    ctx.quadratic_curve_to(d!(x), d!(y), d!(x + r), d!(y));
    ctx.close_path();
}

fn shade(hex: &str, k: f32) -> String {
    let h = hex.trim_start_matches('#');
    if h.len() != 6 {
        return hex.to_string();
    }
    let parse = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(128);
    let (r, g, b) = (parse(0), parse(2), parse(4));
    let f = |v: u8| ((v as f32) * k).clamp(0.0, 255.0) as u8;
    format!("#{:02x}{:02x}{:02x}", f(r), f(g), f(b))
}

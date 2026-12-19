//! 沙箱集成测试：真起 Python 子进程。
//! 覆盖：正常脚本、危险代码拦截、超时 kill 重启、热更新不影响旧版本。

use tankcore::sandbox::Sandbox;
use tankcore::{build_ctx, Action, Difficulty, World, BUILTIN_SCRIPT};
use serde_json::json;

fn worker_path() -> String {
    let manifest = env!("CARGO_MANIFEST_DIR");
    format!("{}/../../scripts/worker.py", manifest)
}

fn python() -> String {
    std::env::var("TANK_PYTHON").unwrap_or_else(|_| "python".to_string())
}

#[test]
fn loads_and_runs_builtin_script() {
    let mut sb = Sandbox::spawn(&python(), &worker_path()).expect("spawn");
    sb.load(BUILTIN_SCRIPT).expect("load builtin");
    let world = World::new(42, Difficulty::Easy, 4);
    let ctx = build_ctx(&world, 0, &json!({}));
    let action = sb.tick(&ctx).expect("tick");
    assert!(action.r#move.abs() <= 1);
    assert!(action.turn.abs() <= 15.0);
}

#[test]
fn rejects_dangerous_code() {
    let mut sb = Sandbox::spawn(&python(), &worker_path()).expect("spawn");
    // import
    assert!(sb.load("import os\ndef tick(ctx):\n    return {}\n").is_err());
    // 双下划线
    assert!(sb.load("def tick(ctx):\n    return ctx.__class__\n").is_err());
    // eval
    assert!(sb.load("def tick(ctx):\n    return eval('1')\n").is_err());
    // 缺少 tick
    assert!(sb.load("x = 1\n").is_err());
    // 语法错误
    assert!(sb.load("def tick(ctx)\n    return {}\n").is_err());
}

#[test]
fn rejected_load_keeps_previous_script() {
    let mut sb = Sandbox::spawn(&python(), &worker_path()).expect("spawn");
    let good = "def tick(ctx):\n    return {'move': 1, 'turn': 0, 'turret': 45, 'fire': True}\n";
    sb.load(good).expect("load good");

    // 提交一份坏脚本
    assert!(sb.load("def tick(ctx):\n    import os\n    return {}\n").is_err());

    // 旧脚本必须还在跑
    let world = World::new(1, Difficulty::Easy, 2);
    let ctx = build_ctx(&world, 0, &json!({}));
    let a = sb.tick(&ctx).expect("tick after rejected load");
    assert_eq!(a.r#move, 1);
    assert!(a.fire);
    assert!((a.turret - 45.0).abs() < 0.01);
}

#[test]
fn infinite_loop_is_killed_and_recovered() {
    let mut sb = Sandbox::spawn(&python(), &worker_path()).expect("spawn");
    let good = "def tick(ctx):\n    return {'move': 0, 'turn': 0, 'turret': 90, 'fire': False}\n";
    sb.load(good).expect("load good");

    // 死循环脚本：AST 允许 while，真正的防线是 Rust 侧超时 kill
    let bad = "def tick(ctx):\n    while True:\n        pass\n    return {}\n";
    sb.load(bad).expect("load bad（静态检查允许 while）");

    let world = World::new(1, Difficulty::Easy, 2);
    let ctx = build_ctx(&world, 0, &json!({}));
    assert!(sb.tick(&ctx).is_err(), "死循环必须被超时杀掉");

    // 超时后 worker 被 kill 且 loaded 清空 —— 恢复哪一版由调用方决定
    assert!(sb.tick(&ctx).is_err(), "空白 worker 不应返回动作");

    // 用上一个健康版本恢复
    sb.recover(good).expect("recover");
    let a = sb.tick(&ctx).expect("tick after recover");
    assert!((a.turret - 90.0).abs() < 0.01, "恢复后应跑旧脚本");
}

#[test]
fn script_runtime_error_does_not_kill_worker() {
    let mut sb = Sandbox::spawn(&python(), &worker_path()).expect("spawn");
    sb.load("def tick(ctx):\n    return ctx['nope']['deep']\n")
        .expect("load");
    let world = World::new(1, Difficulty::Easy, 2);
    let ctx = build_ctx(&world, 0, &json!({}));
    assert!(sb.tick(&ctx).is_err());
    // worker 还活着，还能继续跑
    assert!(sb.tick(&ctx).is_err());
    assert!(sb.is_alive());
}

#[test]
fn memory_persists_across_ticks() {
    let mut sb = Sandbox::spawn(&python(), &worker_path()).expect("spawn");
    // 用 turret 传计数（move 会被钳制到 [-1,1]，当不了计数器）
    let code = "def tick(ctx):\n    m = ctx['memory']\n    m['n'] = m.get('n', 0) + 1\n    return {'move': 0, 'turn': 0, 'turret': m['n'] * 10, 'fire': False}\n";
    sb.load(code).expect("load");
    let world = World::new(1, Difficulty::Easy, 2);
    let ctx = build_ctx(&world, 0, &json!({}));
    assert!((sb.tick(&ctx).unwrap().turret - 10.0).abs() < 0.01);
    assert!((sb.tick(&ctx).unwrap().turret - 20.0).abs() < 0.01);
    assert!((sb.tick(&ctx).unwrap().turret - 30.0).abs() < 0.01);
}

#[test]
fn action_is_sanitized() {
    let mut sb = Sandbox::spawn(&python(), &worker_path()).expect("spawn");
    sb.load("def tick(ctx):\n    return {'move': 99, 'turn': 9999, 'turret': -90, 'fire': True}\n")
        .expect("load");
    let world = World::new(1, Difficulty::Easy, 2);
    let ctx = build_ctx(&world, 0, &json!({}));
    let a: Action = sb.tick(&ctx).unwrap();
    assert_eq!(a.r#move, 1, "move 必须被钳制到 [-1,1]");
    assert_eq!(a.turn, 15.0, "turn 必须被钳制到 [-15,15]");
    assert!((a.turret - 270.0).abs() < 0.01, "turret 归一化到 [0,360)");
}

#[test]
fn builtin_script_survives_a_full_match() {
    let mut sb = Sandbox::spawn(&python(), &worker_path()).expect("spawn");
    sb.load(BUILTIN_SCRIPT).expect("load");
    let mut world = World::new(2026, Difficulty::Easy, 4);
    for _ in 0..400 {
        let ctx = build_ctx(&world, 0, &json!({}));
        if let Ok(a) = sb.tick(&ctx) {
            world.set_action(0, a);
        }
        for i in 1..4 {
            let a = tankcore::driver::autopilot(&world, i);
            world.set_action(i, a);
        }
        world.step();
    }
    assert_eq!(world.tick, 400);
    assert!(world.tanks[0].stats.alive_ticks > 0);
}

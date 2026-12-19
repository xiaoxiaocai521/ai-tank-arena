mod render;
mod types;

use gloo_net::http::Request;
use render::{RenderState, View};
use serde_json::json;
use types::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{HtmlCanvasElement, HtmlSelectElement, HtmlTextAreaElement, MessageEvent, WebSocket};
use yew::prelude::*;

fn api_base() -> String {
    let w = web_sys::window().unwrap();
    let loc = w.location();
    format!(
        "{}//{}",
        loc.protocol().unwrap_or_else(|_| "http:".into()),
        loc.host().unwrap_or_else(|_| "localhost:8000".into())
    )
}

fn ws_url() -> String {
    let w = web_sys::window().unwrap();
    let loc = w.location();
    let proto = if loc.protocol().unwrap_or_default() == "https:" {
        "wss:"
    } else {
        "ws:"
    };
    format!("{}//{}/ws", proto, loc.host().unwrap_or_default())
}

fn now_ms() -> f64 {
    web_sys::window()
        .unwrap()
        .performance()
        .unwrap()
        .now()
}

fn event_text(e: &serde_json::Value, snap: &Snapshot) -> String {
    let name = |i: Option<&serde_json::Value>| {
        i.and_then(|v| v.as_u64())
            .and_then(|id| snap.tanks.get(id as usize))
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "?".into())
    };
    match e.get("type").and_then(|v| v.as_str()).unwrap_or("") {
        "fire" => format!("{} 开火", name(e.get("tank"))),
        "hit" => format!(
            "{} 命中 {}",
            name(e.get("attacker")),
            name(e.get("victim"))
        ),
        "kill" => format!(
            "{} 击毁 {}",
            name(e.get("attacker")),
            name(e.get("victim"))
        ),
        "match_end" => "对局结束".to_string(),
        _ => String::new(),
    }
}

#[function_component(App)]
fn app() -> Html {
    let snap_ref = use_mut_ref(|| None::<Snapshot>);
    let map_ref = use_mut_ref(|| None::<MapDto>);
    let render_state = use_mut_ref(RenderState::default);
    let view = use_mut_ref(|| View { scale: 1.0, ox: 0.0, oy: 0.0 });
    let selected_ref = use_mut_ref(|| 0usize);
    let frames = use_mut_ref(|| 0u32);

    let hud = use_state(|| None::<Snapshot>);
    let map = use_state(|| None::<MapDto>);
    let selected = use_state(|| 0usize);
    let script = use_state(|| None::<ScriptResp>);
    let token = use_state(|| None::<TokenDto>);
    let code = use_state(String::new);
    let status = use_state(String::new);
    let difficulty = use_state(|| "normal".to_string());
    let tank_count = use_state(|| 5usize);
    let fps = use_state(|| 0.0f64);
    let providers = use_state(Vec::<ProviderDto>::new);
    let provider_id = use_state(|| "deepseek".to_string());
    let api_key = use_state(String::new);
    let model_list = use_state(Vec::<String>::new);
    let model_choice = use_state(String::new);

    let canvas_ref = use_node_ref();

    // ---------- WebSocket：快照进 ref（Canvas 用），HUD 每 250ms 采样一次 ----------
    {
        let snap_ref = snap_ref.clone();
        use_effect_with((), move |_| {
            let ws = WebSocket::new(&ws_url()).ok();
            if let Some(ws) = ws {
                let sr = snap_ref.clone();
                let onmsg = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
                    if let Ok(s) = e.data().dyn_into::<js_sys::JsString>() {
                        let text: String = s.into();
                        if let Ok(v) = serde_json::from_str::<Snapshot>(&text) {
                            *sr.borrow_mut() = Some(v);
                        }
                    }
                });
                ws.set_onmessage(Some(onmsg.as_ref().unchecked_ref()));
                onmsg.forget();
                // 保活引用
                Box::leak(Box::new(ws));
            }
            || ()
        });
    }

    // ---------- HUD 采样（每 250ms）：快照进 state，附带 fps ----------
    {
        let snap_ref = snap_ref.clone();
        let hud = hud.clone();
        let fps = fps.clone();
        let frames = frames.clone();
        use_effect_with((), move |_| {
            let mut last_frames = 0u32;
            let mut last_t = now_ms();
            let cb = Closure::<dyn FnMut()>::new(move || {
                if let Some(s) = snap_ref.borrow().as_ref() {
                    hud.set(Some(s.clone()));
                }
                let now = now_ms();
                let cur = *frames.borrow();
                let dt = (now - last_t) / 1000.0;
                if dt > 0.0 {
                    fps.set((cur - last_frames) as f64 / dt);
                }
                last_frames = cur;
                last_t = now;
            });
            let id = web_sys::window()
                .unwrap()
                .set_interval_with_callback_and_timeout_and_arguments_0(
                    cb.as_ref().unchecked_ref(),
                    250,
                )
                .unwrap();
            cb.forget();
            move || {
                web_sys::window().unwrap().clear_interval_with_handle(id);
            }
        });
    }

    // ---------- Canvas 渲染循环 ----------
    {
        let canvas_ref = canvas_ref.clone();
        let snap_ref = snap_ref.clone();
        let map_ref = map_ref.clone();
        let render_state = render_state.clone();
        let view = view.clone();
        let selected_ref = selected_ref.clone();
        let frames = frames.clone();
        use_effect_with((), move |_| {
            let cb = Closure::<dyn FnMut()>::new(move || {
                let Some(canvas) = canvas_ref.cast::<HtmlCanvasElement>() else {
                    return;
                };
                let cw = canvas.client_width() as f32;
                let ch = canvas.client_height() as f32;
                if cw < 10.0 || ch < 10.0 {
                    return;
                }
                if canvas.width() as f32 != cw || canvas.height() as f32 != ch {
                    canvas.set_width(cw as u32);
                    canvas.set_height(ch as u32);
                }
                let Ok(Some(ctx)) = canvas.get_context("2d") else {
                    return;
                };
                let ctx: web_sys::CanvasRenderingContext2d = ctx.unchecked_into();

                let snap = snap_ref.borrow();
                let map = map_ref.borrow();
                if let (Some(snap), Some(map)) = (snap.as_ref(), map.as_ref()) {
                    let mut v = *view.borrow();
                    if v.scale <= 0.0 {
                        v = View::fit(cw, ch, map);
                        *view.borrow_mut() = v;
                    }
                    let mut st = render_state.borrow_mut();
                    render::spawn_effects(&mut st, snap);
                    render::draw(&ctx, cw, ch, snap, map, v, *selected_ref.borrow(), &mut st);
                }
                *frames.borrow_mut() += 1;
            });
            let win = web_sys::window().unwrap();
            let id = win
                .set_interval_with_callback_and_timeout_and_arguments_0(
                    cb.as_ref().unchecked_ref(),
                    16,
                )
                .unwrap();
            cb.forget();
            move || {
                win.clear_interval_with_handle(id);
            }
        });
    }

    // ---------- 选中坦克变化时拉脚本与令牌 ----------
    {
        let script = script.clone();
        let token = token.clone();
        let code = code.clone();
        let selected_ref = selected_ref.clone();
        use_effect_with(*selected, move |sel| {
            *selected_ref.borrow_mut() = *sel;
            let sel = *sel;
            wasm_bindgen_futures::spawn_local(async move {
                let url = format!("{}/api/tanks/{}/script", api_base(), sel);
                if let Ok(resp) = Request::get(&url).send().await {
                    if let Ok(v) = resp.json::<ScriptResp>().await {
                        code.set(v.code.clone());
                        script.set(Some(v));
                    }
                }
                let url = format!("{}/api/tanks/{}/token", api_base(), sel);
                if let Ok(resp) = Request::get(&url).send().await {
                    if let Ok(v) = resp.json::<TokenDto>().await {
                        token.set(Some(v));
                    }
                }
            });
            || ()
        });
    }

    // ---------- 预置服务商 ----------
    {
        let providers = providers.clone();
        use_effect_with((), move |_| {
            wasm_bindgen_futures::spawn_local(async move {
                let url = format!("{}/api/providers", api_base());
                if let Ok(resp) = Request::get(&url).send().await {
                    #[derive(serde::Deserialize)]
                    struct R {
                        providers: Vec<ProviderDto>,
                    }
                    if let Ok(v) = resp.json::<R>().await {
                        providers.set(v.providers);
                    }
                }
            });
            || ()
        });
    }

    // ---------- 首屏水合：服务端已有对局时直接接上，不用重新开局 ----------
    {
        let map = map.clone();
        let map_ref = map_ref.clone();
        let hud = hud.clone();
        let view = view.clone();
        let difficulty = difficulty.clone();
        let tank_count = tank_count.clone();
        use_effect_with((), move |_| {
            wasm_bindgen_futures::spawn_local(async move {
                let base = api_base();
                let map_url = format!("{}/api/map", base);
                let state_url = format!("{}/api/state", base);
                if let Ok(resp) = Request::get(&map_url).send().await {
                    if let Ok(v) = resp.json::<MapDto>().await {
                        if v.width > 0.0 {
                            *map_ref.borrow_mut() = Some(v.clone());
                            *view.borrow_mut() = View { scale: 0.0, ox: 0.0, oy: 0.0 };
                            map.set(Some(v));
                        }
                    }
                }
                if let Ok(resp) = Request::get(&state_url).send().await {
                    if let Ok(v) = resp.json::<Snapshot>().await {
                        if !v.tanks.is_empty() {
                            // 控件与运行中的对局对齐，避免「界面显示普通、实际在跑困难」
                            difficulty.set(v.difficulty.clone());
                            tank_count.set(v.tanks.len());
                            hud.set(Some(v));
                        }
                    }
                }
            });
            || ()
        });
    }

    // ---------- 事件回调 ----------
    let on_setup = {
        let difficulty = difficulty.clone();
        let tank_count = tank_count.clone();
        let map = map.clone();
        let map_ref = map_ref.clone();
        let snap_ref = snap_ref.clone();
        let hud = hud.clone();
        let status = status.clone();
        let view = view.clone();
        let selected = selected.clone();
        Callback::from(move |_: MouseEvent| {
            let difficulty = difficulty.clone();
            let tank_count = tank_count.clone();
            let map = map.clone();
            let map_ref = map_ref.clone();
            let snap_ref = snap_ref.clone();
            let hud = hud.clone();
            let status = status.clone();
            let view = view.clone();
            let selected = selected.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let url = format!("{}/api/match/setup", api_base());
                let body = json!({
                    "difficulty": *difficulty,
                    "tanks": *tank_count,
                });
                match Request::post(&url).json(&body).unwrap().send().await {
                    Ok(resp) => {
                        #[derive(serde::Deserialize)]
                        struct R {
                            ok: bool,
                            snapshot: Snapshot,
                            map: MapDto,
                        }
                        match resp.json::<R>().await {
                            Ok(v) => {
                                *map_ref.borrow_mut() = Some(v.map.clone());
                                *snap_ref.borrow_mut() = Some(v.snapshot.clone());
                                *view.borrow_mut() = View {
                                    scale: 0.0,
                                    ox: 0.0,
                                    oy: 0.0,
                                };
                                map.set(Some(v.map));
                                hud.set(Some(v.snapshot));
                                selected.set(0);
                                status.set("大厅已创建：把 MCP 端点与令牌发给各 agent，全部接入后才能开打".into());
                            }
                            Err(e) => status.set(format!("解析失败: {}", e)),
                        }
                    }
                    Err(e) => status.set(format!("创建大厅失败: {}", e)),
                }
            });
        })
    };

    let on_start = {
        let status = status.clone();
        let hud = hud.clone();
        let snap_ref = snap_ref.clone();
        Callback::from(move |_: MouseEvent| {
            let status = status.clone();
            let hud = hud.clone();
            let snap_ref = snap_ref.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let url = format!("{}/api/match/start", api_base());
                match Request::post(&url).send().await {
                    Ok(resp) => {
                        #[derive(serde::Deserialize)]
                        struct R {
                            ok: bool,
                            snapshot: Option<Snapshot>,
                            error: Option<String>,
                        }
                        match resp.json::<R>().await {
                            Ok(v) if v.ok => {
                                if let Some(s) = v.snapshot {
                                    *snap_ref.borrow_mut() = Some(s.clone());
                                    hud.set(Some(s));
                                }
                                status.set("对局开始".into());
                            }
                            Ok(v) => status.set(v.error.unwrap_or_else(|| "无法开始".into())),
                            Err(e) => status.set(format!("解析失败: {}", e)),
                        }
                    }
                    Err(e) => status.set(format!("开始失败: {}", e)),
                }
            });
        })
    };

    let on_pause = {
        let status = status.clone();
        Callback::from(move |_: MouseEvent| {
            let status = status.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let url = format!("{}/api/match/pause", api_base());
                let _ = Request::post(&url).send().await;
                status.set("已切换暂停".into());
            });
        })
    };

    let on_stop = {
        let status = status.clone();
        let hud = hud.clone();
        let snap_ref = snap_ref.clone();
        let map_ref = map_ref.clone();
        let map = map.clone();
        Callback::from(move |_: MouseEvent| {
            let status = status.clone();
            let hud = hud.clone();
            let snap_ref = snap_ref.clone();
            let map_ref = map_ref.clone();
            let map = map.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let url = format!("{}/api/match/stop", api_base());
                let _ = Request::post(&url).send().await;
                *snap_ref.borrow_mut() = None;
                *map_ref.borrow_mut() = None;
                hud.set(None);
                map.set(None);
                status.set("已停止".into());
            });
        })
    };

    let on_submit = {
        let selected = selected.clone();
        let code = code.clone();
        let status = status.clone();
        let script = script.clone();
        Callback::from(move |_: MouseEvent| {
            let sel = *selected;
            let code = code.clone();
            let status = status.clone();
            let script = script.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let url = format!("{}/api/tanks/{}/script", api_base(), sel);
                let body = json!({"code": *code, "note": "界面提交"});
                match Request::post(&url).json(&body).unwrap().send().await {
                    Ok(resp) => {
                        #[derive(serde::Deserialize)]
                        struct R {
                            ok: bool,
                            version: Option<u32>,
                            error: Option<String>,
                        }
                        match resp.json::<R>().await {
                            Ok(v) if v.ok => status.set(format!("已生效 v{}", v.version.unwrap_or(0))),
                            Ok(v) => status.set(format!(
                                "被拒：{}（旧版本继续运行）",
                                v.error.unwrap_or_default()
                            )),
                            Err(e) => status.set(format!("解析失败: {}", e)),
                        }
                        // 刷新版本列表
                        let u2 = format!("{}/api/tanks/{}/script", api_base(), sel);
                        if let Ok(r2) = Request::get(&u2).send().await {
                            if let Ok(v) = r2.json::<ScriptResp>().await {
                                script.set(Some(v));
                            }
                        }
                    }
                    Err(e) => status.set(format!("提交失败: {}", e)),
                }
            });
        })
    };

    let on_rollback = {
        let selected = selected.clone();
        let status = status.clone();
        let script = script.clone();
        let code = code.clone();
        Callback::from(move |v: u32| {
            let sel = *selected;
            let status = status.clone();
            let script = script.clone();
            let code = code.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let url = format!("{}/api/tanks/{}/script/rollback", api_base(), sel);
                let body = json!({"version": v});
                match Request::post(&url).json(&body).unwrap().send().await {
                    Ok(_) => status.set(format!("已回滚到 v{}", v)),
                    Err(e) => status.set(format!("回滚失败: {}", e)),
                }
                let u2 = format!("{}/api/tanks/{}/script", api_base(), sel);
                if let Ok(r2) = Request::get(&u2).send().await {
                    if let Ok(v) = r2.json::<ScriptResp>().await {
                        code.set(v.code.clone());
                        script.set(Some(v));
                    }
                }
            });
        })
    };

    let on_fetch_models = {
        let provider_id = provider_id.clone();
        let api_key = api_key.clone();
        let model_list = model_list.clone();
        let status = status.clone();
        let providers = providers.clone();
        Callback::from(move |_: MouseEvent| {
            let pid = (*provider_id).clone();
            let key = (*api_key).clone();
            let model_list = model_list.clone();
            let status = status.clone();
            let providers = providers.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let Some(p) = providers.iter().find(|p| p.id == pid).cloned() else {
                    status.set("未找到服务商".into());
                    return;
                };
                let url = format!("{}/api/providers/models", api_base());
                let body = json!({
                    "base_url": p.base_url,
                    "api_key": key,
                    "protocol": p.protocol,
                });
                match Request::post(&url).json(&body).unwrap().send().await {
                    Ok(resp) => {
                        #[derive(serde::Deserialize)]
                        struct R {
                            ok: bool,
                            models: Vec<String>,
                            error: Option<String>,
                        }
                        match resp.json::<R>().await {
                            Ok(v) if v.ok => {
                                status.set(format!("拉到 {} 个模型", v.models.len()));
                                model_list.set(v.models);
                            }
                            Ok(v) => status.set(format!("失败：{}", v.error.unwrap_or_default())),
                            Err(e) => status.set(format!("解析失败: {}", e)),
                        }
                    }
                    Err(e) => status.set(format!("请求失败: {}", e)),
                }
            });
        })
    };

    let on_bind_model = {
        let selected = selected.clone();
        let provider_id = provider_id.clone();
        let model_choice = model_choice.clone();
        let status = status.clone();
        Callback::from(move |_: MouseEvent| {
            let sel = *selected;
            let model = format!("{}/{}", *provider_id, *model_choice);
            let status = status.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let url = format!("{}/api/tanks/{}/model", api_base(), sel);
                let body = json!({"model": model});
                match Request::post(&url).json(&body).unwrap().send().await {
                    Ok(_) => status.set(format!("已绑定 {}", model)),
                    Err(e) => status.set(format!("绑定失败: {}", e)),
                }
            });
        })
    };

    // ---------- 内置 Agent：绑定并让模型真正上场写脚本 ----------
    let on_bind_agent = {
        let selected = selected.clone();
        let provider_id = provider_id.clone();
        let api_key = api_key.clone();
        let model_choice = model_choice.clone();
        let status = status.clone();
        let providers = providers.clone();
        Callback::from(move |_: MouseEvent| {
            let sel = *selected;
            let pid = (*provider_id).clone();
            let key = (*api_key).clone();
            let model = (*model_choice).clone();
            let status = status.clone();
            let providers = providers.clone();
            if model.trim().is_empty() {
                status.set("请先选择模型".into());
                return;
            }
            wasm_bindgen_futures::spawn_local(async move {
                // 从预置服务商里查 base_url 与协议
                let found = providers.iter().find(|p| p.id == pid).cloned();
                let Some(p) = found else {
                    status.set(format!("未知服务商 {}", pid));
                    return;
                };
                let url = format!("{}/api/tanks/{}/agent", api_base(), sel);
                let body = json!({
                    "base_url": p.base_url,
                    "api_key": key,
                    "protocol": p.protocol,
                    "model": model,
                });
                match Request::post(&url).json(&body).unwrap().send().await {
                    Ok(resp) => {
                        #[derive(serde::Deserialize)]
                        struct R {
                            ok: bool,
                            message: Option<String>,
                            error: Option<String>,
                        }
                        match resp.json::<R>().await {
                            Ok(v) if v.ok => status.set(
                                v.message.unwrap_or_else(|| "内置 Agent 已启动".into()),
                            ),
                            Ok(v) => status.set(format!(
                                "绑定失败: {}",
                                v.error.unwrap_or_else(|| "未知错误".into())
                            )),
                            Err(e) => status.set(format!("解析失败: {}", e)),
                        }
                    }
                    Err(e) => status.set(format!("请求失败: {}", e)),
                }
            });
        })
    };

    let on_stop_agent = {
        let selected = selected.clone();
        let status = status.clone();
        Callback::from(move |_: MouseEvent| {
            let sel = *selected;
            let status = status.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let url = format!("{}/api/tanks/{}/agent", api_base(), sel);
                match Request::delete(&url).send().await {
                    Ok(_) => status.set("内置 Agent 已停止".into()),
                    Err(e) => status.set(format!("停止失败: {}", e)),
                }
            });
        })
    };

    // ---------- 视图 ----------
    let snap_opt = (*hud).clone();
    let time_left = snap_opt.as_ref().map(|s| s.time_left).unwrap_or(0.0);
    let mm = (time_left / 60.0) as u32;
    let ss = (time_left % 60.0) as u32;

    let started = snap_opt.as_ref().map(|s| s.started).unwrap_or(false);
    let can_start = snap_opt.as_ref().map(|s| s.can_start && !s.started).unwrap_or(false);
    let unconnected_count = snap_opt.as_ref().map(|s| s.unconnected.len()).unwrap_or(0);
    let no_script_count = snap_opt
        .as_ref()
        .map(|s| s.without_custom_script.len())
        .unwrap_or(0);

    // 选中坦克的 Agent 运行态
    let agent_panel_html = {
        let a = snap_opt
            .as_ref()
            .and_then(|s| s.tanks.get(*selected))
            .cloned();
        move || -> Html {
            let Some(t) = a else { return html! {} };
            if !t.builtin_agent {
                return html! {
                    <div class="muted">{ "该坦克未绑定内置 Agent。绑定后模型会自己写脚本上场。" }</div>
                };
            }
            let a = t.agent.clone();
            let status_cls = a.status.clone();
            let status_text = match a.status.as_str() {
                "thinking" => "思考中…",
                "ok" => "已提交脚本",
                "error" => "出错",
                _ => "待命",
            };
            let rounds_text = format!(
                "{} 轮 · 提交 {} 次 · 耗时 {} ms",
                a.rounds, a.submitted, a.last_latency_ms
            );
            html! {
                <div class="agent-box">
                    <div class="agent-row">
                        <span class="k">{ "状态" }</span>
                        <span class={classes!("agent-status", status_cls)}>{ status_text }</span>
                    </div>
                    <div class="agent-row">
                        <span class="k">{ "思考轮次" }</span>
                        <span>{ rounds_text }</span>
                    </div>
                    if let Some(err) = a.last_error.clone() {
                        <div class="agent-err">{ err }</div>
                    }
                    if let Some(th) = a.last_thought.clone() {
                        <div class="agent-thought">{ th }</div>
                    }
                </div>
            }
        }
    }();

    let leaderboard = {
        let s = snap_opt.clone();
        move || -> Vec<TankDto> {
            let Some(s) = s.as_ref() else { return vec![] };
            let mut v: Vec<TankDto> = s.tanks.clone();
            v.sort_by(|a, b| b.stats.score.cmp(&a.stats.score));
            v
        }
    }();

    let events_html = {
        let s = snap_opt.clone();
        move || -> Html {
            let Some(s) = s.as_ref() else { return html! {} };
            let mut items: Vec<String> = s
                .recent_events
                .iter()
                .map(|e| event_text(e, s))
                .filter(|t| !t.is_empty())
                .collect();
            items.reverse();
            items.truncate(14);
            if items.is_empty() {
                return html! { <div class="muted">{ "暂无战报" }</div> };
            }
            html! {
                <ul class="events">
                    { for items.iter().map(|t| html!{ <li>{ t }</li> }) }
                </ul>
            }
        }
    }();

    let slots_html = {
        let s = snap_opt.clone();
        let selected = selected.clone();
        move || -> Html {
            let Some(s) = s.as_ref() else { return html! {} };
            html! {
                <div class="slots">
                { for s.tanks.iter().map(|t| {
                    let sel = *selected;
                    let no_script = s.without_custom_script.contains(&t.id);
                    let ready = t.agent_connected && !no_script;
                    // 内置 Agent 优先显示运行态，外置 Agent 显示接入/脚本状态
                    let label = if t.agent.enabled {
                        match t.agent.status.as_str() {
                            "thinking" => "思考中…",
                            "ok" => "已提交",
                            "error" => "出错",
                            _ => "待命",
                        }
                    } else if !t.agent_connected {
                        "未接入"
                    } else if no_script {
                        "待交脚本"
                    } else {
                        "就绪"
                    };
                    let onclick = {
                        let selected = selected.clone();
                        let id = t.id;
                        Callback::from(move |_: MouseEvent| selected.set(id))
                    };
                    let tip = if t.agent.enabled {
                        format!(
                            "内置 Agent · 思考 {} 轮 · 提交 {} 次 · 耗时 {}ms",
                            t.agent.rounds, t.agent.submitted, t.agent.last_latency_ms
                        )
                    } else {
                        t.agent_name.clone().unwrap_or_default()
                    };
                    html!{
                        <button
                            class={classes!(
                                "slot",
                                (t.id == sel).then_some("active"),
                                ready.then_some("online"),
                                (t.agent.enabled && t.agent.status == "error").then_some("err"),
                                (t.agent.enabled && t.agent.status == "thinking").then_some("busy")
                            )}
                            style={format!("--c:{}", t.color)}
                            {onclick}
                            title={tip}
                        >
                            <span class="dot"></span>
                            <span class="slot-name">{ t.name.clone() }</span>
                            <span class="slot-agent">{ label }</span>
                        </button>
                    }
                }) }
                </div>
            }
        }
    }();

    let versions_html = {
        let script = script.clone();
        let on_rollback = on_rollback.clone();
        move || -> Html {
            let Some(sc) = script.as_ref() else {
                return html! { <div class="muted">{ "未选择坦克" }</div> };
            };
            html! {
                <ul class="versions">
                { for sc.versions.iter().rev().take(12).map(|v| {
                    let ver = v.version;
                    let cb = on_rollback.clone();
                    let onclick = Callback::from(move |_: MouseEvent| cb.emit(ver));
                    let is_active = v.version == sc.active_version;
                    html!{
                        <li class={classes!(v.status.clone(), is_active.then_some("current"))}>
                            <span class="vnum">{ format!("v{}", v.version) }</span>
                            <span class="vnote">{ v.note.clone() }</span>
                            <span class="vauthor">{ v.author.clone() }</span>
                            if v.status == "rejected" {
                                <span class="verr" title={v.error.clone().unwrap_or_default()}>{ "被拒" }</span>
                            } else if is_active {
                                <span class="vok">{ "生效中" }</span>
                            } else {
                                <button class="mini" {onclick}>{ "回滚" }</button>
                            }
                        </li>
                    }
                }) }
                </ul>
            }
        }
    }();

    let token_html = {
        let token = token.clone();
        move || -> Html {
            let Some(t) = token.as_ref() else { return html! {} };
            let full = format!("{}{}", api_base(), t.endpoint);
            html! {
                <div class="token">
                    <div class="token-row">
                        <span class="k">{ "端点" }</span>
                        <code>{ full }</code>
                    </div>
                    <div class="token-row">
                        <span class="k">{ "令牌" }</span>
                        <code>{ t.token.clone().unwrap_or_default() }</code>
                    </div>
                    <div class="muted">{ "外置 Agent 用 Authorization: Bearer <令牌> 接入，只能操作本台坦克。" }</div>
                </div>
            }
        }
    }();

    let on_code_input = {
        let code = code.clone();
        Callback::from(move |e: InputEvent| {
            let ta: HtmlTextAreaElement = e.target_unchecked_into();
            code.set(ta.value());
        })
    };

    let on_diff_change = {
        let difficulty = difficulty.clone();
        Callback::from(move |e: Event| {
            let s: HtmlSelectElement = e.target_unchecked_into();
            difficulty.set(s.value());
        })
    };

    let on_count_change = {
        let tank_count = tank_count.clone();
        Callback::from(move |e: Event| {
            let s: HtmlSelectElement = e.target_unchecked_into();
            tank_count.set(s.value().parse().unwrap_or(5));
        })
    };

    let on_provider_change = {
        let provider_id = provider_id.clone();
        Callback::from(move |e: Event| {
            let s: HtmlSelectElement = e.target_unchecked_into();
            provider_id.set(s.value());
        })
    };

    let on_key_input = {
        let api_key = api_key.clone();
        Callback::from(move |e: InputEvent| {
            let i: web_sys::HtmlInputElement = e.target_unchecked_into();
            api_key.set(i.value());
        })
    };

    let on_model_change = {
        let model_choice = model_choice.clone();
        Callback::from(move |e: Event| {
            let s: HtmlSelectElement = e.target_unchecked_into();
            model_choice.set(s.value());
        })
    };

    html! {
        <div class="app">
            <header class="topbar">
                <div class="brand">{ "AI 坦克竞技场" }</div>
                <div class="ctl">
                    <label>{ "难度" }
                        <select onchange={on_diff_change}>
                            <option value="easy" selected={*difficulty=="easy"}>{ "简单 1400×920" }</option>
                            <option value="normal" selected={*difficulty=="normal"}>{ "普通 1800×1160" }</option>
                            <option value="hard" selected={*difficulty=="hard"}>{ "困难 2400×1520" }</option>
                            <option value="hell" selected={*difficulty=="hell"}>{ "地狱 3200×2000" }</option>
                        </select>
                    </label>
                    <label>{ "坦克" }
                        <select onchange={on_count_change}>
                            { for (1..=10).map(|n| html!{
                                <option value={n.to_string()} selected={*tank_count==n}>{ n }</option>
                            }) }
                        </select>
                    </label>
                    <button onclick={on_setup}>{ "创建大厅" }</button>
                    <button
                        class="primary"
                        onclick={on_start}
                        disabled={!can_start}
                        title={if can_start { "所有坦克已接入 agent".to_string() } else { format!("还有 {} 台未接入 agent", unconnected_count) }}
                    >
                        { if started { "对局进行中" } else { "开始对局" } }
                    </button>
                    <button onclick={on_pause}>{ "暂停/继续" }</button>
                    <button onclick={on_stop}>{ "停止" }</button>
                </div>
                <div class="hud">
                    <span class="chip rule">{ "一击必杀" }</span>
                    <span class="chip rule">{ "不复活" }</span>
                    <span class="chip rule">{ "子弹限时" }</span>
                    if let Some(s) = snap_opt.as_ref() {
                        <span class="chip">{ format!("种子 {}", s.seed % 1000000) }</span>
                        <span class="chip">{ difficulty_label(&s.difficulty) }</span>
                        <span class="chip big">{ format!("{:02}:{:02}", mm, ss) }</span>
                        <span class="chip">{ format!("子弹 {}", s.bullets.len()) }</span>
                        <span class="chip">{ format!("帧 {}", s.tick) }</span>
                        <span class={classes!("chip", if s.can_start { "ok" } else { "warn" })}>
                            { format!("接入 {}/{}", s.tanks.len() - s.unconnected.len(), s.tanks.len()) }
                        </span>
                        <span class={classes!("chip", if s.without_custom_script.is_empty() { "ok" } else { "warn" })}>
                            { format!("脚本 {}/{}", s.tanks.len() - s.without_custom_script.len(), s.tanks.len()) }
                        </span>
                    } else {
                        <span class="chip">{ "未创建大厅" }</span>
                    }
                    <span class="chip">{ format!("{:.0} fps", *fps) }</span>
                    <span class="status">{ &*status }</span>
                </div>
            </header>

            <div class="body">
                <aside class="left">
                    <section>
                        <h3>{ "排行榜" }</h3>
                        <table class="lb">
                            <thead><tr><th></th><th>{ "名称" }</th><th>{ "分" }</th><th>{ "杀" }</th><th>{ "亡" }</th><th>{ "命中" }</th></tr></thead>
                            <tbody>
                            { for leaderboard.iter().enumerate().map(|(i,t)| html!{
                                <tr class={classes!((!t.alive).then_some("dead"))}>
                                    <td class="rank">{ i+1 }</td>
                                    <td><span class="dot" style={format!("background:{}", t.color)}></span>{ t.name.clone() }
                                        if !t.alive { <span class="dead-tag">{ "阵亡" }</span> }
                                    </td>
                                    <td class="num">{ t.stats.score }</td>
                                    <td class="num">{ t.stats.kills }</td>
                                    <td class="num">{ t.stats.deaths }</td>
                                    <td class="num">{ format!("{:.0}%", t.stats.accuracy()) }</td>
                                </tr>
                            }) }
                            </tbody>
                        </table>
                    </section>
                    <section>
                        <h3>{ "战报" }</h3>
                        { events_html }
                    </section>
                    <section>
                        <h3>{ "模型接入" }</h3>
                        <div class="form">
                            <select onchange={on_provider_change}>
                                { for providers.iter().map(|p| html!{
                                    <option value={p.id.clone()} selected={*provider_id==p.id}>{ &p.name }</option>
                                }) }
                            </select>
                            <input type="password" placeholder="API Key" value={(*api_key).clone()} oninput={on_key_input} />
                            <button onclick={on_fetch_models}>{ "获取模型列表" }</button>
                            <select onchange={on_model_change}>
                                <option value="">{ "— 选择模型 —" }</option>
                                { for model_list.iter().map(|m| html!{
                                    <option value={m.clone()} selected={*model_choice==*m}>{ m }</option>
                                }) }
                            </select>
                            <button onclick={on_bind_model}>{ "绑定到选中坦克" }</button>
                            <div class="muted">{ format!("预置 {} 个服务商，支持自定义 base_url（接口 /api/providers/models）", providers.len()) }</div>
                        </div>
                    </section>
                </aside>

                <main class="arena">
                    <canvas ref={canvas_ref}></canvas>
                    if snap_opt.is_some() && !started {
                        <div class="lobby-hint">
                            <b>{ "大厅阶段 · 等待 agent 就位" }</b>
                            <span>
                                { format!("① 未接入 agent：{} 台　② 未提交脚本：{} 台", unconnected_count, no_script_count) }
                            </span>
                            <span>
                                { "把右侧「MCP 接入」的端点与令牌发给各 agent（Authorization: Bearer <令牌>）。每台都要先握手接入，并调用 submit_script 提交一份非默认脚本，全部就位后才能开打。" }
                            </span>
                        </div>
                    }
                    { slots_html }
                </main>

                <aside class="right">
                    <section>
                        <h3>{ format!("脚本 · 坦克 {}", *selected + 1) }</h3>
                        <textarea
                            class="editor"
                            spellcheck="false"
                            value={(*code).clone()}
                            oninput={on_code_input}
                        />
                        <div class="row">
                            <button class="primary" onclick={on_submit}>{ "提交并热更新" }</button>
                            <span class="muted">{ "未通过校验时旧版本继续运行" }</span>
                        </div>
                    </section>
                    <section>
                        <h3>{ "版本历史" }</h3>
                        { versions_html }
                    </section>
                    <section>
                        <h3>{ format!("内置 Agent · 坦克 {}", *selected + 1) }</h3>
                        { agent_panel_html }
                        <div class="row">
                            <button class="primary" onclick={on_bind_agent}>
                                { "绑定模型并上场" }
                            </button>
                            <button onclick={on_stop_agent}>{ "停止" }</button>
                        </div>
                        <div class="muted">
                            { "绑定后模型会自己写 tick(ctx) 脚本：大厅阶段先出一版保命脚本，开打后每 20 秒迭代一次。走与 MCP 相同的提交通道，被拒时旧版本继续跑。" }
                        </div>
                    </section>
                    <section>
                        <h3>{ "MCP 接入" }</h3>
                        { token_html }
                    </section>
                </aside>
            </div>
        </div>
    }
}

fn main() {
    yew::Renderer::<App>::new().render();
}

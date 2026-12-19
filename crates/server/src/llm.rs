//! AI 模型接入（需求 3）：18 个预置服务商 + 自定义 API + 拉取模型列表 + 多选绑定。

use crate::state::Shared;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// OpenAI 兼容（绝大多数国内服务商）
    Openai,
    Anthropic,
    Gemini,
}

#[derive(Debug, Clone, Serialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub protocol: Protocol,
    pub preset: bool,
    /// 填 key 时是否需要额外说明
    pub hint: &'static str,
}

pub fn presets() -> Vec<Provider> {
    let mk = |id: &str, name: &str, base: &str, proto: Protocol, hint: &'static str| Provider {
        id: id.into(),
        name: name.into(),
        base_url: base.into(),
        protocol: proto,
        preset: true,
        hint,
    };
    vec![
        mk("openai", "OpenAI", "https://api.openai.com/v1", Protocol::Openai, "sk-..."),
        mk("anthropic", "Anthropic Claude", "https://api.anthropic.com/v1", Protocol::Anthropic, "sk-ant-..."),
        mk("gemini", "Google Gemini", "https://generativelanguage.googleapis.com/v1beta", Protocol::Gemini, "AIza..."),
        mk("deepseek", "DeepSeek", "https://api.deepseek.com/v1", Protocol::Openai, "sk-..."),
        mk("doubao", "豆包 · 火山方舟", "https://ark.cn-beijing.volces.com/api/v3", Protocol::Openai, "方舟 API Key，模型填推理接入点 ID"),
        mk("qwen", "通义千问 · 阿里百炼", "https://dashscope.aliyuncs.com/compatible-mode/v1", Protocol::Openai, "sk-..."),
        mk("kimi", "Moonshot Kimi", "https://api.moonshot.cn/v1", Protocol::Openai, "sk-..."),
        mk("zhipu", "智谱 GLM", "https://open.bigmodel.cn/api/paas/v4", Protocol::Openai, "含点号的 key"),
        mk("minimax", "MiniMax", "https://api.minimaxi.com/v1", Protocol::Openai, "Bearer key"),
        mk("xai", "xAI Grok", "https://api.x.ai/v1", Protocol::Openai, "xai-..."),
        mk("openrouter", "OpenRouter", "https://openrouter.ai/api/v1", Protocol::Openai, "sk-or-..."),
        mk("siliconflow", "硅基流动", "https://api.siliconflow.cn/v1", Protocol::Openai, "sk-..."),
        mk("groq", "Groq", "https://api.groq.com/openai/v1", Protocol::Openai, "gsk_..."),
        mk("hunyuan", "腾讯混元", "https://api.hunyuan.cloud.tencent.com/v1", Protocol::Openai, "SecretId:SecretKey 或 API Key"),
        mk("qianfan", "百度千帆", "https://qianfan.baidubce.com/v2", Protocol::Openai, "Bearer key"),
        mk("spark", "讯飞星火", "https://spark-api-open.xf-yun.com/v1", Protocol::Openai, "Bearer key"),
        mk("azure", "Azure OpenAI", "https://YOUR-RESOURCE.openai.azure.com/openai/deployments/YOUR-DEPLOYMENT", Protocol::Openai, "需自行改 base_url"),
        mk("ollama", "Ollama 本地", "http://localhost:11434/v1", Protocol::Openai, "无需 key，填任意值"),
    ]
}

#[derive(Debug, Deserialize)]
pub struct EndpointReq {
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_protocol")]
    pub protocol: Protocol,
    /// 测试时使用的模型
    #[serde(default)]
    pub model: Option<String>,
}

fn default_protocol() -> Protocol {
    Protocol::Openai
}

#[derive(Debug, Deserialize)]
pub struct BindReq {
    /// `provider/model`，例如 `deepseek/deepseek-chat`
    pub model: String,
    /// 可选：直接指定显示名（默认用模型名，对应参考图里坦克头顶的标签）
    pub display_name: Option<String>,
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .unwrap_or_default()
}

fn join(base: &str, path: &str) -> String {
    format!("{}/{}", base.trim_end_matches('/'), path.trim_start_matches('/'))
}

fn err(msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"ok": false, "error": msg.into()})),
    )
}

// ------------------------------------------------------------------ 路由

pub async fn list_providers() -> Json<Value> {
    Json(json!({"ok": true, "providers": presets()}))
}

/// 拉取模型列表（需求 3：获取模型列表后可以选择多个模型）。
pub async fn fetch_models(
    Json(req): Json<EndpointReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let c = client();
    let resp = match req.protocol {
        Protocol::Openai => c
            .get(join(&req.base_url, "models"))
            .bearer_auth(&req.api_key)
            .send()
            .await,
        Protocol::Anthropic => c
            .get(join(&req.base_url, "models"))
            .header("x-api-key", &req.api_key)
            .header("anthropic-version", "2023-06-01")
            .send()
            .await,
        Protocol::Gemini => c
            .get(join(&req.base_url, "models"))
            .query(&[("key", &req.api_key)])
            .send()
            .await,
    }
    .map_err(|e| err(format!("请求失败: {}", e)))?;

    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| err(format!("响应解析失败: {}", e)))?;
    if !status.is_success() {
        return Err(err(format!(
            "上游返回 {}：{}",
            status,
            body.to_string().chars().take(300).collect::<String>()
        )));
    }

    let mut models: Vec<String> = Vec::new();
    if let Some(arr) = body.get("data").and_then(|v| v.as_array()) {
        for m in arr {
            if let Some(id) = m.get("id").and_then(|v| v.as_str()) {
                models.push(id.to_string());
            }
        }
    }
    if let Some(arr) = body.get("models").and_then(|v| v.as_array()) {
        for m in arr {
            if let Some(name) = m.get("name").and_then(|v| v.as_str()) {
                models.push(name.trim_start_matches("models/").to_string());
            }
        }
    }
    models.sort();
    models.dedup();
    Ok(Json(json!({"ok": true, "count": models.len(), "models": models})))
}

/// 连通性测试：发一条 1 token 请求。
pub async fn test_provider(
    Json(req): Json<EndpointReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let model = req
        .model
        .clone()
        .ok_or_else(|| err("请指定要测试的模型"))?;
    let c = client();
    let started = std::time::Instant::now();

    let resp = match req.protocol {
        Protocol::Openai => {
            c.post(join(&req.base_url, "chat/completions"))
                .bearer_auth(&req.api_key)
                .json(&json!({
                    "model": model,
                    "messages": [{"role": "user", "content": "ping"}],
                    "max_tokens": 1,
                }))
                .send()
                .await
        }
        Protocol::Anthropic => {
            c.post(join(&req.base_url, "messages"))
                .header("x-api-key", &req.api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": model,
                    "max_tokens": 1,
                    "messages": [{"role": "user", "content": "ping"}],
                }))
                .send()
                .await
        }
        Protocol::Gemini => {
            c.post(join(
                &req.base_url,
                &format!("models/{}:generateContent", model),
            ))
            .query(&[("key", &req.api_key)])
            .json(&json!({
                "contents": [{"parts": [{"text": "ping"}]}],
                "generationConfig": {"maxOutputTokens": 1},
            }))
            .send()
            .await
        }
    }
    .map_err(|e| err(format!("请求失败: {}", e)))?;

    let status = resp.status();
    let ms = started.elapsed().as_millis();
    let body: Value = resp.json().await.unwrap_or(json!({}));
    if !status.is_success() {
        return Err(err(format!(
            "上游返回 {}：{}",
            status,
            body.to_string().chars().take(300).collect::<String>()
        )));
    }
    Ok(Json(json!({
        "ok": true,
        "model": model,
        "latency_ms": ms,
        "message": format!("连通正常（{} ms）", ms),
    })))
}

/// 把模型绑定到某个坦克槽位，坦克头顶显示模型名。
pub async fn bind_model(
    State(state): State<Shared>,
    Path(id): Path<usize>,
    Json(req): Json<BindReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let snapshot = {
        let mut guard = state.game();
        let m = guard.as_mut().ok_or_else(|| err("尚未创建大厅"))?;
        let slot = m.slots.get_mut(id).ok_or_else(|| err("坦克不存在"))?;

        let display = req
            .display_name
            .clone()
            .unwrap_or_else(|| req.model.rsplit('/').next().unwrap_or(&req.model).to_string());
        slot.model = Some(req.model.clone());
        slot.name = display.clone();
        m.world.tanks[id].name = display.clone();
        m.snapshot()
    };
    let _ = state.tx.send(snapshot.to_string());

    Ok(Json(json!({
        "ok": true,
        "tank": id,
        "model": req.model,
        "name": display_name_of(&req),
    })))
}

fn display_name_of(req: &BindReq) -> String {
    req.display_name
        .clone()
        .unwrap_or_else(|| req.model.rsplit('/').next().unwrap_or(&req.model).to_string())
}

// ------------------------------------------------------------------ 对话（内置 Agent 用）

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMsg {
    /// `system` | `user` | `assistant`
    pub role: String,
    pub content: String,
}

/// LLM 单轮对话，超时放宽到 120s（写脚本的思考时间长）。
pub async fn chat(
    base_url: &str,
    api_key: &str,
    protocol: Protocol,
    model: &str,
    messages: &[ChatMsg],
    max_tokens: u32,
) -> Result<String, String> {
    let c = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| format!("客户端构建失败: {}", e))?;

    let resp = match protocol {
        Protocol::Openai => c
            .post(join(base_url, "chat/completions"))
            .bearer_auth(api_key)
            .json(&json!({
                "model": model,
                "messages": messages,
                "max_tokens": max_tokens,
                "temperature": 0.4,
            }))
            .send()
            .await,
        Protocol::Anthropic => {
            // Anthropic 的 system 必须单独放顶层，不能混在 messages 里
            let system: String = messages
                .iter()
                .filter(|m| m.role == "system")
                .map(|m| m.content.clone())
                .collect::<Vec<_>>()
                .join("\n\n");
            let msgs: Vec<Value> = messages
                .iter()
                .filter(|m| m.role != "system")
                .map(|m| json!({"role": m.role, "content": m.content}))
                .collect();
            c.post(join(base_url, "messages"))
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": model,
                    "max_tokens": max_tokens,
                    "system": system,
                    "messages": msgs,
                }))
                .send()
                .await
        }
        Protocol::Gemini => {
            let system: String = messages
                .iter()
                .filter(|m| m.role == "system")
                .map(|m| m.content.clone())
                .collect::<Vec<_>>()
                .join("\n\n");
            // Gemini 的角色只有 user / model，system 走 systemInstruction
            let contents: Vec<Value> = messages
                .iter()
                .filter(|m| m.role != "system")
                .map(|m| {
                    let role = if m.role == "assistant" { "model" } else { "user" };
                    json!({"role": role, "parts": [{"text": m.content}]})
                })
                .collect();
            let mut body = json!({
                "contents": contents,
                "generationConfig": {"maxOutputTokens": max_tokens, "temperature": 0.4},
            });
            if !system.is_empty() {
                body["systemInstruction"] = json!({"parts": [{"text": system}]});
            }
            c.post(join(
                base_url,
                &format!("models/{}:generateContent", model),
            ))
            .query(&[("key", api_key)])
            .json(&body)
            .send()
            .await
        }
    }
    .map_err(|e| format!("请求失败: {}", e))?;

    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("响应解析失败: {}", e))?;
    if !status.is_success() {
        return Err(format!(
            "上游返回 {}：{}",
            status,
            body.to_string().chars().take(400).collect::<String>()
        ));
    }

    // 三种协议分别取文本
    let text = match protocol {
        Protocol::Openai => body["choices"][0]["message"]["content"].as_str(),
        Protocol::Anthropic => body["content"]
            .as_array()
            .and_then(|a| a.iter().find(|b| b["type"] == "text"))
            .and_then(|b| b["text"].as_str()),
        Protocol::Gemini => body["candidates"][0]["content"]["parts"][0]["text"].as_str(),
    };

    match text {
        Some(t) if !t.trim().is_empty() => Ok(t.to_string()),
        Some(_) => Err("模型返回了空内容".into()),
        None => Err(format!(
            "未能从响应中提取文本：{}",
            body.to_string().chars().take(400).collect::<String>()
        )),
    }
}

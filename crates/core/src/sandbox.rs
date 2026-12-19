//! Python 沙箱 worker 的进程管理。
//!
//! 每台坦克一个独立 Python 子进程，通过 stdin/stdout 行分隔 JSON 通信。
//! 单帧超时直接 kill 并重启 —— 这是 PyO3 内嵌方案做不到的（无法 kill 失控线程）。

use crate::script::quick_static_check;
use crate::world::Action;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

/// 单帧硬超时。
pub const TICK_TIMEOUT: Duration = Duration::from_millis(120);
/// 加载脚本（含校验）的超时。
pub const LOAD_TIMEOUT: Duration = Duration::from_millis(1500);

pub struct Sandbox {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    python: String,
    worker_path: String,
    /// 已加载的脚本代码（用于重启后恢复）。
    loaded: Option<String>,
}

impl Sandbox {
    pub fn spawn(python: &str, worker_path: &str) -> Result<Sandbox, String> {
        let mut child = Command::new(python)
            .arg("-I")
            .arg("-S")
            .arg(worker_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("启动 Python worker 失败: {}", e))?;

        let stdin = child.stdin.take().ok_or("无法获取 worker stdin")?;
        let stdout = child.stdout.take().ok_or("无法获取 worker stdout")?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Sandbox {
            child,
            stdin,
            lines: rx,
            python: python.to_string(),
            worker_path: worker_path.to_string(),
            loaded: None,
        })
    }

    fn send(&mut self, msg: &Value) -> Result<(), String> {
        let line = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.write_all(b"\n"))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("写入 worker 失败: {}", e))
    }

    fn recv(&mut self, timeout: Duration) -> Result<Value, String> {
        match self.lines.recv_timeout(timeout) {
            Ok(line) => serde_json::from_str(&line).map_err(|e| format!("worker 返回非法 JSON: {}", e)),
            Err(RecvTimeoutError::Timeout) => Err("worker 超时".into()),
            Err(RecvTimeoutError::Disconnected) => Err("worker 已退出".into()),
        }
    }

    /// 加载脚本。返回 Err 时 worker 保持旧脚本不变。
    pub fn load(&mut self, code: &str) -> Result<(), String> {
        quick_static_check(code)?;
        self.send(&json!({"cmd": "load", "code": code}))?;
        let resp = self.recv(LOAD_TIMEOUT)?;
        if resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            self.loaded = Some(code.to_string());
            Ok(())
        } else {
            Err(resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("未知错误")
                .to_string())
        }
    }

    /// 执行一帧。超时或崩溃时 kill 并重启为**空白 worker**——
    /// 恢复哪一版脚本由调用方决定（通常是 registry 的 last_good）。
    pub fn tick(&mut self, ctx: &Value) -> Result<Action, String> {
        if self.loaded.is_none() {
            return Err("尚未加载脚本".into());
        }
        if self.send(&json!({"cmd": "tick", "ctx": ctx})).is_err() {
            self.kill_and_respawn()?;
            return Err("worker 写入失败，已重启".into());
        }
        match self.recv(TICK_TIMEOUT) {
            Ok(resp) => {
                if resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let a = resp.get("action").cloned().unwrap_or(json!({}));
                    Ok(Action {
                        r#move: a.get("move").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                        turn: a.get("turn").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                        turret: a.get("turret").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
                        fire: a.get("fire").and_then(|v| v.as_bool()).unwrap_or(false),
                    }
                    .sanitized())
                } else {
                    // 脚本自身报错：worker 还活着，不重启。
                    Err(resp
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("脚本运行错误")
                        .to_string())
                }
            }
            Err(e) => {
                // 超时 / 进程退出：失控脚本必须杀掉。
                self.kill_and_respawn()?;
                Err(e)
            }
        }
    }

    /// kill 掉当前进程并拉起一个空白 worker。
    pub fn kill_and_respawn(&mut self) -> Result<(), String> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let fresh = Sandbox::spawn(&self.python, &self.worker_path)?;
        *self = fresh;
        Ok(())
    }

    /// 崩溃后用指定脚本恢复（调用方一般传 registry.last_good_code()）。
    pub fn recover(&mut self, code: &str) -> Result<(), String> {
        self.kill_and_respawn()?;
        self.load(code)
    }

    pub fn reset_memory(&mut self) {
        let _ = self.send(&json!({"cmd": "reset_memory"}));
        let _ = self.recv(LOAD_TIMEOUT);
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

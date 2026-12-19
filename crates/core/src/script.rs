//! 脚本版本仓库 + 热更新。
//!
//! 关键语义（需求 4）：**没改完之前一直跑老版本**。
//! 提交的新脚本先做语法/安全校验，校验失败只记录错误，不影响当前生效版本；
//! 校验通过后原子切换 `active` 指针，旧版本进历史可回滚。

use serde::Serialize;
use std::time::{SystemTime, UNIX_EPOCH};

/// 单个脚本版本。
#[derive(Debug, Clone, Serialize)]
pub struct ScriptVersion {
    pub version: u32,
    pub code: String,
    /// 提交者：`agent:内置` / `agent:外置` / `manual` / `builtin`
    pub author: String,
    pub note: String,
    /// `applied` 生效 / `rejected` 被拒
    pub status: String,
    /// 被拒原因
    pub error: Option<String>,
    pub created_at: u64,
}

/// 某台坦克的脚本仓库。
#[derive(Debug, Clone, Default)]
pub struct ScriptRegistry {
    versions: Vec<ScriptVersion>,
    /// 当前生效版本号；0 表示还没有任何脚本。
    active: u32,
    /// 最近一个通过校验的版本，用于 worker 崩溃后兜底重启。
    last_good: u32,
    /// 同一坦克两次提交的最小间隔（秒）。
    min_interval_secs: u64,
    last_submit_at: u64,
}

impl ScriptRegistry {
    pub fn new() -> Self {
        ScriptRegistry {
            min_interval_secs: 2,
            ..Default::default()
        }
    }

    pub fn active_version(&self) -> u32 {
        self.active
    }

    /// 最近一个通过校验的版本号（worker 崩溃后用它兜底）。
    pub fn last_good_version(&self) -> u32 {
        self.last_good
    }

    pub fn active_code(&self) -> Option<&str> {
        self.versions
            .iter()
            .find(|v| v.version == self.active)
            .map(|v| v.code.as_str())
    }

    pub fn last_good_code(&self) -> Option<&str> {
        self.versions
            .iter()
            .find(|v| v.version == self.last_good)
            .map(|v| v.code.as_str())
    }

    pub fn versions(&self) -> &[ScriptVersion] {
        &self.versions
    }

    pub fn get(&self, version: u32) -> Option<&ScriptVersion> {
        self.versions.iter().find(|v| v.version == version)
    }

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// 记录一次被拒的提交（不改变生效版本）。
    pub fn record_rejected(&mut self, code: String, author: String, note: String, error: String) -> u32 {
        let version = self.versions.len() as u32 + 1;
        self.versions.push(ScriptVersion {
            version,
            code,
            author,
            note,
            status: "rejected".into(),
            error: Some(error),
            created_at: Self::now(),
        });
        version
    }

    /// 记录一次成功提交并切换为生效版本。
    pub fn record_applied(&mut self, code: String, author: String, note: String) -> u32 {
        let version = self.versions.len() as u32 + 1;
        self.versions.push(ScriptVersion {
            version,
            code,
            author,
            note,
            status: "applied".into(),
            error: None,
            created_at: Self::now(),
        });
        self.active = version;
        self.last_good = version;
        self.last_submit_at = Self::now();
        version
    }

    /// 提交频率限制。返回 Ok(()) 表示允许提交。
    pub fn check_rate(&self) -> Result<(), String> {
        let now = Self::now();
        if self.last_submit_at > 0 && now.saturating_sub(self.last_submit_at) < self.min_interval_secs
        {
            return Err(format!(
                "提交太频繁，距上次提交不足 {} 秒",
                self.min_interval_secs
            ));
        }
        Ok(())
    }

    /// 回滚到指定版本（只允许回到曾经生效过的版本）。
    pub fn rollback(&mut self, version: u32) -> Result<(), String> {
        let v = self
            .versions
            .iter()
            .find(|v| v.version == version)
            .ok_or_else(|| format!("版本 v{} 不存在", version))?;
        if v.status != "applied" {
            return Err(format!("版本 v{} 未曾通过校验，不能回滚", version));
        }
        self.active = version;
        self.last_good = version;
        Ok(())
    }

    /// worker 崩溃后把 active 拉回 last_good。
    pub fn fallback_to_last_good(&mut self) {
        self.active = self.last_good;
    }
}

/// 快速静态检查：命中即拒。真正的 AST 白名单在 Python worker 里做。
pub fn quick_static_check(code: &str) -> Result<(), String> {
    if code.len() > 64 * 1024 {
        return Err("脚本超过 64KB 上限".into());
    }
    const BANNED: &[&str] = &[
        "import ",
        "import\t",
        "from ",
        "__import__",
        "open(",
        "eval(",
        "exec(",
        "compile(",
        "globals(",
        "locals(",
        "getattr(",
        "setattr(",
        "delattr(",
        "vars(",
        "input(",
        "breakpoint(",
        "subprocess",
        "socket",
        "os.",
        "sys.",
        "shutil",
        "pathlib",
        "requests",
        "urllib",
        "http",
        "threading",
        "multiprocessing",
        "ctypes",
        "pickle",
    ];
    for pat in BANNED {
        if code.contains(pat) {
            return Err(format!("脚本包含被禁止的内容：`{}`", pat.trim()));
        }
    }
    // 双下划线属性（沙箱逃逸常见入口）
    if code.contains("__") {
        return Err("脚本不允许使用双下划线属性".into());
    }
    if !code.contains("def tick") {
        return Err("脚本必须定义 tick(ctx) 函数".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_script_keeps_old_version() {
        let mut r = ScriptRegistry::new();
        r.record_applied("def tick(ctx):\n    return {}\n".into(), "manual".into(), "v1".into());
        let v1 = r.active_version();
        r.record_rejected(
            "def tick(ctx):\n    import os\n".into(),
            "agent".into(),
            "bad".into(),
            "禁止 import".into(),
        );
        assert_eq!(r.active_version(), v1, "被拒提交不能影响生效版本");
        assert_eq!(r.versions().len(), 2);
    }

    #[test]
    fn rollback_works() {
        let mut r = ScriptRegistry::new();
        r.record_applied("def tick(ctx):\n    return {}\n".into(), "manual".into(), "".into());
        r.record_applied("def tick(ctx):\n    return {'fire': True}\n".into(), "manual".into(), "".into());
        let v1 = 1;
        r.rollback(v1).unwrap();
        assert_eq!(r.active_version(), v1);
        assert!(r.rollback(99).is_err());
    }

    #[test]
    fn static_check_catches_dangerous_code() {
        assert!(quick_static_check("def tick(ctx):\n    import os\n    return {}").is_err());
        assert!(quick_static_check("def tick(ctx):\n    return ctx.__class__").is_err());
        assert!(quick_static_check("def tick(ctx):\n    return {}").is_ok());
        assert!(quick_static_check("x = 1").is_err());
    }
}

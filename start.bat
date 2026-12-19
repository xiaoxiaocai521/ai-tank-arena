@echo off
chcp 65001 >nul
cd /d "%~dp0"

echo ============================================
echo   AI 坦克竞技场
echo ============================================

where cargo >nul 2>nul
if errorlevel 1 (
  echo [错误] 未找到 cargo，请先安装 Rust: https://rustup.rs
  pause
  exit /b 1
)

where python >nul 2>nul
if errorlevel 1 (
  echo [警告] 未找到 python，脚本沙箱无法工作，坦克将退化为内置兜底 AI
)

echo.
echo [1/2] 构建前端 WASM...
pushd crates\web
if not exist ..\..\tools\trunk.exe (
  echo [错误] 缺少 tools\trunk.exe
  popd
  pause
  exit /b 1
)
..\..\tools\trunk.exe build --release
if errorlevel 1 (
  echo [错误] 前端构建失败
  popd
  pause
  exit /b 1
)
popd

echo.
echo [2/2] 启动后端（http://localhost:8000）...
cargo run -p tankserver --release

pause

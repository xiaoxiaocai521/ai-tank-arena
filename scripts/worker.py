"""坦克脚本沙箱 worker。

由 Rust 侧以独立子进程启动，通过 stdin/stdout 行分隔 JSON 通信。
本进程内没有任何仿真对象，脚本只能看到 Rust 传进来的纯数据 ctx。

协议（每行一个 JSON）：
  {"cmd":"ping"}
    -> {"ok":true}
  {"cmd":"load","code":"..."}
    -> {"ok":true} | {"ok":false,"error":"..."}
  {"cmd":"tick","ctx":{...}}
    -> {"ok":true,"action":{...}} | {"ok":false,"error":"..."}
"""

import ast
import json
import math
import sys
import time
import types

# 关键：Windows 下用 -I 启动时 Python 会退回 gbk + surrogateescape 读写标准流，
# 中文会被解码成代理字符，写回时直接 UnicodeEncodeError。必须显式钉死 UTF-8。
for _stream in (sys.stdin, sys.stdout):
    try:
        _stream.reconfigure(encoding="utf-8", errors="strict", newline="\n")
    except Exception:
        pass

# ---------------------------------------------------------------- AST 白名单

ALLOWED_NODES = (
    ast.Module,
    ast.FunctionDef,
    ast.arguments,
    ast.arg,
    ast.keyword,
    ast.Return,
    ast.Assign,
    ast.AugAssign,
    ast.AnnAssign,
    ast.If,
    ast.For,
    ast.While,
    ast.Break,
    ast.Continue,
    ast.Pass,
    ast.Expr,
    ast.BinOp,
    ast.UnaryOp,
    ast.BoolOp,
    ast.Compare,
    ast.IfExp,
    ast.Call,
    ast.Lambda,
    ast.Attribute,
    ast.Subscript,
    ast.Name,
    ast.Load,
    ast.Store,
    ast.Constant,
    ast.List,
    ast.Tuple,
    ast.Dict,
    ast.Set,
    ast.ListComp,
    ast.DictComp,
    ast.SetComp,
    ast.GeneratorExp,
    ast.comprehension,
    ast.Slice,
    ast.JoinedStr,
    ast.FormattedValue,
    ast.Starred,
    # 运算符
    ast.Add,
    ast.Sub,
    ast.Mult,
    ast.Div,
    ast.FloorDiv,
    ast.Mod,
    ast.Pow,
    ast.USub,
    ast.UAdd,
    ast.Not,
    ast.And,
    ast.Or,
    ast.Eq,
    ast.NotEq,
    ast.Lt,
    ast.LtE,
    ast.Gt,
    ast.GtE,
    ast.In,
    ast.NotIn,
    ast.Is,
    ast.IsNot,
)

BANNED_NAMES = {
    "eval", "exec", "compile", "open", "input", "globals", "locals",
    "vars", "dir", "getattr", "setattr", "delattr", "hasattr", "type",
    "id", "memoryview", "breakpoint", "print",
}

BANNED_ATTRS = {
    "__class__", "__bases__", "__subclasses__", "__globals__", "__builtins__",
    "__dict__", "__code__", "__closure__", "__func__", "__self__", "__module__",
    "func_globals", "gi_frame", "f_locals", "f_globals",
}

# 允许脚本使用的安全内建函数
SAFE_BUILTINS = {
    "abs": abs,
    "all": all,
    "any": any,
    "bool": bool,
    "dict": dict,
    "enumerate": enumerate,
    "float": float,
    "int": int,
    "len": len,
    "list": list,
    "max": max,
    "min": min,
    "pow": pow,
    "range": range,
    "reversed": reversed,
    "round": round,
    "set": set,
    "sorted": sorted,
    "str": str,
    "sum": sum,
    "tuple": tuple,
    "zip": zip,
    "True": True,
    "False": False,
    "None": None,
}

# 只暴露一个精简 math（必须是对象而非 dict，脚本写的是 math.degrees(...)）
SAFE_MATH = types.SimpleNamespace(
    sin=math.sin, cos=math.cos, tan=math.tan,
    atan2=math.atan2, sqrt=math.sqrt, hypot=math.hypot,
    radians=math.radians, degrees=math.degrees,
    pi=math.pi, floor=math.floor, ceil=math.ceil,
    fabs=math.fabs, exp=math.exp, log=math.log,
)


class ScriptError(Exception):
    pass


def validate(code):
    """静态校验：语法 + 节点白名单 + 名称/属性黑名单。"""
    try:
        tree = ast.parse(code)
    except SyntaxError as e:
        raise ScriptError("语法错误: %s (line %s)" % (e.msg, e.lineno))

    for node in ast.walk(tree):
        if not isinstance(node, ALLOWED_NODES):
            raise ScriptError("不允许的语法: %s" % type(node).__name__)
        if isinstance(node, ast.Import) or isinstance(node, ast.ImportFrom):
            raise ScriptError("不允许 import")
        if isinstance(node, ast.Name) and node.id in BANNED_NAMES:
            raise ScriptError("不允许使用名称: %s" % node.id)
        if isinstance(node, ast.Attribute) and node.attr in BANNED_ATTRS:
            raise ScriptError("不允许访问属性: %s" % node.attr)
        if isinstance(node, ast.Name) and node.id.startswith("__"):
            raise ScriptError("不允许双下划线名称")
        if isinstance(node, ast.Attribute) and node.attr.startswith("__"):
            raise ScriptError("不允许双下划线属性")
        if isinstance(node, (ast.While, ast.For)):
            # 循环体不得为空，防止空转；真正的死循环靠 Rust 侧超时兜底
            if not node.body:
                raise ScriptError("循环体为空")

    has_tick = any(
        isinstance(n, ast.FunctionDef) and n.name == "tick" for n in tree.body
    )
    if not has_tick:
        raise ScriptError("必须定义 tick(ctx) 函数")

    args = None
    for n in tree.body:
        if isinstance(n, ast.FunctionDef) and n.name == "tick":
            args = [a.arg for a in n.args.args]
    if args is None or len(args) != 1:
        raise ScriptError("tick 必须恰好接受一个参数 ctx")
    return tree


# ---------------------------------------------------------------- 运行时

MAX_STDOUT = 4096
SCRIPT_TIME_BUDGET = 0.04  # 单帧 40ms 软预算（硬超时由 Rust 侧 kill）


class Runner:
    def __init__(self):
        self.code = None
        self.tick_fn = None
        self.memory = {}

    def load(self, code):
        validate(code)
        env = {"__builtins__": SAFE_BUILTINS, "math": SAFE_MATH}
        try:
            exec(compile(code, "<tank_script>", "exec"), env, env)
        except Exception as e:
            raise ScriptError("加载失败: %s: %s" % (type(e).__name__, e))
        fn = env.get("tick")
        if not callable(fn):
            raise ScriptError("tick 不是可调用对象")
        self.code = code
        self.tick_fn = fn
        self.memory = {}

    def tick(self, ctx):
        if self.tick_fn is None:
            raise ScriptError("尚未加载脚本")
        # memory 由 worker 持有，跨 tick 保留
        ctx = dict(ctx)
        ctx["memory"] = self.memory
        start = time.perf_counter()
        result = self.tick_fn(ctx)
        elapsed = time.perf_counter() - start
        if elapsed > SCRIPT_TIME_BUDGET:
            # 只提示，不阻断；硬超时在 Rust 侧
            pass
        if not isinstance(result, dict):
            raise ScriptError("tick 必须返回 dict，实际返回 %s" % type(result).__name__)
        self.memory = ctx.get("memory") if isinstance(ctx.get("memory"), dict) else self.memory
        action = {
            "move": int(result.get("move", 0)),
            "turn": float(result.get("turn", 0.0)),
            "turret": float(result.get("turret", 0.0)),
            "fire": bool(result.get("fire", False)),
        }
        return action


def main():
    runner = Runner()
    out = sys.stdout
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except Exception as e:
            out.write(json.dumps({"ok": False, "error": "bad json: %s" % e}) + "\n")
            out.flush()
            continue

        cmd = msg.get("cmd")
        try:
            if cmd == "ping":
                out.write(json.dumps({"ok": True}) + "\n")
            elif cmd == "load":
                runner.load(msg.get("code", ""))
                out.write(json.dumps({"ok": True}) + "\n")
            elif cmd == "tick":
                action = runner.tick(msg.get("ctx", {}))
                out.write(json.dumps({"ok": True, "action": action}) + "\n")
            elif cmd == "reset_memory":
                runner.memory = {}
                out.write(json.dumps({"ok": True}) + "\n")
            elif cmd == "quit":
                out.write(json.dumps({"ok": True}) + "\n")
                out.flush()
                break
            else:
                out.write(json.dumps({"ok": False, "error": "unknown cmd: %s" % cmd}) + "\n")
        except ScriptError as e:
            out.write(json.dumps({"ok": False, "error": str(e)}) + "\n")
        except RecursionError:
            out.write(json.dumps({"ok": False, "error": "递归过深"}) + "\n")
        except Exception as e:
            out.write(
                json.dumps({"ok": False, "error": "%s: %s" % (type(e).__name__, e)}) + "\n"
            )
        out.flush()


if __name__ == "__main__":
    sys.setrecursionlimit(200)
    main()

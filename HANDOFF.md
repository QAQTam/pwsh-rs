# pwsh-rs 开发交接文档（HANDOFF）

> 更新时间：2026-12-27 02:18（UTC+8）  
> 仓库路径：`D:\pwsh7-remke\PowerShell-rs`  
> 分支：`dev`（最新提交 `1464784`，已同步至 `origin/dev`）  
> 定位：面向 AI Agent 与日常开发的极速 Windows 原生 PowerShell 7.3–7.7 子集引擎（Rust + `windows-sys 0.101` + `microsoft/coreutils`）

---

## 1. 当前状态快照

- **真实环境自举已跑通（Dogfooding 达成）**：
  - 宿主机 `C:\Program Files\PowerShell\7\pwsh.exe` 已替换为 `pwsh-rs.exe`。
  - AI Agent 的 `run_command`（含 IDE 自动注入的 `$OutputEncoding = [Console]::InputEncoding = [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)` 启动前缀、`Set-Location`、`&&` / `;`、`cargo test`、`git` 等）已全程通过 `pwsh-rs` 原生极速执行。
- **能力评估**：作为 AI Agent 的日常命令 Shell（不含历史 `.ps1` 企业运维脚本），当前约达到 **7.5 ～ 8 成功力**。
- **已验证通过的测试套件**（均在 `pwsh-rs` 宿主下跑通）：
  - `cargo test --lib`：3/3 passed
  - `cargo test --test dotnet_types`：4/4 passed
  - `cargo test --test process_lifecycle`：3/3 passed
  - `cargo test --test coreutils_integration`：4/4 passed
  - `cargo test --test telemetry_and_fallback fallback_rejects_self_recursion`：1/1 passed
- **核心模块地图**：
  - `src/builtins/`：`core.rs`、`fs.rs`、`content.rs`、`search.rs`、`pipeline.rs`、`json.rs`、`utility.rs`
  - `src/dotnet/`：双 Trait 注册表（`mod.rs`）+ 8 大基础模块（`primitives.rs`、`math.rs`、`env.rs`、`io.rs`、`text.rs`、`regex_type.rs`、`datetime.rs`、`collections.rs`），其中 `env.rs` 已包含 `[System.Console]` / `[Console]`
  - `src/proc_guard.rs`：`SetConsoleCtrlHandler` + Win32 Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`），解决 Ctrl+C 误杀自身与子/孙进程树清理
  - `src/fallback.rs`：默认关闭 fallback（`PS_FALLBACK=0`），已加入 **防自递归保护**（`PWSH_RS_FALLBACK_DEPTH` + `current_exe()` 同路径检测），防止替换系统 `pwsh.exe` 后误开 `PS_FALLBACK=1` 触发 fork bomb
  - `src/parser.rs` & `src/exec.rs`：支持静态属性赋值（`[Console]::OutputEncoding = ...`）、右结合链式赋值、带类型约束赋值（`[int]$n = '42'`）、多变量解构赋值（`$x, $y, $rest = 1, 2, 3, 4`）与 `$PSVersionTable`

---

## 2. 明日开工前的两条提醒

1. **刷新系统二进制（包含防递归 fallback 保护）**：
   - 最新提交 `1464784` 新增了 `src/fallback.rs` 的防自递归保护；若需同步到已替换的 `C:\Program Files\PowerShell\7\pwsh.exe`，记得跑一次 `.\build-release.ps1`（严格使用 MSVC `link.exe` 构建）后覆盖更新。
2. **关于对比官方 PowerShell 的回归测试**：
   - `tests/conformance.rs`、`tests/official_scoreboard.rs` 及部分 `tests/telemetry_and_fallback.rs` 用例会调用系统 `pwsh` 作为对照基准。
   - 由于 `C:\Program Files\PowerShell\7\pwsh.exe` 已被替换为 `pwsh-rs`，后续若要跑官方对照跑分，建议保留一份原版 PowerShell 7（例如 `pwsh-real.exe`），并通过环境变量（如 `PWSH_RS_FALLBACK_BIN` / 测试侧对照路径）指向它。

---

## 3. 明日热咖啡冲刺路线图（8 成 → 9.5 成 Agent 实战功力）

按“AI Agent 高频撞墙程度 × 实现性价比”排序，建议分 3 个 Batch 推进：

### Batch 1：系统运维与端口排查四件套（纯 `windows-sys 0.101`，零新 crate）
在 `Cargo.toml` 的 `windows-sys` 中按需增开 feature，全部直接返回 `Value::Object` 接入现有管道：
- **`Get-Process` (`ps` / `gps`)**：
  - Features：`Win32_System_Diagnostics_ToolHelp`、`Win32_System_ProcessStatus`（`Win32_System_Threading` 已开启）
  - APIs：`CreateToolhelp32Snapshot` + `Process32FirstW`/`Process32NextW` + `OpenProcess` + `K32GetProcessMemoryInfo` + `GetProcessTimes` + `QueryFullProcessImageNameW`
  - 输出字段：`Id`、`ProcessName`、`ParentId`、`WS`、`PM`、`CPU`、`Path`
- **`Stop-Process` (`kill` / `spps`)**：
  - 支持 `-Id`、`-Name`、`-Force` 以及管道输入（如 `Get-Process node | Stop-Process -Force`）
  - APIs：`OpenProcess(PROCESS_TERMINATE)` + `TerminateProcess`
- **`Get-NetTCPConnection`**：
  - Features：`Win32_NetworkManagement_IpHelper`、`Win32_Networking_WinSock`
  - APIs：`GetExtendedTcpTable`（IPv4/IPv6），输出 `LocalAddress`、`LocalPort`、`RemoteAddress`、`RemotePort`、`State`、`OwningProcess`
  - 支持常用过滤参数：`-LocalPort`、`-State`、`-OwningProcess`
- **`Start-Process` (`start` / `saps`)**：
  - 支持 `-FilePath`、`-ArgumentList`、`-WorkingDirectory`、`-Wait`、`-PassThru`、`-NoNewWindow`

### Batch 2：AI Agent 常用语法糖与长尾参数补全（纯解释器层，零新依赖）
- **通用参数支持**：全局容忍/实现 `-ErrorAction`（`-ea`：`SilentlyContinue`/`Continue`/`Stop`/`Ignore`）及常见 `-WarningAction` / `-InformationAction`
- **高频 Cmdlet 缺口参数**：
  - `Get-ChildItem`：`-Include`、`-Exclude`、`-Depth`
  - `Get-Content`：`-Raw`、`-Tail`、`-TotalCount` / `-First`、`-Encoding`
  - `Select-String`：`-Context`、`-List`、`-Quiet`
- **高频语法补齐**：
  - Here-String：`@' ... '@`（原样多行字符串）与 `@" ... "@`（插值多行字符串）
  - 计算属性：`Select-Object @{Name='...'; Expression={...}}`
  - 参数 Splatting：`@params`（Hashtable / Array 展开传参）

### Batch 3：网络请求、压缩包与剪贴板
- **`Invoke-RestMethod` (`irm`) / `Invoke-WebRequest` (`iwr`)**：
  - 选型二选一：**A)** `windows-sys` 的 `Win32_Networking_WinHttp`（零 TLS 体积膨胀、复用 Windows 证书与代理）；**B)** 轻量同步 `ureq` crate（开发最快）。
- **`Expand-Archive` / `Compress-Archive`**：引入纯 Rust `zip` crate 实现。
- **`Get-Clipboard` / `Set-Clipboard`**：`windows-sys` 开启 `Win32_System_DataExchange` + `Win32_System_Memory`（`OpenClipboard` / `GetClipboardData` / `SetClipboardData`）。

### 数据驱动查漏补缺（随时执行）
- 继续用 `pwsh-rs` 作为日常 Agent Shell，定期运行：
  ```powershell
  pwsh-rs --stats --failures
  ```
  根据真实命中频次最高的失败桶优先补洞，拒绝过度设计。

---

## 4. 明日开场速查命令

```powershell
# 1. 进入项目并确认工作区干净
Set-Location D:\pwsh7-remke\PowerShell-rs
git status --short

# 2. 构建最新 MSVC Release 版本（含防递归 fallback 保护）
.\build-release.ps1

# 3. 查看真实运行中积累的失败 Top 榜（若开启了日志）
pwsh-rs --stats --failures
```

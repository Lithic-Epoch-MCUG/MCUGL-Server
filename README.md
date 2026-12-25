# MCUGServer (`mcugs`)

面向无头 Linux 云服务器（`x86_64` / `aarch64`）的 **Minecraft Java Edition 开服管理 CLI & Daemon**，单文件静态分发、零外部运行时依赖。

## 核心特性

- **SSH 断开不掉服**：单二进制双角色（`mcugs daemon` + `mcugs <command>`），通过权限为 `0600` 的 Unix Domain Socket 使用 NDJSON 协议通信。
- **不被日志刷屏打断的实时控制台**：`mcugs attach <name>` 采用分栏终端（上方可滚动日志区 + 底部固定命令输入栏 + 历史记录），按 `Ctrl+]` 无损脱离。
- **云服务器防踩坑默认配置**：
  - 自动读取 `/proc/meminfo` 计算防 Linux OOM Killer 的安全内存上限；
  - 内置 `aikar`（自动区分 `<12G` / `>=12G` 参数）与 `zgc-gen`（Java 21+）JVM 调优预设；
  - 优雅停服（`stop` → 超时 `SIGTERM` → `SIGKILL`），守护进程收到 `SIGTERM` 时并发优雅关闭全部运行中实例；
  - 崩溃自动重启（支持退避延迟与时间窗熔断）；
  - 安全热备份（`save-off` → `save-all flush` → `.tar.gz`/`.tar.zst` 归档 → 无论成败强制 `save-on`）+ 定时 cron 备份 + 恢复前自动安全快照。
- **核心与插件生态**：
  - 自动探测与安装 Linux JDK（内置清华 TUNA Adoptium 镜像 → Azul Zulu 官方 SHA256 → Adoptium API 多源自动回退，也支持 `--source tuna|zulu|adoptium`）；
  - 默认通过 [FastMirror](https://www.fastmirror.net/) 高速镜像下载服务端核心（支持 `paper` / `purpur` / `leaves` / `folia` / `fabric` / `forge` / `arclight` / `vanilla` / `custom`，失败时自动回退上游官方 API，支持 `core list/check/update/rollback`）；
  - 对接 Modrinth API，支持 `mod search / add / remove / update / list` 并同步锁定至声明式 `mcug.toml`。
- **全屏 TUI 与运维工具**：`mcugs ui` 多服管理面板、`mcugs doctor` 云服务器体检、`mcugs service install` systemd 集成、`mcugs completions` 自动补全。

## Workspace 结构

- `crates/mcugs-protocol`：NDJSON IPC 帧协议、错误码、状态枚举与标准退出码（0–5）。
- `crates/mcugs-core`：`mcug.toml`、JVM 内存/预设、Adoptium JDK、Paper/Purpur/Fabric/Vanilla 下载与回滚、Modrinth 客户端、热备份、无损 `server.properties`、`doctor`、`systemd` 生成器。
- `crates/mcugs-daemon`：Unix Socket 服务、子进程状态机与崩溃退避、有界环形日志广播、热备份协调与 cron 定时任务。
- `crates/mcugs-cli`：`mcugs` CLI 子命令、分栏 `attach` 控制台与 `ratatui` 全屏 TUI。

## 快速开始

```bash
# 1. 启动守护进程（生产环境推荐使用 `sudo mcugs service install` 或 `--user`）
mcugs daemon --foreground &

# 2. 安装 Java 21（若系统尚未安装）
mcugs java install 21

# 3. 一键初始化 Paper 1.21.4 服务器（不加参数则进入交互式向导）
mcugs init survival --core paper --mc 1.21.4 --mem 3G --eula --yes

# 4. 启动并等待开服就绪
mcugs start survival --wait

# 5. 查看状态 / 发送单条命令 / 接入实时控制台
mcugs ps
mcugs exec survival list
mcugs attach survival   # Ctrl+] 无损脱离

# 6. 安全热备份与优雅停服
mcugs backup create survival
mcugs stop survival
```

## 构建与测试

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets

# 静态 musl 构建（需安装 musl-tools 及对应 rustup target）
./scripts/build-musl.sh x86_64-unknown-linux-musl
```

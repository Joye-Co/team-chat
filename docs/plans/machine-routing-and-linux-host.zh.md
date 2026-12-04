# Bot 身份与算力解耦、FrontDesk Router 选机及 Linux 本机高权限主机方案

本文档说明三部分设计与实现边界：

1. **Bot 身份层（BotDesk）与 Worker 算力层（MachineLink）的解耦**：AI 成员可绑定多台可用电脑池，电脑上报自身能力与备注供人及路由器参考。
2. **FrontDesk Router 选机与调度边界**：前台在派工时可给出目标电脑/环境偏好，同时严格受制于所有权与放置硬边界（`mayTake`），并处理 `must` 排队、`prefer` 回退与 `lastSession` 切换。
3. **Linux 本机直跑高权限模式（`runsIn: "host"`，无 `[vm]`）**：针对个人高权限 Linux 开发机/主机的一键初始化方案（非 root 用户 + 免密 `sudo` + `docker` 组 + `systemd --user` linger），以及为什么不能直接用 UID 0 `root` 运行 daemon 与 CLI。

---

## 1. Bot 身份层 vs. Worker 算力层

产品里「AI 成员」与「干活的电脑」是两层独立对象，不把某个成员死绑在单一主机上：

| 维度 | Bot 身份层（`BotDesk`） | Worker 算力层（`MachineLink`） |
| --- | --- | --- |
| Durable Object | 每个 AI 成员一个 `BotDesk` | 每台电脑一个 `MachineLink` |
| 持久化状态 | 成员身份、人设、记得的事（记忆）、参与的话题与运行记录 | 在线状态、健康检查、CLI 登录态、运行租约与能力描述 |
| 绑定配置 | `BotRunner`：`runtime`、`model`、`effort`、`repo`（如 `repo_url` + `baseBranch`）、`labels`、`machineId`（兼容单台指定）与 **`machineIds`（多台电脑池，最多 32 台）** | `Machine` & `MachineInfo`：`os`、`arch`、`labels`、`runsIn`（`"host"` / `"vm"`）、**`capabilities`**、**`note`** |
| 职责 | 理解请求、读取话题与记忆、通过前台决定 `reply / dispatch / ask / skip`、追踪运行进度与结果 | 维护到真实主机的出站 WebSocket、执行 `run.assign`、管理工作目录与仓库缓存、回传事件与会话 |

### 关键字段语义

- **`BotRunner.machineIds`**（`SetBotRunnerRequest.machineIds`）：
  - 允许为一个 AI 成员配置一组候选电脑（最多 32 个 `Id`），形成该成员的算力池；不传保持现有配置，传 `null` 或 `[]` 清空机器池（回退到 `machineId` 或按 `labels` 匹配）。
  - 同一 AI 成员在不同话题、甚至同一话题不同步骤里，可以按任务所需环境落在池内不同电脑上，而记忆、话题上下文和 Git 仓库身份（`repo_url`）始终跟着 Bot 走，不跟单台机器绑定。
- **`MachineInfo.capabilities`**（由 daemon 在 `hello` 帧中上报）：
  - 最多 16 个能力字符串，格式校验 `^[a-z0-9][a-z0-9._-]{0,31}$`（例如 `"sudo"`、`"docker"`、`"gpu"`、`"linux"`、`"vm"` 等）。
  - 服务器将其持久化并透出在 `Machine.capabilities` 中，用于描述这台电脑真实具备的系统与工具能力。
- **`Machine.note`**（通过 `CreateMachineRequest.note` / `UpdateMachineRequest.note` 设置）：
  - 电脑主人或管理员填写的简短说明（最多 300 字；`PATCH /v1/machines/:id` 传 `null` 可清除），例如硬件配置、用途定位或已预装的特殊环境。
  - 与 `capabilities` 互补：`capabilities` 偏结构化能力标签供机器过滤与路由，`note` 偏自然语言说明供人与 FrontDesk Router 理解何时该选这台电脑。

---

## 2. FrontDesk Router 选机与调度规则

当 `BotDesk` 的前台（FrontDesk）判断请求需要交给执行者（`action: "dispatch"`）时，除了生成交代单 `brief`，还可以同时给出**选机路由目标**（Router）：

```ts
target?: {
  machineId?: string;        // 指定某台电脑
  os?: string;               // 目标操作系统，如 "linux" | "macos" | "windows"
  capabilities?: string[];   // 需要的能力列表，如 ["docker", "sudo"]
}
mode?: "must" | "prefer";    // 约束强度，默认视情况可为 prefer
reason?: string;             // 一句话说明选机理由
```

### 2.1 硬边界：`mayTake` 永远不可被 Router 突破

FrontDesk Router 的决策属于**调度建议/约束**，绝不允许绕过权限、所有权和成员放置边界。服务器派工前必须先用 `mayTake` 与 `placesFor` 过滤出合法候选电脑：

1. **团队电脑（无 `ownerId`）**：必须在成员的放置范围内——满足 `machineId` / `machineIds` 池（若已配置），或满足 `labels` 匹配。
2. **个人电脑（有 `ownerId`）**：
   - 仅当任务服务的对象是电脑主人自己（`requestedFor === m.ownerId`）且满足放置范围 / 主人勾选（`personalBots`）/ 同人转交来源（`fromMachine`）时才可接单；
   - 或任务是无具体交代人的自动触发（`requestedFor === null`），且该成员是由电脑主人本人固定到自己这台电脑（`updatedBy === m.ownerId`）。
   - 其他人（包括管理员）交代的任务**绝对不能**因为 Router 选了某个 `os` 或 `capabilities` 就派到别人的个人电脑上。
3. **运行方式与隔离要求**：side chat（`kind: "aside"`）只读运行仍须检查 `asideRuntime`；被明确封禁/吊销（`revoked`）的电脑直接排除。

### 2.2 `must` 排队 vs. `prefer` 降级回退

在通过 `mayTake` 的合法候选集合内，按 `mode` 区分两种语义：

| 模式 | 语义 | 匹配机器全部离线或忙碌时 | 合法集合内根本没有任何机器满足 `target` 时 |
| --- | --- | --- | --- |
| `must` | 硬性要求：任务**必须**在同时满足 `mayTake` 与 `target`（`machineId` / `os` / `capabilities`）的电脑上跑 | **排队等待**：不降级到其他不符合条件的电脑，提示正在等待目标电脑上线或空闲 | **直接失败并说清原因**（不排队），指出没有具备对应系统/能力的可用电脑 |
| `prefer` | 软性偏好：优先选满足 `mayTake` 且匹配 `target` 的健康空闲机器 | **降级回退**：若符合 `target` 的机器当前不可用（离线、忙碌或额度满），回退到 `mayTake` 常规候选池中挑一台可用机器立即开工 | **忽略偏好、按常规挑机**：直接从 `mayTake` 常规候选池中挑最闲机器执行 |

选出候选集后，仍沿用现有的健康与负载排序（在线、90 秒内有心跳、磁盘可用 ≥ 5 GB、CLI 可用且已登录、未达订阅额度上限、有并发空位、按活跃运行数与 `load1` 升序）。

### 2.3 `lastSession` 覆盖：Router 切换环境时不被旧会话拉回

现有 `runs.ts` 的正常策略是会话粘性：同一话题下一次运行会查找 `lastSession`（同话题、同 `kind`、同 `runtime` 最近结束且带 `session_id` 的运行），优先把任务派回 `prev.machine_id` 并携带 `resumeSessionId` 续接上下文。

引入 Router 后，必须避免「**环境切换意图被 `lastSession` 劫持**」的问题：

- **同一环境**：如果 Router 未指定 `target`，或 `prev.machine_id` 同样满足新的 `target`（且通过 `mayTake`），继续优先回到 `prev.machine_id` 并续接 `resumeSessionId`。
- **环境切换（`lastSession` 覆盖）**：一旦 Router 给出的 `target` 指向了与 `prev.machine_id` 不兼容的环境（例如 `target.machineId` 明确指定了另一台电脑，或 `prev.machine_id` 不满足新的 `target.os` / `target.capabilities`）：
  - **`target` 优先级高于 `lastSession`**：选机时跳过 `prev.machine_id`，改按新 `target` 挑选或排队；
  - 当新运行最终落到不同于 `prev.machine_id` 的机器时，不传入 `resumeSessionId`（因为旧会话文件不在目标机当前本地会话目录，或跨 OS/环境不应复用），而是开启新会话并携带完整话题上下文/恢复提示继续执行。

---

## 3. Linux 本机直跑高权限模式（`runsIn: "host"`，无 `[vm]`）

### 3.1 定位与安全边界

Linux 上除了面向团队共享的 Firecracker microVM 模式（`scripts/runner/host-setup.sh`，每轮任务起一台独立虚拟机），还支持**个人高权限本机直跑模式**（`scripts/runner/host-setup-direct.sh`）：

- **配置形态**：`daemon.toml` 中**不配置 `[vm]` 段**，daemon 向服务器上报 `hello.machine.runsIn = "host"`，直接在宿主机上以当前系统用户拉起 Claude Code / Codex / ACP CLI。
- **能力与定位**：AI 成员拥有与该 Linux 系统用户相同的本机工具链（Rust、Node 24、Bun、Docker、构建工具）、免密 `sudo`（可选）与持久化工作区，适合作为**个人电脑**（在应用里登记为自己的电脑，只跑自己交代的任务）或单人专用高权限云主机。
- **不用于多人共享团队电脑**：本机直跑没有 VM 隔离，同一系统用户下运行的任务能互相访问工作目录、凭据与宿主机资源。多人共用的团队主机请继续使用 `scripts/runner/host-setup.sh`（Firecracker microVM）。

### 3.2 为什么不直接用 UID 0 (`root`) 运行

Linux 本机高权限模式采用**非 root 系统用户（默认 `agent`）+ `NOPASSWD:ALL` sudo + `docker` 组 + `systemd --user` linger**，而不直接用 UID 0 `root` 跑 daemon 和 CLI，原因有两条硬限制：

1. **Claude Code 拒绝在 `root` 下使用 `bypassPermissions`**：
   - daemon 启动 Claude Code 时固定传入 `--permission-mode bypassPermissions`（`-p` 非交互模式没有人可以实时弹窗确认，见 `apps/daemon/src/runtime/claude.rs` 与 `docs/machine-protocol.md`）。
   - Claude Code CLI 出于安全防护，明确拒绝以 `root`（UID 0 / `geteuid() == 0`）身份运行 `--permission-mode bypassPermissions` 并直接报错退出。
   - 使用普通非 root 用户（如 `agent`）搭配 `/etc/sudoers.d/agent` 中的 `agent ALL=(ALL) NOPASSWD:ALL`，既能让 Claude Code 正常以 `bypassPermissions` 启动，又能让需要装系统包、操作服务或调试系统的任务通过 `sudo` 无阻运行。
2. **Linux daemon 以 `systemd --user` 常驻并依赖 `linger`**：
   - `team-chat-daemon install-service`（`apps/daemon/src/service.rs`）在 Linux 上安装的是**用户级 systemd 服务**（`~/.config/systemd/user/<slug>-daemon.service`），并调用 `loginctl enable-linger <user>` 保证主机开机后无人 SSH 登录时服务依然自动启动和拉起自更新（`INVOCATION_ID` + `Restart=always`）。
   - 专用非 root 用户拥有完整的用户态 `systemd --user` 生命周期、`~/.config/<slug>/daemon.toml` 私有配置、独立 `~/.config/gh/` 与 CLI 登录目录，且加入 `docker` 组后可直接操作 Docker 而无需把整个 daemon 进程暴露在 UID 0。

### 3.3 `scripts/runner/host-setup-direct.sh` 自动化准备

`scripts/runner/host-setup-direct.sh` 在 Ubuntu 24.04 LTS 上以 root 幂等执行以下准备工作（支持 `--dry-run` 预演检查）：

- 安装系统开发与运维依赖：`build-essential`、`pkg-config`、`cmake`、`git`、`gh`、`jq`、`ripgrep`、`sqlite3`、`curl`、`ca-certificates`、`unzip`、`zip`、`zstd`、`xz-utils`、`gnupg`、`sudo`、`python3` 等。
- 安装 Docker Engine / Buildx（`--docker` 默认开启，可用 `--no-docker` 跳过）。
- 安装 Node.js 24（官方 tarball + SHA-256 校验）、Bun、全局安装 `@anthropic-ai/claude-code` 与 `@openai/codex`。
- 安装 pinned `sccache` 与用户级 `rustup` 工具链。
- 创建或复用非 root 用户（`--user <name>`，默认 `agent`）：
  - `--sudo`（默认；可用 `--no-sudo` 关闭）：写入 `/etc/sudoers.d/<user>`（内容 `<user> ALL=(ALL) NOPASSWD:ALL`，权限 `0440`），并用 `visudo -cf` 校验。
  - `--docker`（默认；可用 `--no-docker` 关闭）：将用户加入 `docker` 组。
  - 执行 `loginctl enable-linger <user>`。
- 创建并授权工作目录（`--work-root <dir>`，默认 `/srv/runner/runs`）。
- 调用 `scripts/runner/install-daemon.sh --owner <user> --version <ver>` 安装 Linux daemon。
- 在 `~<user>/.config/<slug>/daemon.toml` 生成不含 `[vm]` 段的本机直跑初始配置（若已存在则保留不覆盖），并输出在应用中登记为个人电脑、登录 CLI/GitHub 及启动 `systemd --user` 服务的后续步骤。

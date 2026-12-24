# Dr.COM JSON-lines IPC 协议（drcom-ipc）

本文说明外部进程如何通过 `drcom-daemon` 复用登录、会话、设置、导入和网络恢复。v1.6.0 扩展了命令和快照字段，现有信封与 API 版本号保持不变。

- 协议名：`drcom-ipc`
- 信封协议版本 `protocol_version`：**1**（`drcom-ipc` crate 自己维护）
- 前端契约版本 `api_version`：**1**（`drcom-service` 的 `API_VERSION`，两者独立演进）
- 程序版本 `app_version`：当前为 `1.6.0`（`CARGO_PKG_VERSION`）
- 实现位置：[crates/drcom-ipc](../crates/drcom-ipc)、[crates/drcom-daemon](../crates/drcom-daemon)
- 冻结的契约以 [crates/drcom-service/src/api.rs](../crates/drcom-service/src/api.rs) 为准

下面的 JSON-lines 示例每行一个对象。用 `{...}` 标注的文本仅为节选。完整快照见第 5 节，字段说明见第 6 节，预览与确认示例见第 8 节。

## 1. 适用场景

Slint GUI 直接链接 `drcom-service`。Python、PowerShell、C# 或其他进程可以通过 JSON-lines 调用服务，无需链接 Rust。

`drcom-daemon` 是无界面宿主：它创建一个 `drcom_service::Service`，每秒 `tick()`
一次，把这套能力按本文的 JSON-lines 协议暴露在 **stdio** 或 **回环 TCP** 上。
`drcom-ipc` 是协议实现 crate：信封类型、行帧、服务循环、多客户端广播、阻塞客户端。

```text
              进程内 Rust 前端                         其他进程 / 其他语言
        ┌────────────────────────┐              ┌──────────────────────────┐
        │ drcom-gui (Slint)      │              │ Python / PowerShell / …  │
        └───────────┬────────────┘              └────────────┬─────────────┘
                    │ Command / Snapshot                    │ 一行一个 JSON
                    ▼                                       ▼
        ┌────────────────────────┐              ┌──────────────────────────┐
        │ drcom-service          │◀─────────────│ drcom-daemon + drcom-ipc │
        │ 应用状态机（无 UI 依赖）│  同一份实现   │ stdio / 127.0.0.1 TCP    │
        └───────────┬────────────┘              └──────────────────────────┘
                    ▼
        ┌────────────────────────┐
        │ drcom-core             │
        │ 协议 / 会话 / 网卡 / …  │
        └────────────────────────┘
```

## 2. 为什么使用 JSON-lines

父进程可以通过标准流管理 daemon 的生命周期。客户端只需读写 UTF-8 文本行、解析 JSON 并按编号分派响应。通知和响应共用通道，可以同时观察登录进度和处理其他命令。当前实现不提供 C ABI、HTTP、命名管道或 Unix domain socket。

## 3. 传输方式

### 3.1 stdio（默认，推荐）

宿主进程把 daemon 作为子进程拉起：

```powershell
drcom-daemon --stdio --no-startup-probe --no-auto-login
```

- daemon 的 **stdin = 客户端请求**；
- daemon 的 **stdout = 协议输出（只有 JSON 行，没有任何日志/提示）**；
- daemon 的 **stderr = 日志与状态**（人类可读，允许随时出现）；
- **stdin EOF 视为优雅关闭请求**：daemon 执行下线、发出 `exit_ready`、退出码 0；
- 宿主若不主动关闭 stdin，daemon 会一直运行直到收到 `shutdown` 请求或进程被杀。

stdio 无需监听端口。父进程应限制管道句柄的继承和访问。离线测试给子进程设置 `DRCOM_DAEMON_ISOLATED=1`，从而使用内存配置，不读取真实凭据或写入系统网络。仅使用上面两个启动参数仍会读取本机配置。

### 3.2 TCP 回环

```powershell
drcom-daemon --listen 127.0.0.1:47800 --no-auto-login
drcom-daemon --listen 127.0.0.1:0 --no-startup-probe --no-auto-login
```

- `--listen` 绑定成功后立即在 **stderr** 打印一行：

  ```text
  drcom-daemon listening 127.0.0.1:<实际端口>
  ```

  `PORT=0` 表示由系统分配临时端口，以这一行为准。
- **只允许回环地址**：`127.0.0.1`、`::1`、`localhost`。给出 `0.0.0.0`、局域网 IP
  或公网 IP 会直接拒绝并以退出码 2 结束（登录命令会携带明文密码，协议不提供 TLS/鉴权）。
- 多个客户端可以同时连接、共享同一个 `Service`。每个 TCP 连接建立时都会收到自己的
  `ready` + 当前 `state`，随后的通知广播给所有连接（见 §10）。
- IPv6 回环写作 `--listen [::1]:47800`。

### 3.3 怎么选

| 场景 | 建议 |
| --- | --- |
| 一个宿主程序拉起后端（脚本、桌面应用、测试） | **stdio**：生命周期最简单，无端口、无监听面。 |
| 多个本地进程共享一个后端（托盘守护 + 前端 + 监控） | **TCP 回环**：注意任何本机进程都能连上，见 §13。 |
| 跨机器 / 公网 | **不支持，也不要转发端口。** |

## 4. 帧格式

**一行 = 一个紧凑 UTF-8 JSON 对象 + `\n`。** 没有长度前缀、没有多行对象、没有分块。

- 行内不能出现裸换行；JSON 字符串里的换行由 `\n` 转义表示。
- 接收方兼容 `\r\n`（会去掉行尾 `\r`）；**空行会被忽略**。
- 每行开头的 UTF-8 BOM 会被容忍（对 Windows 客户端友好），其余位置不支持。
- **单行上限 1 MiB（1 048 576 字节，不含行尾换行）**。超限时服务端返回 `id = 0`
  的错误响应；如果能在允许范围内把这一行剩余部分读到行尾，连接保持可用，
  否则关闭连接。
- 不是合法 UTF-8 的行按同上规则返回错误并尽量保持连接。
- 写入方必须**一次写完整行**（服务端实现里 `write_all` 一整行），避免多线程下
  两行内容交错。
- **请求和通知会交错出现在同一条连接上**：客户端必须按 `id` 匹配响应，不能假设
  下一行就是响应。

示例：

```text
{"id":1,"type":"snapshot"}
{"id":2,"type":"ping"}
```

## 5. 连接建立：ready 与初始 state

连接（或 stdio 启动）后，服务端**立即**发送两行：

1. `ready`：协议与版本信息；
2. `state`：当前完整快照。下例取自隔离运行的 v1.6.0。

```jsonl
{"event":"ready","protocol":"drcom-ipc","protocol_version":1,"api_version":1,"app_version":"1.6.0"}
{"event":"state","snapshot":{"api_version":1,"app_version":"1.6.0","connection":{"phase":"disconnected","state_text":"未连接","detail":"没有找到可用的网络连接，请插好网线或连接校园 Wi-Fi 后刷新","online":false,"session_active":false,"online_seconds":null,"online_duration":"--"},"settings":{"username":"","auto_login":false,"auto_reconnect":true,"minimize_to_tray":true,"open_portal_on_login":false,"disable_ipv6":false,"ipv6_busy":false,"start_with_windows":null,"config_status":null,"portal_consent":false,"hide_after_login":true,"theme":"auto","adapter_id":null},"adapter":{"available":false,"name":"未检测到物理网卡","ipv4":"--","mac":"--","gateway":"--","dns":"--","ipv6":"--","mac_mismatch_warning":""},"failure":{"message":"本次运行尚未发生连接问题","time":"--","stage":"--","code":"--","duration":"--","retry":"--","arrears":false,"source":"--"},"probe":{"busy":false,"campus":"未检测","ipv4":"未检测","ipv6":"未检测","campus_state":0,"ipv4_state":0,"ipv6_state":0,"detail":"","checked_at":null},"network_editor":{"visible":false,"adapter_name":"","ip":"","mask":"","gateway":"","dns":"","message":"","busy":false},"campus_page":"","tooltip":"","balance":{"available":false,"estimated_yuan":0,"display":"尚未同步余额","note":"","status":0,"account_bound":false,"source":""},"import_preview":null,"update":{"phase":"","current_version":"","available_version":"","source":"","message":"","progress_percent":0,"package_verified":false,"install_ready":false},"recovery_pending":false}}
```

`ready` 字段：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `event` | string | 固定 `"ready"` |
| `protocol` | string | 固定 `"drcom-ipc"` |
| `protocol_version` | u32 | 信封/帧协议版本，当前 `1` |
| `api_version` | u32 | `drcom-service` 前端契约版本，当前 `1` |
| `app_version` | string | daemon 构建版本（`CARGO_PKG_VERSION`） |

注意：

- 初始 `state` 之后可能**很快又出现新的 `state`**（后端启动时刷新网卡/探测会发布快照）。
  客户端应持续渲染最新的 `state`，不要假设"第二行之后就没有初始通知"。
- TCP 的每个新连接都会收到自己的 `ready` + 当时的 `state`。
- 客户端可以在收到 `ready` 后立即发请求（不必等 `state`），但不能把 `state` 当成响应。

## 6. 快照 Snapshot

`state` 通知和 `snapshot` 请求返回的是**完整快照**：应用它就能重绘整个前端，不需要
回放历史。输入草稿、密码和窗口焦点由客户端单独保持。

### 6.1 顶层字段

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `api_version` | u32 | 契约版本，应为 `1` |
| `app_version` | string | 后端构建版本 |
| `connection` | object | 连接状态（见 6.2） |
| `settings` | object | 账号与当前设置（见 6.3） |
| `adapter` | object | 当前选中的物理网卡（见 6.4） |
| `failure` | object | 当前进程生命周期内最近一次失败卡片（见 6.5） |
| `probe` | object | "检测网络"结果（见 6.6） |
| `network_editor` | object | 静态 IPv4 编辑器的后端状态（见 6.7） |
| `campus_page` | string | Dr.COM 网页只读状态文本，可能为空 |
| `tooltip` | string | 托盘/状态栏摘要文本，可能为空 |
| `balance` | object | 余额或认证服务器报告的限制（见 6.8） |
| `import_preview` | object 或 null | 当前导入任务（见 6.9） |
| `update` | object | 宿主的更新状态（见 6.10） |
| `recovery_pending` | bool | 是否有尚待恢复的网络修改记录 |

### 6.2 `connection`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `phase` | string | 机器可读阶段：`disconnected` / `connecting` / `connected` / `reconnecting` / `disconnecting` / `waiting_for_network` |
| `state_text` | string | 展示用状态：`未连接` / `连接中` / `已连接` / `重连中` / `断开中` / `等待网络` |
| `detail` | string | 状态下一行说明 |
| `online` | bool | 仅当 UDP 会话已认证且心跳正常时为 `true` |
| `session_active` | bool | 除 `disconnected` 外的阶段均为 `true`，包括等待网络和断开中 |
| `online_seconds` | u64 \| null | 在线秒数；不在线时为 `null` |
| `online_duration` | string | 展示用在线时长，例如 `3 分 12 秒`、`--` |

### 6.3 `settings`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `username` | string | 保存的账号，缺失时可回退到配置账号。编辑草稿和当前会话账号由客户端另行区分 |
| `auto_login` | bool | 当前可用的自动登录设置，编辑账号与保存账号不符或凭据不可用时为 `false` |
| `auto_reconnect` | bool | 已保存的自动重连设置 |
| `minimize_to_tray` | bool | 当前关闭到托盘开关 |
| `start_with_windows` | bool \| null | 平台登录自启动状态，无法获取时为 `null`。各平台沿用旧字段名 |
| `config_status` | string 或 null | 保存或读取反馈 |
| `open_portal_on_login` | bool | 是否请求登录后打开公告 |
| `portal_consent` | bool | 用户已同意 HTTP 链接传输当前账号 |
| `disable_ipv6` / `ipv6_busy` | bool | IPv6 禁用状态和修改进度 |
| `hide_after_login` | bool | 登录后自动隐藏。旧偏好无此项时沿用 `minimize_to_tray` |
| `theme` | string | `auto`、`light` 或 `dark` |
| `appearance` | object | `source` 取 `theme`、`wallpaper` 或 `custom`，`rgb` 为三个 0 至 255 的整数，`reduced_motion` 为布尔值。旧快照缺省为图标蓝、启用动效 |
| `adapter_id` | string 或 null | 固定网卡的稳定 ID，`null` 表示自动选择 |

**快照没有密码字段。** 密码只在 `login` / `save_account` / `save_settings` 命令里出现（见 §13）。

### 6.4 `adapter`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `available` | bool | 是否找到可用物理网卡 |
| `name` | string | 网卡友好名，或 `未检测到物理网卡` |
| `ipv4` | string | IPv4 地址或 `--` |
| `mac` | string | 大写冒号分隔 MAC 或 `--` |
| `gateway` | string | 逗号分隔网关列表或 `--` |
| `dns` | string | 逗号分隔 DNS 列表或 `--` |
| `ipv6` | string | 全局 IPv6 摘要或 `--` |
| `mac_mismatch_warning` | string | 当前网卡和已确认归属的登记 MAC 不匹配时给出的提示 |

### 6.5 `failure`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `message` | string | 失败原因（可能带处理建议） |
| `time` | string | 发生时刻 `YYYY-MM-DD HH:MM:SS` 或 `--` |
| `stage` | string | 失败阶段，例如 `认证`、`网络通信` |
| `code` | string | 稳定错误码，例如 `DRCOM-21`、`NETWORK-TimedOut` |
| `duration` | string | 本次尝试耗时 |
| `retry` | string | 下一步动作（不重试/将在 N 秒后重试…） |
| `arrears` | bool | 是否属于欠费、停机或费用限制 |
| `source` | string | 失败来源提示 |

### 6.6 `probe`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `busy` | bool | 检测进行中；前端应禁用按钮 |
| `campus` | string | 校内 Ping 结果，未检测为 `未检测` |
| `ipv4` | string | 公网 IPv4 HTTPS 结果 |
| `ipv6` | string | 公网 IPv6 HTTPS 结果 |
| `campus_state` / `ipv4_state` / `ipv6_state` | u8 | 0 未检测、1 正常、2 警告、3 失败、4 禁用 |
| `detail` | string | 简短诊断摘要 |
| `checked_at` | string 或 null | 检测时间及可能的过期提示 |

### 6.7 `network_editor`

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `visible` | bool | 编辑器是否应显示 |
| `adapter_name` | string | 目标网卡名 |
| `ip` / `mask` / `gateway` / `dns` | string | 表单初值 |
| `message` | string | 校验/执行反馈 |
| `busy` | bool | 正在应用系统网络配置 |

调用 `apply_network` 时仍需传递 `dns` 字符串。留空或与网卡原值相同时跳过 DNS 写入，填写不同的 IPv4 地址会替换原列表。打开编辑器会取消待执行的自动登录，应用期间后端拒绝新的登录请求。

### 6.8 `balance`

`available` 与 `account_bound` 是布尔值，分别表示是否有可展示的余额或限制、是否存在匹配账号的余额记录。`estimated_yuan` 是 i32，`display` 和 `note` 是显示文案。`status` 为 0 未同步、1 正余额、2 零余额、3 估算为负、4 服务器限制。`source` 为 `portal`、`estimate`、`server` 或空字符串。遇到服务器限制时优先展示提示，金额本身不能证明账号已欠费。旧记录归属不明时需重新同步。

### 6.9 `import_preview`

无任务时为 `null`。任务对象含 `task_id`（u64）、`busy`、`visible`、`account_confirmation_required`（布尔值）。其余字段 `source`、`username`、`balance`、`mac`、`ipv4`、`mask`、`gateway`、`dns`、`message` 都是字符串，未识别的资料是空字符串。这里的 `balance` 是预览文本，区别于顶层余额对象。

### 6.10 `update`

`phase`、`current_version`、`available_version`、`source` 和 `message` 是字符串。`progress_percent` 是 u8，`package_verified` 与 `install_ready` 是布尔值。GUI 中的更新控制器在自己的服务实例发布状态。独立 daemon 返回默认值，IPC v1 没有检查、下载或安装更新的命令。

第 5 节的第二行给出了完整快照。第 8 节展示非空预览。

## 7. 消息类型

### 7.1 请求 Request

```json
{"id":1,"type":"snapshot"}
```

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `id` | u64 | 客户端自选请求 id，服务端原样回显。建议从 1 开始。协议允许 0，但无法恢复请求编号的错误响应也使用 0。 |
| `type` | string | `command` / `snapshot` / `ping` / `shutdown` |

四种请求：

| `type` | 额外字段 | 说明 |
| --- | --- | --- |
| `snapshot` | — | 只读地取当前快照，不改变任何状态 |
| `ping` | — | 健康检查，返回协议/版本信息 |
| `command` | `command`：一个命令对象 | 1:1 转发给 `Service::execute` |
| `shutdown` | — | 执行 `Command::Shutdown`，回应后 daemon 优雅退出 |

示例：

```jsonl
{"id":1,"type":"snapshot"}
{"id":2,"type":"ping"}
{"id":3,"type":"command","command":{"command":"refresh_adapter"}}
{"id":4,"type":"shutdown"}
```

- 同一连接上可以连续发多个请求，服务端按到达顺序逐个处理、逐个回应；客户端应按
  `id` 匹配。不要依赖"响应顺序与通知顺序"。
- 网卡枚举或偏好写入可能延迟当前连接的后续请求。不同 TCP 连接共享服务，写入操作也可能相互等待。

### 7.2 响应 Response

成功时 `ok = true`，并且恰好携带一个结果字段：

```text
{"id":1,"ok":true,"snapshot":{...}}
{"id":2,"ok":true,"info":{"protocol":"drcom-ipc","protocol_version":1,"api_version":1,"app_version":"1.6.0"}}
{"id":3,"ok":true,"text":"DrCom 校园网助手 1.6.0\n检测结果生成时间：…"}
```

失败时：

```json
{"id":42,"ok":false,"error":"invalid request: unknown variant `warp`, expected one of `command`, `snapshot`, `ping`, `shutdown`"}
```

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `id` | u64 | 回显请求 id；解析失败且读不到 id 时为 `0` |
| `ok` | bool | 是否成功 |
| `snapshot` | object \| 省略 | 读取快照或执行普通命令返回的完整状态 |
| `text` | string \| 省略 | 成功且命令返回文本时（当前只有 `diagnostics_text`） |
| `info` | object \| 省略 | `ping` 的协议/版本信息（字段同 `ready` 去掉 `event`） |
| `error` | string \| 省略 | 失败原因，面向开发者，不保证稳定 |

`info` 示例：

```json
{"protocol":"drcom-ipc","protocol_version":1,"api_version":1,"app_version":"1.6.0"}
```

### 7.3 服务端通知 Notification

与 `ready` 共用"带 `event` 字段的 JSON 对象"这一外形，但方向是服务端 → 客户端，
并且**没有 `id`**。`drcom-service` 的通知被原样转发：

| `event` | 额外字段 | 含义 |
| --- | --- | --- |
| `state` | `snapshot` | 刷新后端展示状态，保留输入草稿。 |
| `hide_to_tray` | `note` | 登录后隐藏计时到期，非 GUI 客户端可忽略 |
| `open_url` | `url` | 已同意的公告链接，可能包含账号 |
| `arrears_alert` | `message`、`pay_url` | 余额提醒或服务器费用限制，由用户决定是否打开缴费页 |
| `fill_username` | `username` | 确认导入后填入账号。跨账号清空密码草稿和自动登录，原账号不变时保留密码 |
| `exit_ready` | — | daemon 即将关闭所有连接。超时处理见第 14 节。 |

示例：

```text
{"event":"state","snapshot":{...}}
{"event":"hide_to_tray","note":"已连接，正在保持在线"}
{"event":"exit_ready"}
```

客户端必须**忽略未知的 `event`**（未来可能增加事件），不能因此断开或报错。
收到 `exit_ready` 后应停止发送请求并等待连接关闭。

## 8. 命令 Command

请求的 `type` 取 `command`，内层对象的 `command` 指定操作。下表给出完整的内层 JSON，可替换下例中的 `{"command":"refresh_adapter"}`。示例中的账号和密码均为虚构值。涉及凭据、系统网络、账户归属和自启动的操作需先取得用户确认。

```json
{"id":10,"type":"command","command":{"command":"refresh_adapter"}}
```

除了 `diagnostics_text` 返回 `text`，其余命令均返回 `snapshot`。认证、探测与系统网络修改的结果通过后续 `state` 通知送达。`ok:true` 表示服务收到了可解析的命令，校验、权限或保存仍可能失败。检查 `connection.detail`、`failure`、`settings.config_status`、`network_editor.message` 和 `import_preview.message`。进程内 `CommandFeedback` 不经 IPC 传输。

### 8.1 会话与网络

| 命令对象 | 行为 |
| --- | --- |
| `{"command":"login","username":"demo","password":"example","auto_reconnect":true}` | 启动认证，不负责保存账号。等待 `connection.online` 判断是否成功 |
| `{"command":"logout"}` | 取消等待中的自动登录，停止会话并按需下线 |
| `{"command":"refresh_adapter"}` | 重新枚举网卡。连通性检测需另发 `probe` |
| `{"command":"probe","kind":"all"}` | `campus` 为校内，`internet` 为外网 IPv4 和 IPv6，`all` 为全部 |
| `{"command":"open_network_editor"}` | 选定目标网卡并读取表单，检查 `network_editor.visible` |
| `{"command":"close_network_editor"}` | 非忙碌时丢弃编辑器状态 |
| `{"command":"apply_network","ip":"192.0.2.10","mask":"255.255.255.0","gateway":"192.0.2.1","dns":""}` | 应用用户确认的数值，DNS 留空或与原值相同则保留。进度见 `network_editor.busy` |
| `{"command":"set_disable_ipv6","enabled":true}` | 修改目标网卡 IPv6 并在成功后保存。进度见 `settings.ipv6_busy` |
| `{"command":"restore_network","mode":"previous"}` | `previous` 恢复上次配置，`automatic` 恢复自动获取 IP 和 DNS，`ipv6` 恢复 IPv6 |
| `{"command":"diagnostics_text"}` | 返回含遮挡地址、错误码和探测状态的脱敏诊断文本 |
| `{"command":"shutdown"}` | 退出整个 daemon，等价于顶层 `{"id":11,"type":"shutdown"}` |

`preview_network` 是 Rust 进程内方法。IPC 客户端应自行展示当前网卡、计划修改的字段、系统授权和短暂断网风险。确认后再发修改或恢复命令。存在会话时先下线，等待写入结束再重新登录。

### 8.2 账号、设置与隐私

| 命令对象 | 行为 |
| --- | --- |
| `{"command":"switch_account","username":"demo"}` | 更改编辑账号，取消旧导入及待执行的自动登录。不会保存账号或切换现有会话 |
| `{"command":"save_account","username":"demo","password":"example"}` | 保存账号和凭据。换账号需要新密码并默认关闭自动登录。同账号空密码保留原凭据 |
| `{"command":"save_preferences","auto_login":false,"auto_reconnect":true,"autostart":false,"minimize_to_tray":true,"open_portal_on_login":false,"disable_ipv6":false}` | 成组保存普通设置，不改密码。开启自动登录须先保存当前账号 |
| `{"command":"save_appearance","theme":"auto","hide_after_login":true,"adapter_id":null}` | `theme` 可选 `auto`、`light`、`dark`。固定网卡使用稳定 ID，自动选择传 `null` |
| `{"command":"set_portal_consent","agreed":false}` | 用户明确授权时传 `true`。撤销许可同时关掉自动打开公告 |
| `{"command":"clear_saved_password","username":"demo","auto_reconnect":true,"minimize_to_tray":true,"open_portal_on_login":false,"disable_ipv6":false}` | 清除对应保存账号的密码并关闭自动登录，取消当前自动重试。无需发送原密码 |

`save_preferences` 的 `autostart` 可能写入系统自启动。手动和自动打开校园网之窗都会通过 HTTP URL 传送当前账号。应先解释风险，用户同意后才发 `set_portal_consent`，再按其选择保存 `open_portal_on_login`。`save_appearance` 同时保存明暗模式、登录后隐藏和网卡选择，切换网卡前应结束会话和正在进行的任务。可附加 `"appearance":{"source":"theme","rgb":[37,99,235],"reduced_motion":false}`，省略该对象时保留原配色与动效偏好。列举稳定网卡 ID 的 `adapter_choices()` 仅进程内可用。

### 8.3 预览、确认与取消导入

同一服务只允许一个导入任务。客户端取得 `info.php` 页面或复制的文本后将其作为 `raw_text` 提交。`source` 是简短来源标签，服务只保留前 32 个字符。请使用 `clipboard`、`file` 等不含路径和账号的标签。

```json
{"id":30,"type":"command","command":{"command":"preview_self_service","raw_text":"电子信箱\tdemo@mails.jlu.edu.cn\n账户余额\t40\n网卡物理地址\tAA:BB:CC:DD:EE:FF\nIP地址\t192.0.2.10","source":"clipboard"}}
```

`busy:true` 表示正在处理。收到 `visible:true` 的预览后，取 `snapshot.import_preview` 对象。下例为新建隔离实例的第一次导入。

```json
{"visible":true,"busy":false,"task_id":1,"source":"clipboard","username":"demo","balance":"40","mac":"AA:BB:CC:DD:EE:FF","ipv4":"192.0.2.10","mask":"","gateway":"","dns":"","message":"请核对要导入的资料，网络参数需另行应用","account_confirmation_required":true}
```

展示时遮挡账号、MAC 与地址。确认和取消二选一，将 `task_id` 替换为服务实际返回的值，该编号与请求 `id` 无关。确认例将余额和登记 MAC 归入 `demo`，不填网络参数。

```json
{"id":31,"type":"command","command":{"command":"confirm_self_service_import","task_id":1,"bind_to_username":"demo","update_balance":true,"update_registered_mac":true,"fill_network":false}}
```

若用户选择取消，则发送取消请求。

```json
{"id":32,"type":"command","command":{"command":"cancel_self_service_import","task_id":1}}
```

- 有识别账号时，非空 `bind_to_username` 必须与之相同。无账号时，只允许明确绑定当前编辑账号。需先发 `switch_account` 再开始预览，以免切换导致旧任务取消。
- 仅填网络参数时，传 `bind_to_username:""`、`update_balance:false`、`update_registered_mac:false`、`fill_network:true`。网络参数仅在离线且允许时填入编辑器，无法选中网卡时仅可预览。系统修改还需单独确认 `apply_network`。
- 成功绑定后会收到 `fill_username`，保存账号和密码仍需另发 `save_account`。编辑账号、会话或目标网卡已变时应重新导入。失败时查看预览消息和当前快照。取消只清除匹配的任务，已完成的写入不会撤销。

### 8.4 旧命令兼容

| 命令对象 | v1.6.0 行为 |
| --- | --- |
| `{"command":"save_settings","username":"demo","password":"example","auto_login":false,"auto_reconnect":true,"autostart":false,"minimize_to_tray":true}` | 合并保存凭据与普通偏好，新客户端可分别用 `save_account` 和 `save_preferences` |
| `{"command":"import_self_service","raw_text":"IP地址\t192.0.2.10","open_editor":true}` | 一步式兼容路径，识别账号时直接绑定资料。无账号时跳过余额和 MAC，若也没有网络参数则要求改用预览 |
| `{"command":"set_minimize_to_tray","enabled":true}` | 即时更改关闭行为，持久化需另发 `save_preferences` |
| `{"command":"set_open_portal_on_login","enabled":false}` | 即时更改自动打开请求，实际通知仍受隐私同意控制 |

`save_settings`、`save_preferences` 和 `clear_saved_password` 的 `open_portal_on_login` 与 `disable_ipv6` 可省略，反序列化默认 `false`。前者影响偏好，后者仅为兼容字段，只有 `set_disable_ipv6` 负责显式切换。`import_self_service` 的 `open_editor` 默认为 `false`。

## 9. 错误处理

错误是**按请求**返回的，连接通常继续可用：

| 情况 | 响应 |
| --- | --- |
| JSON 语法错误 | `{"id":0,"ok":false,"error":"invalid JSON: …"}` |
| 顶层不是对象 / 缺 `type` / 未知 `type` | 能读到数字 `id` 就用它，否则 `0` |
| 未知命令变体 / 字段类型错误 | 用请求的 `id` 返回 `ok:false` |
| 行超过 1 MiB | `id = 0`，错误文本包含 `1048576`；整行被读掉则连接保持 |
| 行不是合法 UTF-8 | `id = 0`，错误文本包含 `UTF-8`；整行被读掉则连接保持 |

无法恢复到行边界的输入（例如超过单行限制后再丢弃 16 MiB 仍未找到换行）会在报错后**关闭连接**；
连接级 I/O 错误也会直接关闭。客户端应把"连接关闭"视为可恢复故障：重新连接、
重读 `ready` + `state` 即可重新同步。

其他约定：

- 协议不提供逐个请求的截止时间。客户端超时后先重新读取状态，避免重复提交凭据、系统修改或导入确认。TCP 宿主另设写入超时。
- `error` 字符串用于诊断与显示，**不要**用字符串匹配做业务分支；`ok` 才是稳定信号。
- 命令执行失败（例如账号密码被拒）通常不是 `ok:false`，而是 `ok:true` + 后续快照里的
  `failure` 卡片；`ok:false` 表示"请求本身没被受理"。

## 10. 多客户端语义（TCP）

- daemon 只有一个 `Service`、一个 1 秒 ticker；所有连接共享同一份状态。
- 状态通知向所有订阅连接广播，命令响应只回到发起连接。编辑账号、预览任务和会话全局共享，`task_id` 不提供访问隔离。
- `state` 通知与命令响应可能交错：同一命令可能先收到 `state`、再收到 `snapshot` 响应，
  也可能反过来（不同线程写入）。两者都是完整快照。怀疑顺序过时时，主动请求 `snapshot` 重新对齐。
- 每个客户端有独立的有界通知队列（64 条）。客户端如果长期不读、队列写满，会被
  从广播中**安全移除**（不会阻塞后端，也不会影响其他客户端）；它的请求/响应仍可用，
  但需要重新连接才能重新收到通知。死连接同理。
- 任一客户端的 `shutdown` 会结束**整个 daemon**（退出码 0），并向所有客户端广播
  `exit_ready`。这是单后端、单用户模型，没有"只关我的连接"。

## 11. 会话与刷新触发条件

- daemon 每秒执行 `Service::tick()`。在线时刷新时长，同时推进待执行的自动登录、登录后隐藏和余额提醒。客户端无需发送 tick。离线空闲时未必有通知。
- `login` 在已有会话、导入中、网络写入中或正在退出时无法启动。连接中、等待网络和重连中可用 `logout` 取消。网页探测发现外部认证时跳过本次自动登录。`campus_page` 不表示当前程序已建立 UDP 会话。
- 系统网络变化经至少 350 毫秒合并，在后续节拍唤醒会话，空闲时刷新网卡。等待自动登录时，若无新事件约每 10 秒复查网卡。手动刷新发 `refresh_adapter`，需要检测时另发 `probe`。
- 网络或会话变化会使旧检测失效，超过 5 分钟的结果会标记过期。`snapshot` 只读当前状态，不触发新的网卡枚举或联网操作。

## 12. 版本与兼容性

三个版本号彼此独立：

| 名称 | 所在位置 | 当前值 | 升级规则 |
| --- | --- | --- | --- |
| `protocol_version` | `drcom-ipc` crate | `1` | 信封、帧格式或请求/响应外形发生**破坏性**变化时 +1 |
| `api_version` | `drcom-service` 的 `API_VERSION` | `1` | `Command` / `Snapshot` / `Notification` 契约发生破坏性变化时 +1 |
| `app_version` | daemon 构建 | `1.6.0` | 程序发布版本，仅用于诊断 |

兼容规则：

1. 加字段/加通知事件是**兼容**变更（serde 默认忽略未知字段；客户端应忽略未知事件）。
2. 删除字段、改变字段类型/含义、增加必填字段、改变现有命令语义是破坏性变更，
   必须提升对应版本号。
3. 客户端应在 `ready` 里检查 `protocol` 与 `protocol_version`，并核对
   `api_version == 1`；不匹配时明确报"版本不兼容"，不要盲目发送命令。
4. `error` 文案、中文显示文本、`app_version` 不构成机器可依赖的接口。
5. 当前没有能力协商。旧 daemon 可能返回同样的版本号却不支持新命令。应处理未知命令响应，尤其不能在预览失败后静默退回一步式导入。

## 13. 安全说明

- 优先使用 stdio。回环 TCP 没有认证、TLS 或按客户端划分的权限。任何可连接本机端口的进程都可能读取快照、改设置、确认导入或关闭整个 daemon。不要通过转发或代理把端口暴露给其他机器。
- `login`、`save_account` 和 `save_settings` 携带明文密码。不要记录请求、终端历史或完整收发内容。`form_seed()` 仅在进程内可用。Windows 通过 DPAPI 保护偏好，macOS 和 Linux 分别用 Keychain 和 Secret Service 存储密码。
- `raw_text` 可能含完整账号资料。`import_preview`、`settings.username`、网卡字段及 `fill_username`、`open_url` 等通知也含个人信息，转发、录屏或截图前先脱敏。客户端自行遮挡预览，提交时仍须使用原始账号。
- `diagnostics_text` 仅返回脱敏报告，隐藏自由文本、路径和日志。完整导出属于桌面进程内操作，需要用户确认。不得向诊断文本追加表单密码或导入原文。
- 普通启动开关不会禁止写操作。调试协议建议为 daemon 子进程设置 `DRCOM_DAEMON_ISOLATED=1`。正式使用时，保存自启动、应用静态网络和更改 IPv6 都可能影响本机。

## 14. `drcom-daemon` 命令行参考

```text
用法：
  drcom-daemon [--stdio] [选项]
  drcom-daemon --listen <ip:port> [选项]

传输：
  --stdio                 通过标准输入/输出提供协议（默认）
  --listen <ip:port>      在回环地址上监听 TCP；端口 0 表示自动分配，
                          实际地址打印到 stderr
  --no-startup-probe      启动时不访问 Dr.COM 网页状态（只读探测）
  --no-auto-login         忽略配置里的自动登录；诊断/脚本务必加上，
                          避免自动抢占真实校园网会话
  --help, -h              显示帮助并退出
  --version, -V           显示版本并退出
```

- 不带参数等价于 `--stdio`。
- `--stdio` 与 `--listen` 同时出现是参数错误（退出码 2）。
- `--listen` 也接受 `--listen=<ip:port>` 与 `localhost:<port>`。
- 默认与 GUI 共用 `drcom.ini` 搜索路径和偏好。设置 `DRCOM_DAEMON_ISOLATED=1` 时改用 `ServiceOptions::for_test()`。
- `--help` / `--version` 输出到 **stdout**（此时还没有开始服务，不违反"stdout 只有协议"）；
  运行后的所有日志都到 **stderr**。
- 成功监听后 stderr 固定出现 `drcom-daemon listening <addr>`。

退出码：

| 退出码 | 含义 |
| --- | --- |
| `0` | 正常/优雅退出：收到 `shutdown`、stdin EOF，或后端已确认下线 |
| `1` | 运行时错误：绑定失败、协议 I/O 不可恢复等（stderr 有原因） |
| `2` | 参数错误：未知参数、非法/非回环监听地址、传输冲突 |
| 其他 | 被系统/用户强制终止（例如 Ctrl+C、`taskkill`），**不保证已下线** |

生命周期：

```text
启动 ──► ready ──► state ──► 请求/通知循环 ──┬─► shutdown 请求（先写响应）
                                          ├─► stdin EOF（stdio）
                                          └─► 后端主动 ExitReady
                                                   │
                    退出前：释放被缓冲的通知 ──► exit_ready ──► 关闭连接 ──► 退出 0
```

daemon 在 `shutdown` 请求的响应写出后释放暂存通知。预期有活动会话时最多等待约 10 秒，其他情况下等待约 300 毫秒。未及时收到服务层确认时宿主仍会补发 `exit_ready` 并结束。收到该事件并不能证明远端认证服务器已确认下线。请在网络修改结束后再退出，避免强杀进程。

## 15. 最小客户端示例

完整、可直接运行的脚本在 [examples/ipc/](../examples/ipc/)：`client.py` 与
`client.ps1`（都只用标准库，且用 `--no-startup-probe --no-auto-login` 拉起 daemon）。
下面只是最小骨架。

以下两个片段均为 Windows 下的隔离示例。先从仓库根目录运行 `cargo build --locked -p drcom-daemon`，再启动客户端。其他平台可调整可执行文件路径。

### Python 3

```python
import json
import os
import subprocess

with subprocess.Popen(
    [r"target\debug\drcom-daemon.exe", "--stdio"],
    env={**os.environ, "DRCOM_DAEMON_ISOLATED": "1"},
    stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    text=True, encoding="utf-8",
) as proc:
    ready = json.loads(proc.stdout.readline())
    assert ready["protocol"] == "drcom-ipc"
    assert ready["protocol_version"] == ready["api_version"] == 1
    initial = json.loads(proc.stdout.readline())
    assert initial["event"] == "state"

    def request(req_id, kind, **fields):
        obj = {"id": req_id, "type": kind, **fields}
        proc.stdin.write(json.dumps(obj) + "\n")
        proc.stdin.flush()
        for line in proc.stdout:
            item = json.loads(line)
            if item.get("id") == req_id:
                if not item["ok"]:
                    raise RuntimeError(item["error"])
                return item
            # 桌面客户端在这里处理穿插的事件。
        raise EOFError("daemon closed")

    preview = request(1, "command", command={
        "command": "preview_self_service",
        "source": "example", "raw_text": "账户余额 40",
    })["snapshot"]["import_preview"]
    assert preview["visible"] and preview["account_confirmation_required"]
    result = request(2, "command", command={
        "command": "cancel_self_service_import", "task_id": preview["task_id"],
    })
    assert result["snapshot"]["import_preview"] is None
    request(3, "shutdown")
    exited = any(json.loads(line).get("event") == "exit_ready" for line in proc.stdout)
    assert exited
    print("exit", proc.wait(timeout=12))
```

### Windows PowerShell

```powershell
$psi = [System.Diagnostics.ProcessStartInfo]::new()
$psi.FileName = "target\debug\drcom-daemon.exe"
$psi.Arguments = "--stdio"
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $true
$psi.EnvironmentVariables["DRCOM_DAEMON_ISOLATED"] = "1"
$psi.RedirectStandardInput = $true
$psi.RedirectStandardOutput = $true
$psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
$process = [System.Diagnostics.Process]::Start($psi)
try {
    $ready = $process.StandardOutput.ReadLine() | ConvertFrom-Json
    if ($ready.protocol -ne 'drcom-ipc' -or $ready.protocol_version -ne 1 -or $ready.api_version -ne 1) {
        throw 'Unsupported protocol'
    }
    $state = $process.StandardOutput.ReadLine() | ConvertFrom-Json
    $state.snapshot.connection.state_text
    $process.StandardInput.WriteLine('{"id":1,"type":"shutdown"}')
    $process.StandardInput.Flush()
    while ($null -ne ($line = $process.StandardOutput.ReadLine())) {
        $message = $line | ConvertFrom-Json
        if ($message.id -eq 1 -and -not $message.ok) { throw $message.error }
        if ($message.event -eq 'exit_ready') { break }
    }
} finally {
    $process.StandardInput.Close()
    if (-not $process.WaitForExit(12000)) { throw 'Shutdown timed out' }
    $process.ExitCode
    $process.Dispose()
}
```

运行仓库中的脚本时，可在当前 PowerShell 会话设置隔离环境变量。

```powershell
cargo build --locked -p drcom-daemon
$env:DRCOM_DAEMON_ISOLATED = "1"
python examples\ipc\client.py
powershell -NoProfile -File examples\ipc\client.ps1
```

> Windows PowerShell 5.1 的控制台若显示中文乱码，先执行 `chcp 65001`（不影响协议，
> 只影响终端显示）。示例使用 UTF-8 解析协议。

## 16. 一次完整会话（节选）

```text
# daemon -> 客户端（连接建立）
{"event":"ready","protocol":"drcom-ipc","protocol_version":1,"api_version":1,"app_version":"1.6.0"}
{"event":"state","snapshot":{...}}

# 客户端 -> daemon
{"id":1,"type":"ping"}

# daemon -> 客户端（info 为 ping 结果）
{"id":1,"ok":true,"info":{"protocol":"drcom-ipc","protocol_version":1,"api_version":1,"app_version":"1.6.0"}}

# 客户端 -> daemon
{"id":2,"type":"command","command":{"command":"refresh_adapter"}}

# 命令执行期间可能先收到新的 state（完整快照）
{"event":"state","snapshot":{...}}

# daemon -> 客户端（命令响应）
{"id":2,"ok":true,"snapshot":{...}}

# 客户端 -> daemon
{"id":3,"type":"shutdown"}

# daemon -> 客户端（先响应，再通知，再关闭）
{"id":3,"ok":true,"snapshot":{...}}
{"event":"state","snapshot":{...}}
{"event":"exit_ready"}
```

## 17. 已知限制

- 仅本机：stdio 或回环 TCP，没有远程/鉴权/TLS。
- 没有通用的请求取消、请求截止时间或按事件类型过滤。自助导入可通过 `cancel_self_service_import` 取消任务。
- 一个连接上的请求按顺序处理；慢命令会阻塞该连接后续请求。
- 慢客户端会被移出通知广播（队列 64 条），需要重连重新同步。
- `shutdown` 是全局的；没有"仅关闭我的连接"。
- 协议在各平台相同，系统凭据、网卡操作和提权方式随平台变化。
- 命名管道 / Unix socket 尚未实现；若需要，复用同一套信封。

## 18. 代码索引

| 内容 | 位置 |
| --- | --- |
| 信封、行帧、1 MiB 上限 | `crates/drcom-ipc/src/protocol.rs` |
| 服务循环、握手、请求分发 | `crates/drcom-ipc/src/server.rs` |
| 多 TCP 客户端广播 | `crates/drcom-ipc/src/hub.rs` |
| 阻塞客户端（stdio/TCP） | `crates/drcom-ipc/src/client.rs` |
| daemon 参数、stdio/TCP 宿主、tick、退出 | `crates/drcom-daemon/src/main.rs` |
| 示例客户端 | `examples/ipc/client.py`、`examples/ipc/client.ps1` |
| 冻结的契约 | `crates/drcom-service/src/api.rs` |

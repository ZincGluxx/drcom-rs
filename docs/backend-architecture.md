# DrCom Campus Rust v1.6.0 后端架构

桌面端通过 [drcom-service](../crates/drcom-service/src/service.rs) 在进程内驱动认证。其他语言的客户端可以启动 `drcom-daemon`，通过 JSON-lines 调用同一服务。两条路径都使用 [api.rs](../crates/drcom-service/src/api.rs) 定义的命令、快照与通知。接入示例见[前端指南](frontend-guide.md)和 [IPC 协议](ipc-protocol.md)。

## 分层与依赖

箭头指向调用方依赖的库。

```text
桌面 UI → drcom-gui ───→ drcom-service ──→ drcom-core
                  └───→ drcom-update
外部客户端 ── stdio / 回环 TCP ──→ drcom-daemon ──→ drcom-ipc ──→ drcom-service
命令行 → drcom-cli ────→ drcom-core
                  └───→ drcom-update
```

| crate | 责任与关键入口 |
| --- | --- |
| `drcom-core` | `protocol`、`auth`、`keepalive`、`session` 实现认证和会话。`adapter`、`route`、`network_events`、`connectivity`、`network_recovery` 处理网卡、探测与恢复。`preferences`、`self_service`、`event_log` 负责偏好、导入解析和有界内存日志 |
| `drcom-service` | `api.rs` 定义契约。`service.rs` 管理会话和调度。`service/{account,imports,network,report}.rs` 分别处理账号、预览与确认、网络变化与恢复、诊断报告 |
| `drcom-ipc` | 行帧、信封、请求分发、通知广播与阻塞客户端 |
| `drcom-daemon` | 持有单个 `Service`，驱动定时任务并通过标准流或回环 TCP 提供 IPC |
| `drcom-gui` | Slint 窗口、托盘、单实例与受控退出。`ui_backend.rs` 与 `ui_backend/` 管理表单草稿、系统对话框和命令映射。`updater.rs` 驱动桌面更新 |
| `drcom-cli` | 直接驱动 `drcom_core::session::LoginSession`，向脚本提供逐阶段 `SessionEvent`。还提供更新子命令 |
| `drcom-update` | GUI 与 CLI 共用的GitHub 稳定版检查、下载内容校验、安装准备 |

`drcom-core` 不依赖服务层或 UI。`drcom-service` 的运行时依赖是 `drcom-core` 与 `serde`。窗口、剪贴板、导出、系统浏览器、更新交互由宿主负责。GUI 也直接使用 core 的平台辅助能力。daemon 直接依赖服务和 IPC 库。用 `cargo tree -p drcom-service` 检查依赖方向。

### 扩展边界

1. GUI 通过服务命令驱动会话。CLI 为逐阶段的脚本事件直接使用 `LoginSession`，其他前端可复用服务的会话状态机。
2. 快照是只读的展示状态。表单草稿和系统交互留在宿主，新增跨端共享状态时再扩展服务契约。
3. 服务持有会话线程和停止句柄。`Logout` 结束登录尝试或会话，服务继续运行。`Shutdown` 请求退出，前端等到 `ExitReady` 后再结束事件循环。直接调用 `std::process::exit` 可能跳过下线过程。

## 生命周期与数据流

1. 宿主创建 `Service::new(ServiceOptions::default())`。服务查找 `drcom.ini`，加载偏好、自启动和网络恢复状态，刷新网卡并尝试订阅系统网络事件。启用 `startup_probe` 时会只读查询校园网页状态。若网页已有认证，跳过本次自动登录，避免接管外部会话。
2. 前端通过 `subscribe` 注册通知接收器，再取 `snapshot()`。进程内登录表单可以用 `form_seed()` 初始化。后续快照更新展示状态，输入中的账号、密码、编辑器草稿与焦点由前端维护。
3. `execute(Command)` 返回 `CommandOutcome::Snapshot` 或 `DiagnosticsText` 的 `CommandOutcome::Text`。进程内调用 `execute_with_feedback` 还能得到 `CommandFeedback`。鉴权、网络探测和系统网络修改在后台执行。网卡枚举、读写偏好、导入解析等可能在调用线程完成。
4. `Notification::State` 带完整快照。其他通知包括 `HideToTray`、`OpenUrl`、`ArrearsAlert`、`FillUsername` 和 `ExitReady`。响应与通知可能交错。需要重新对齐时主动取最新快照。
5. 退出时发 `Shutdown`。服务停止接收新会话，取消待执行任务，等待正在进行的会话及网络修改收尾后发送 `ExitReady`。GUI 经统一入口结束事件循环。安装已验证更新也要先完成这个流程。daemon 的退出等待有上限，详见 [IPC 生命周期](ipc-protocol.md)。

`Service` 可克隆。`Sink` 是 `Arc<dyn Fn(Notification) + Send + Sync>`，在触发变化的线程上同步调用。接收器应快速将消息转入队列，GUI 使用 `slint::invoke_from_event_loop`。服务内部把偏好写入与状态锁分开，避免在写盘过程中长期持有状态锁。接收器应避免递归执行命令或等待 UI。

### 会话、刷新与定时任务

- 手动登录与待执行的自动登录都要先占用会话位置。存在会话、导入任务、网络写操作或正在退出时，服务会阻止新的登录。`Logout` 可以取消等待中的自动登录，也会唤醒正在等待的会话。可重试故障进入退避并重新选择适合的网卡。固定网卡缺失时等待该设备恢复，避免悄悄切换到另一块网卡。
- daemon 每秒驱动一次 `tick()`。GUI 每秒调用 `tick_gui(window_visible)`，窗口释放后停止仅为时长变化而推送快照，网络事件、自动登录、余额检查和登录后隐藏计时仍会推进。连续 GUI 节拍相隔超过 35 秒时补发一次网络变化信号。
- `network_changed()` 将待处理事件合并。经过至少 350 毫秒并等网络写操作结束后，后续节拍会唤醒会话控制器，空闲时在后台重新枚举网卡。手动 `RefreshAdapter` 刷新网卡视图，`Probe` 才启动指定的连通性检测。会话或网络变化使旧检测失效，探测结果超过 5 分钟会被标记过期。
- 在等待自动登录时，网络变化可触发提前检查。没有新事件时约每 10 秒重新检查网卡，原有等待期限仍然有效。余额按本地年月估算，定时检查间隔约 60 秒。

### 账号、凭据与自助资料

`SaveAccount` 保存凭据，`SavePreferences` 更改普通偏好及系统自启动，`SaveAppearance` 保存主题、登录后隐藏和固定网卡。`SetPortalConsent` 单独记录 HTTP 公告页传输当前账号的同意。`SaveSettings` 保留给旧客户端。清除凭据走 `ClearSavedPassword`，不要用空密码表示删除。

保存的账号、当前编辑的账号和活动会话账号可能不同。`SwitchAccount` 只改变编辑上下文。归属判断优先使用活动账号，离线时使用编辑账号。`profile_owner` 控制余额与登记 MAC 的展示和提醒。旧资料缺少归属时需重新同步。同账号单独更新 MAC 保留原余额的同步时间。

`PreviewSelfService` 在解析前登记唯一任务，记录编辑账号、会话代次和网卡标识。进程内 GUI 可先 `begin_import`，待浏览器、文件或剪贴板返回后调用 `preview_import`。确认时重新核对任务与目标，将勾选的资料绑定到明确的账号。网络参数最多填入编辑器，应用需要单独确认。取消、退出或账号与会话变化会使旧结果失效。`ImportSelfService` 保留兼容的一步式路径，无法确认归属的余额和 MAC 不会写入。

### 网络、安全与更新

- 网络编辑器保存原网卡和 DNS。GUI 在提交前通过 `preview_network` 获取变更摘要。`ApplyNetwork` 和 `SetDisableIpv6` 经平台授权修改系统。`RestoreNetwork` 可恢复先前配置、自动获取 IP 和 DNS，或恢复 IPv6。`recovery_pending` 提醒前端提供恢复入口。网络写入后重新读取网卡并使旧检测失效。
- Windows 用 DPAPI 保护偏好。macOS 用 Keychain、Linux 用 Secret Service 存储密码。首次改写旧版偏好时保留 `preferences.v1.bak`。`drcom.ini` 中填写的密码是明文。CLI 可使用 `DRCOM_PASSWORD`，避免密码出现在命令行。
- `FormSeed` 含凭据，仅进程内可用，未实现 `Serialize`。快照没有密码字段，但可能包含账号、未遮挡的导入预览、网卡和地址。IPC 的 `login`、`save_account`、`save_settings` 请求携带明文密码。优先选择 stdio。回环 TCP 无鉴权和 TLS，避免转发端口或记录完整报文。
- `DiagnosticsText` 返回脱敏报告。桌面用户确认后可用 `diagnostics_text(true)` 导出含地址和诊断记录的完整报告。两种报告都不应拼入表单凭据。
- GUI 更新控制器通过 `set_update_view` 发布检查、下载和校验状态。独立 daemon 的快照包含默认 `update` 字段，IPC v1 没有更新操作命令。更新交互和安装过程由 GUI 或 CLI 管理。

## 构建与验证

根 `Cargo.toml` 的 `[workspace.package]` 提供版本与 edition，`crates/*` 自动加入工作区。目标平台与原生依赖见[平台说明](platforms.md)。已有完整本地缓存时可追加 `--offline`。

```bash
cargo build --release --workspace --locked
cargo build --locked -p drcom-gui
cargo build --locked -p drcom-cli
cargo test --locked -p drcom-service
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all -- --check
```

发布构建在 `target/release/` 生成 `drcom-campus`、`drcom-cli` 和 `drcom-daemon`。Windows 文件名带 `.exe`。在 Windows 上构建发布版本后，可用 Inno Setup 6 编译 `setup.iss`。脚本默认从 GUI 资源读取版本，输出 `dist/drcom-campus-windows-x86_64-v<版本>-setup.exe`。打包流程可通过宏覆盖版本和目录。

## 旧模块 → 新位置

| 旧位置（单 crate） | 新位置 | 说明 |
| --- | --- | --- |
| `src/protocol.rs`、`auth.rs`、`md5.rs`、`login_response.rs`、`reference_login.rs`、`reference_vectors.rs`、`retry.rs`、`transport.rs` | `crates/drcom-core/src/` | 协议层与参考实现 |
| `src/session.rs`、`keepalive.rs` | `crates/drcom-core/src/` | 会话状态机与保活 |
| `src/adapter.rs`、`route.rs` | `crates/drcom-core/src/` | 网卡选择与认证路由 |
| `src/config.rs` | `crates/drcom-core/src/config.rs` | `drcom.ini` 解析与查找 |
| `src/preferences.rs` | `crates/drcom-core/src/preferences.rs` | 按平台保存凭据、偏好与开机自启 |
| `src/event_log.rs` | `crates/drcom-core/src/event_log.rs` | 有上限的内存诊断摘要，不落盘 |
| `src/page_status.rs` | `crates/drcom-core/src/page_status.rs` | 只读网页状态探测 |
| `src/diagnostics.rs` | `crates/drcom-core/src/connectivity.rs` + `crates/drcom-gui/src/platform.rs` | 校内 Ping / 公网 HTTPS 探针进 core；复制/导出/打开系统网络设置属于桌面集成，进 gui/platform；诊断报告文本的组装改由 service 的 `DiagnosticsText` 负责 |
| `src/static_ipv4.rs` | `crates/drcom-core/src/static_ipv4.rs` | 静态 IPv4 校验与平台应用，备份和恢复见 `network_recovery.rs` |
| `src/ui_backend.rs` 的状态机部分 | `crates/drcom-service/src/service.rs` | 会话/重连/自动登录/失败卡片/偏好等应用逻辑（去掉 Slint 粘合） |
| `src/ui_backend.rs` 的窗口与托盘粘合 | `crates/drcom-gui/src/ui_backend.rs` | 只做快照 → 控件、回调 → 命令的映射 |
| `src/ui_backend.rs` 对复制/导出/打开网络设置的调用 | `crates/drcom-gui/src/platform.rs` | 桌面集成属于前端，服务只负责生成报告文本 |
| `src/single_instance.rs` | `crates/drcom-gui/src/single_instance.rs` | 单实例保护 |
| `src/main.rs` | `crates/drcom-gui/src/main.rs` | 窗口、托盘、事件循环、按需建窗 |
| `src/bin/drcom-cli.rs` | `crates/drcom-cli/src/main.rs` | 命令行前端，直连 core |
| `src/lib.rs` | 拆分 | `drcom-core` 与 `drcom-service` 各自的 `lib.rs`；旧 crate 名 `drcom_campus` 不再存在 |
| `ui/app.slint` | `crates/drcom-gui/ui/app.slint` | Slint 界面描述 |
| `assets/` | `crates/drcom-gui/assets/` | 图标资源 |
| `examples/adapter_probe.rs` | `crates/drcom-core/examples/adapter_probe.rs` | 网卡探测示例 |
| `examples/{open_probe,tray_floor,ui_preview,window_floor}.rs` | `crates/drcom-gui/examples/` | 窗口/托盘/界面预览示例 |
| `reference/` | `crates/drcom-core/reference/` | 协议参考向量与 Python 校验脚本 |
| （新增） | `crates/drcom-ipc/`、`crates/drcom-daemon/` | 非 Rust 前端的接入路径 |

## 新增前端

进程内前端可直接依赖服务库，按实际仓库路径调整清单。

```toml
[dependencies]
drcom-service = { path = "../drcom-rs/crates/drcom-service" }
```

可运行的隔离示例和完整命令表见[前端指南](frontend-guide.md)。生产环境使用 `ServiceOptions::default()`，单元测试使用 `ServiceOptions::for_test()`。桌面与 daemon 分别支持 `DRCOM_GUI_ISOLATED=1`、`DRCOM_DAEMON_ISOLATED=1`。daemon 的 `--no-startup-probe --no-auto-login` 只关闭这两项启动行为，仍可读取真实配置。

其他语言可按 [JSON-lines 协议](ipc-protocol.md) 启动 daemon。先读 `ready` 与 `state`，再按请求编号处理响应，并独立分派带 `event` 标签的通知。daemon 负责驱动节拍。

## 版本与契约演进

应用版本 `1.6.0`、`drcom_service::API_VERSION = 1` 与 `drcom_ipc::PROTOCOL_VERSION = 1` 独立演进。新增字段时提供默认值，客户端忽略未识别的扩展。删除字段、改变已有命令含义或破坏信封格式时需要相应提升版本。Rust 前端升级时检查枚举的穷尽匹配。

契约修改应同步更新 `api.rs` 注释、架构、前端命令表、IPC 示例和覆盖新旧调用方式的测试。涉及发布或构建的改变还需更新 README。

## 刻意不做

- 不提供 HTTP / WebSocket 服务端或 REST API；跨进程接入只有 daemon + JSON-lines。
- 不提供 C ABI / FFI 绑定 crate；其他语言走 IPC。
- 窗口、托盘、剪贴板、文件对话框、主题渲染和快捷键归前端，主题偏好由服务持久化。
- 密码不得写进快照、通知、诊断报告或日志。

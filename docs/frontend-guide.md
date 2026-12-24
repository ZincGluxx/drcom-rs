# DrCom Campus Rust v1.6.0 前端接入指南

Rust 进程内前端直接链接 `drcom-service`。跨进程前端启动 `drcom-daemon`，使用 [JSON-lines 协议](ipc-protocol.md)。两种方式共享 [api.rs](../crates/drcom-service/src/api.rs) 的命令、快照和通知。分层见[后端架构](backend-architecture.md)。

桌面参考实现见 [Slint 主窗口](../crates/drcom-gui/ui/app.slint)、[事件绑定](../crates/drcom-gui/src/ui_backend.rs)和[操作回调](../crates/drcom-gui/src/ui_backend/actions.rs)。窗口使用 winit 与 Slint 软件渲染器。客户区默认 `400×500` 逻辑像素，最小 `360×410`，最大 `540×700`。超出可用高度的页面可纵向滚动。

## 桌面端交互

- **连接**页用遮挡后的账号展示已保存凭据，提供「切换账号」「重新输入密码」和「恢复原账号」。手动输入时，账号框回车聚焦密码框，密码框回车与「连接校园网」共用提交逻辑。「保存账号」单独写入凭据。在线时展示活动账号与时长，可以打开「校园网之窗」或断开连接。
- **网络诊断**页展示校内、外网 IPv4 和 IPv6 的结果、检测时间和网卡详情。「刷新」重新枚举网卡，网络检测需要另外触发。复制使用脱敏报告，导出完整报告前需要确认。自助平台、剪贴板和文件导入共用预览与确认流程。
- **设置**页自动保存登录、启动和网卡偏好。外观编辑器先预览，点击「应用配色」后保存，取消或 Esc 放弃本次更改。关闭到托盘与登录后隐藏是独立选项。清除密码需要再次确认。网络修改会显示授权及断网风险。更新区域支持手动检查、自动检查设置、镜像设置与查看进度。
- **外观与颜色**默认以应用图标蓝 `#2563EB` 为种子。浅色和深色有独立颜色角色。自定义种子色会保留在选色器中，按钮底色按明暗模式和文字可读性调整。壁纸可选推荐色块或点击预览图取色，读取失败时可以选择本地图片。已保存的壁纸配色保持为选中时的 RGB，系统更换壁纸后可手动重新读取。
- **减少动态效果**关闭弹簧过渡和波形循环，进度和操作状态仍以文字及静态图形呈现。[性能审计与复测方法](performance-md3e.md)记录了 13 个对照场景和 4 个专项。

## 生命周期

### 1. 构造

```rust
use drcom_service::{Service, ServiceOptions};

let service = Service::new(ServiceOptions::default());
```

`ServiceOptions` 控制启动副作用：

| 字段 | 含义 |
| --- | --- |
| `startup_probe` | 启动时是否对 Dr.COM 网页做一次只读探测 |
| `auto_login` | 是否按保存的偏好恢复自动登录 |
| `settings` | 覆盖自动发现的 `drcom.ini`；`None` 表示按正常顺序查找 |
| `isolated` | 隔离状态、凭据、网络操作和系统自启动，默认关闭 |

`ServiceOptions::for_test()` 同时启用隔离、使用内存配置并关闭启动探测和自动登录。桌面或 daemon 分别可设 `DRCOM_GUI_ISOLATED=1`、`DRCOM_DAEMON_ISOLATED=1`。仅指定 `--no-startup-probe --no-auto-login` 时，daemon 仍使用真实配置。

### 2. 订阅

```rust
use std::sync::Arc;
use drcom_service::Notification;

let (sender, receiver) = std::sync::mpsc::channel();
service.subscribe(Arc::new(move |note: Notification| {
    // 在后台线程上被同步调用，不要在这里做重活或直接碰 UI。
    let _ = sender.send(note);
}));
```

- `Sink` 的类型是 `Arc<dyn Fn(Notification) + Send + Sync>`，可以订阅多个（daemon 用这个
  向多个 IPC 客户端广播）。
- 回调在**导致变化的那条线程**上调用：会话线程、探针线程，或你调用 `tick()` 的线程。
  要更新界面时先切到自己的 UI 线程（GUI 用 `slint::invoke_from_event_loop`）。
- 回调里不要阻塞、不要等锁、不要递归调用 `execute`；需要异步处理就转进自己的队列。

### 3. 初始状态与表单种子

```rust
let seed = service.form_seed();   // 含保存的密码，只用于初始化表单
let snapshot = service.snapshot(); // 完整展示状态，可随时重复调用
```

- 初始表单用 `form_seed()`。`password` 为 `Some(密码)` 时可预填，`Some("")` 表示清除过，`None` 表示无可用密码。不要打印或序列化种子。
- `settings.username` 来自保存的账号或配置文件。编辑中的账号由前端保存。连接成功后用 `Service::active_username()` 展示实际会话账号。IPC 客户端无法通过快照直接读取当前会话账号。
- 窗口释放前保存内存草稿，重建时重读快照。仅将密码恢复到匹配的账号，编辑器草稿也要核对目标网卡和原始字段。普通状态推送应保留草稿及焦点。

### 4. 执行命令

```rust
let (outcome, feedback) = service.execute_with_feedback(Command::SaveAccount {
    username,
    password,
});
```

`execute` 仅返回 `CommandOutcome`。`execute_with_feedback` 另给出 `CommandFeedback`，用于区分设置已保存、密码已清除、导入了哪些字段以及操作失败等情况。进程内反馈不经 IPC 传输。桌面临时操作提示会在 6 秒后消失。

`DiagnosticsText` 返回 `CommandOutcome::Text`，其他命令返回 `CommandOutcome::Snapshot`。登录、探测、提权修改系统网络在后台完成。应从后续通知确认最终结果。网卡枚举、偏好写入和解析可能阻塞调用线程，桌面端应将耗时工作移到工作线程。

### 5. 主动驱动刷新

- 桌面端用 `slint::Timer` 每秒调用 `service.tick_gui(window_visible)`。隐藏后传 `false`，停止仅由时长引起的重绘。重建窗口时调用 `snapshot()` 即可取得当前时长。
- 无界面宿主每秒调用 `service.tick()`。通过 IPC 接入的客户端由 daemon 驱动，无需发送定时命令。
- 节拍还会处理系统网络事件、登录后隐藏、等待可用网卡的自动登录和余额提醒。GUI 节拍间隔超过 35 秒会触发网络变化处理。应用网络设置、会话变化或系统网络变化会使旧检测失效。检测超过 5 分钟会标记过期。需要最新测量时发 `Probe`。
- GUI 的更新控制器另用登录在线状态或仍在有效期内的外网成功结果安排自动检查。进入设置页会刷新可选网卡列表。

### 6. 退出

```rust
service.execute(Command::Shutdown);
// 然后只等 Notification::ExitReady；收到后结束事件循环 / 退出进程。
```

- 不要直接 `std::process::exit`：后端可能还需要发下线报文。
- 不要自己 kill 会话线程；线程由服务管理。
- GUI 关闭到托盘时保留服务。真正退出时取消更新任务，收到 `ExitReady` 后结束事件循环。用户已确认的安装在事件循环结束后启动。

## Snapshot 字段 → 界面控件

`Snapshot` 每次都包含完整的后端状态。渲染时可跳过未变化的控件属性，保留前端正在编辑的表单。

### 顶层

| 字段 | 含义 | 建议控件/用法 |
| --- | --- | --- |
| `api_version` | 序列化契约版本（当前 `1`） | 启动时校验；不匹配时提示前端/后端版本不一致 |
| `app_version` | 后端构建版本 | “关于”页或诊断信息 |
| `connection` | 连接状态 | 见下表 |
| `settings` | 账号与当前偏好 | 见下表 |
| `adapter` | 当前网卡与地址 | 见下表 |
| `balance` | 当前账号余额或服务器限制 | 显示 `display` 与 `note`，见下文 |
| `failure` | 失败卡片 | 见下表 |
| `probe` | 网络检测结果 | 见下表 |
| `network_editor` | 静态 IPv4 编辑器 | 见下表 |
| `campus_page` | 只读的 Dr.COM 网页状态 | 状态行文本，例如“网页状态未知…”；直接显示 |
| `tooltip` | 托盘/状态栏短句 | 托盘 tooltip 或状态栏；例如“已连接，正在保持在线” |
| `import_preview` | 可为空的预览任务 | 有效任务按 `task_id` 关联 |
| `recovery_pending` | 未完成的网络恢复记录 | 展示恢复入口 |
| `update` | 更新阶段、版本与校验进度 | 由 GUI 更新控制器发布 |

### `ConnectionView`

| 字段 | 含义 | 建议控件/用法 |
| --- | --- | --- |
| `phase` | 机器可读阶段：`Disconnected` / `Connecting` / `Connected` / `Reconnecting` / `Disconnecting` / `WaitingForNetwork` | 配色、图标、动画、本地化；不要拿中文文案做判断 |
| `state_text` | 状态主文案：`未连接` / `连接中` / `已连接` / `重连中` / `断开中` / `等待网络` | 状态区大号文字，直接显示 |
| `detail` | 一行补充说明 | 状态下方小字 |
| `online` | 是否已认证且保活中 | 在线指示点；决定是否显示失败卡片 |
| `session_active` | 会话存在**或正在建立** | 阻止重复提交。在线时可断开，连接过程中可取消，正在断开时禁用操作 |
| `online_seconds` | 在线秒数 | 用于时长统计 |
| `online_duration` | 已格式化时长（`0 秒` / `3 分 12 秒` / `1 时 02 分`） | 直接显示，不要自己格式化 |

### `SettingsView`

| 字段 | 含义 | 建议控件/用法 |
| --- | --- | --- |
| `username` | 已保存账号或配置文件中的账号 | 账号输入框的初始值；只在种子/首次渲染时使用 |
| `auto_login` | 自动登录 | 复选框 |
| `auto_reconnect` | 自动重连 | 复选框 |
| `minimize_to_tray` | 关闭到托盘 | 随 `SavePreferences` 自动保存 |
| `open_portal_on_login` | 登录后打开校园网之窗 | 启用前先检查 `portal_consent` |
| `disable_ipv6` | 禁用当前网卡的 IPv6 | 仅离线时切换，待操作结束后按快照同步开关 |
| `ipv6_busy` | IPv6 设置正在应用 | 暂停重复切换、登录和其他网络修改 |
| `start_with_windows` | 平台登录自启动，沿用旧字段名 | 复选框；`None` 时禁用或显示“未知” |
| `config_status` | 保存/读取反馈（`Some` 时） | 设置区状态行或 toast |
| `portal_consent` | 是否同意通过 HTTP 发送当前账号 | 打开公告前检查 |
| `hide_after_login` | 登录后隐藏窗口 | 旧偏好未单独保存时沿用 `minimize_to_tray` |
| `theme` | `auto` / `light` / `dark` | 跟随系统、浅色、深色 |
| `appearance` | `{source, rgb, reduced_motion}` | 配色来源、RGB 三通道、减少动态效果。旧快照默认使用图标蓝 |
| `adapter_id` | 固定的网卡标识，`None` 代表自动选择 | `adapter_choices()` 返回稳定 ID 和友好名称，保存 ID |

在保存结果返回时同步开关。不要将每秒推送的快照用于重置输入框。账号草稿与保存账号不符、凭据不可用时，快照里的 `auto_login` 为 `false`。

### `AdapterView`

| 字段 | 含义 | 建议控件/用法 |
| --- | --- | --- |
| `available` | 是否找到可用物理网卡 | 空状态提示；没有网卡时可提示插网线 |
| `name` | 网卡友好名，或后端给出的“未检测到物理网卡” | 网络概览第一行 |
| `ipv4` | 本机 IPv4 | 概览行 |
| `mac` | 大写冒号分隔 MAC，或 `--` | 概览行 |
| `mac_mismatch_warning` | 当前网卡与导入的登记 MAC 不匹配 | 非空时在连接和网络页提示 |
| `gateway` | 逗号分隔网关，或 `--` | 概览行 |
| `dns` | 逗号分隔 DNS，或 `--` | 概览行 |
| `ipv6` | 可路由 IPv6 摘要（隐藏链路本地地址） | 概览行；文本已由后端组织好 |

`--`、`未检测到物理网卡` 这类占位文案都是后端给出的，直接显示即可。

### `FailureView`

| 字段 | 含义 | 建议控件/用法 |
| --- | --- | --- |
| `message` | 失败原因（已知时附处理建议） | 失败卡片正文 |
| `time` | 本地时间 `YYYY-MM-DD HH:MM:SS` | 详情里的“发生时间” |
| `stage` | 失败阶段，例如 `认证`、`网络通信` | 详情里的“阶段” |
| `code` | 稳定错误码，例如 `DRCOM-21`、`NETWORK-TimedOut` | 详情里的“错误码” |
| `duration` | 本次尝试耗时 | 详情里的“本次耗时” |
| `retry` | 下一步动作（`不会自动重试` / `将在 N 秒后重试…`） | 详情里的“重试” |
| `arrears` | 服务器报告费用或服务限制 | 允许用户自行选择是否打开缴费页 |
| `source` | 用户输入、配置、网络或认证服务器等 | 失败详情 |

失败卡片可以跨托盘隐藏保留。切换到其他编辑账号后服务会清除原卡片，前端也要撤下旧提示。

### `ProbeView`

| 字段 | 含义 | 建议控件/用法 |
| --- | --- | --- |
| `busy` | 检测是否进行中 | 禁用检测按钮并显示进度 |
| `campus` | 校内 Ping 结果（`未检测` 表示还没测过） | 结果行 |
| `ipv4` | 公网 IPv4 HTTPS 结果 | 结果行 |
| `ipv6` | 公网 IPv6 HTTPS 结果 | 结果行 |
| `campus_state` / `ipv4_state` / `ipv6_state` | 0 未测、1 正常、2 警告、3 失败、4 禁用 | 图标和颜色 |
| `detail` / `checked_at` | 诊断摘要与可空的检测时间 | 显示检测时间和过期提示 |

### `NetworkEditorView`

| 字段 | 含义 | 建议控件/用法 |
| --- | --- | --- |
| `visible` | 是否显示编辑器 | 覆盖层/独立对话框的显示开关；关闭时发 `CloseNetworkEditor` |
| `adapter_name` | 正在编辑的网卡 | 标题或说明文字 |
| `ip` / `mask` / `gateway` / `dns` | 后端填充的当前值 | 四个输入框；打开后再由用户编辑，按 `ApplyNetwork` 回传 |
| `message` | 说明或校验/错误结果 | 编辑器内提示行 |
| `busy` | 是否正在应用网络配置 | 禁用“保存/返回”按钮，文案可换成“应用中…” |

编辑器是后端驱动状态：`visible` 由快照决定，前端不要自己维护“打开/关闭”布尔值。

## 命令清单

| 命令 | 什么时候发 | 说明 |
| --- | --- | --- |
| `Login { username, password, auto_reconnect }` | 用户点「连接校园网」或在密码框按回车 | 异步认证。密码来自表单或 `form_seed` |
| `Logout` | 用户点「断开连接」或取消连接 | 停止会话并下线，取消待执行的自动登录 |
| `RefreshAdapter` | 用户点「刷新」 | 重新枚举网卡并刷新 `AdapterView` |
| `Probe { kind }` | 用户发起网络检测 | `Campus` = 校内 Ping，`Internet` = 公网 IPv4+IPv6，`All` = 全部 |
| `OpenNetworkEditor` | 从网络页或设置页进入 IPv4 编辑器 | 后端用当前选中网卡填充编辑器并置 `visible = true` |
| `CloseNetworkEditor` | 编辑器点“返回”/关闭 | 只关界面，不应用任何修改 |
| `ApplyNetwork { ip, mask, gateway, dns }` | 核对并确认修改后 | DNS 留空或与原值相同时跳过 DNS 写入。结果见 `network_editor.message` 和 `busy` |
| `SaveAccount { username, password }` | 点「保存账号」 | 同一账号传空密码保留原凭据。换账号须重新输入密码，保存后默认关自动登录 |
| `SavePreferences { auto_login, auto_reconnect, autostart, minimize_to_tray, open_portal_on_login, disable_ipv6 }` | 普通开关变化 | 按整组保存，保留账号和密码。开启自动登录前先保存当前账号 |
| `SwitchAccount { username }` | 去除首尾空白后的账号改变 | 切换编辑账号，取消先前的导入和待执行自动登录，不保存凭据 |
| `ClearSavedPassword { username, auto_reconnect, minimize_to_tray, open_portal_on_login, disable_ipv6 }` | 用户确认清除密码 | 用保存的账号，成功后清空密码框并关闭自动登录，失败时保留草稿 |
| `SaveAppearance { theme, appearance, hide_after_login, adapter_id }` | 更改主题、登录后隐藏或网卡 | 传入 `Some(Appearance)` 应用配色，`None` 保留原颜色和动效。仅在空闲时更换网卡 |
| `SetPortalConsent { agreed }` | 用户作出隐私选择 | 记录许可。撤回时同时关闭自动打开公告 |
| `SetDisableIpv6 { enabled }` | 确认更改 IPv6 | 经过系统授权，成功后持久化，进度见 `settings.ipv6_busy` |
| `RestoreNetwork { mode }` | 确认恢复网络 | `RecoveryMode::Previous` 恢复之前的配置，`Automatic` 恢复自动获取 IP 和 DNS，`Ipv6` 恢复 IPv6 |
| `PreviewSelfService { raw_text, source }` | 已取得自助页面文本 | 解析并显示预览，暂不保存 |
| `ConfirmSelfServiceImport { task_id, bind_to_username, update_balance, update_registered_mac, fill_network }` | 用户确认预览 | 核对任务、资料归属和选中字段后提交 |
| `CancelSelfServiceImport { task_id }` | 取消读取或关闭预览 | 丢弃对应任务 |
| `DiagnosticsText` | 复制诊断 | 返回脱敏文本，桌面完整导出由用户确认后调用 `diagnostics_text(true)` |
| `Shutdown` | 退出程序 | 停止会话并等待 `ExitReady` |

### 兼容入口

| 命令 | v1.6.0 行为 |
| --- | --- |
| `SaveSettings { username, password, auto_login, auto_reconnect, autostart, minimize_to_tray, open_portal_on_login, disable_ipv6 }` | 旧版合并保存，账号和普通偏好一起提交 |
| `ImportSelfService { raw_text, open_editor }` | 旧版一步式导入，识别账号后直接绑定。无账号时仅可填网络参数，单独的无归属余额或 MAC 需要改走预览 |
| `SetMinimizeToTray { enabled }` | 即时修改运行中的关闭行为，关闭该选项还会取消已排定的隐藏 |
| `SetOpenPortalOnLogin { enabled }` | 即时切换运行中的打开请求，发出公告通知仍要检查隐私许可 |

后两个开关只在当前进程生效，持久化用 `SavePreferences`。保存偏好、合并保存和清除密码中的 `disable_ipv6` 仅保留接口兼容性，实际系统修改要单独发送 `SetDisableIpv6`。

### 账号切换与导入预览

1. 手动编辑账号时，若去除首尾空白后账号变了，先清空旧密码草稿、关闭草稿中的自动登录并取消读取，再发 `SwitchAccount`。「恢复原账号」按保存的账号重新切换并读取 `form_seed()`。
2. 桌面端先 `begin_import(source)` 取得 `task_id`，再异步读取自助平台、剪贴板或文件。完成后调用 `preview_import(task_id, raw_text)`。已拿到文本的客户端可直接发 `PreviewSelfService`。同时只允许一个任务。
3. `import_preview` 为空时无任务，`busy` 时可取消，`visible` 时可预览。展示时遮挡账号、MAC 与地址，保留原始值供确认。若 `account_confirmation_required` 为真，明确提示账号差异或资料缺少账号。
4. 确认余额或登记 MAC 时，`bind_to_username` 必须匹配识别出的账号。未识别账号时只能绑定当前编辑账号。只填网络参数时可传空字符串，并将两项资料开关设为 `false`。离线填入后仍要单独确认 `ApplyNetwork`。在线时不填网络参数。
5. 确认和取消都传当前 `task_id`。账号、会话或目标网卡变化后重新导入。窗口隐藏再重建时，只恢复与当前任务匹配的勾选项。收到 `FillUsername` 按下表处理，导入不会自动保存新账号的登录密码。

余额由服务按资料归属选择，优先对应活动会话，离线时对应当前编辑账号。`balance.status` 依次为 0 未同步、1 正余额、2 零余额、3 估算为负、4 服务器报告费用或服务限制。`source` 可为 `portal`、`estimate`、`server` 或空。`account_bound` 表示有归属匹配的余额记录。展示 `display` 和 `note`，不要把估算当成服务器认证结果。

### 隐私、网络确认与更新

- 校园网之窗使用 HTTP，链接中带有当前登录账号。无许可时先说明风险。用户同意后记录 `SetPortalConsent`，需要自动打开时再保存 `open_portal_on_login`。手动打开前应重新读取 `active_portal_url()`。
- 桌面先在工作线程调用 `preview_network(ip, mask, gateway, dns)`，返回时比对网卡和草稿，匹配后再显示变更摘要。若 `recovery_pending` 为真，提示用户确认是否恢复。修改或恢复时说明提权与短暂断网风险。
- GUI 通过 [updater.rs](../crates/drcom-gui/src/updater.rs) 驱动检查、下载、校验和安装。`update.phase` 包括 `idle`、`checking`、`available`、`downloading`、`verified`、`error`。检查或下载可取消。仅在校验通过且用户确认后启动安装。独立 daemon 没有更新命令。

## 通知语义

| 通知 | 何时到 | 前端做什么 |
| --- | --- | --- |
| `State { snapshot }` | 状态变化或时长刷新时 | 更新后端状态，保留前端草稿和焦点 |
| `HideToTray { note }` | 登录后隐藏计时到期 | 隐藏/释放窗口，把 `note` 用作托盘提示；窗口生命周期归前端 |
| `OpenUrl { url }` | 登录后需要打开公告 | 由前端在工作线程打开。在线手动打开通过 `active_portal_url()` 获取当前会话网址 |
| `ArrearsAlert { message, pay_url }` | 余额提醒或服务器费用限制 | 显示原因，用户选择缴费后再打开链接 |
| `FillUsername { username }` | 从自助服务导入账号 | 同账号保留密码草稿。跨账号清空密码及自动登录，窗口不在时同步处理内存草稿 |
| `ExitReady` | 服务允许退出 | 结束事件循环或退出进程 |

- 通知在触发变化的线程上同步送达；多个线程可能并发调用 sink。前端必须自己切线程。
- 快照完整、跨线程顺序不保证；怀疑消息过期时可以用
  `snapshot()` 重新对齐。
- 通知没有“重放”：前端启动晚于某次变化时，直接取当前快照即可。
- 后端不会碰窗口：`HideToTray` 只是建议，隐藏、释放、重建窗口都是前端的事。

## 哪些状态属于前端

| 状态 | 归属 |
| --- | --- |
| 连接/会话、网卡选择、已保存设置、失败卡片、检测结果、编辑器可见性与值、网页状态、tooltip | **后端**（快照） |
| 正在输入的用户名/密码、自动登录/自动重连复选框、关闭到托盘复选框 | **前端**（初始化用 `form_seed`，之后不要被状态推送覆盖） |
| 静态 IPv4 编辑器里正在改的文本 | **前端**（打开时用快照填充，`ApplyNetwork` 时回传） |
| 窗口显示/隐藏、托盘、单实例、窗口重建 | **前端** |
| 剪贴板、导出文件、打开资源管理器/系统网络设置、文件对话框 | **前端** |
| 主题渲染、布局、字体、快捷键、失败详情是否展开 | **前端** |
| 1 秒 tick 定时器、事件循环、线程间调度 | **前端** |

## 状态和错误处理

- 使用 `connection.phase` 判断阶段，`state_text` 和 `detail` 展示说明。`connection.session_active` 在等待网络、连接、重连、在线和断开中均为真。连接过程中允许取消，断开中避免重复操作。
- `settings.config_status`、`network_editor.message`、`failure` 与 `import_preview.message` 提供不同操作的反馈。前端另行处理剪贴板、文件和系统浏览器错误。
- `network_editor.busy` 或 `settings.ipv6_busy` 为真时暂停登录及其他网络修改。`probe.busy` 时避免重复检测。导入仅替换用户选择并解析出的字段。

## 最小 Rust 示例

在仓库旁创建 Rust 项目，使用下列清单和 `src/main.rs`。示例在内存中解析虚构资料，读取后取消预览，再主动退出。运行时无需校园网或真实凭据。生产前端还需按上文驱动定时任务和用户操作。

```toml
[package]
name = "my-drcom-frontend"
version = "0.1.0"
edition = "2024"

[dependencies]
drcom-service = { path = "../drcom-rs/crates/drcom-service" }
```

```rust
use std::sync::{Arc, mpsc};
use std::time::Duration;
use drcom_service::{Command, Notification, Service, ServiceOptions};

fn main() {
    let service = Service::new(ServiceOptions::for_test());
    let (tx, rx) = mpsc::channel();
    service.subscribe(Arc::new(move |event| {
        let _ = tx.send(event);
    }));
    println!("{}", service.snapshot().connection.state_text);
    service.execute(Command::PreviewSelfService {
        raw_text: "账户余额 40".into(),
        source: "example".into(),
    });
    let preview = service.snapshot().import_preview.expect("preview");
    assert!(preview.visible && preview.account_confirmation_required);
    service.execute(Command::CancelSelfServiceImport { task_id: preview.task_id });
    assert!(service.snapshot().import_preview.is_none());
    service.execute(Command::Shutdown);
    loop {
        match rx.recv_timeout(Duration::from_secs(2)).expect("notification") {
            Notification::State { snapshot } => println!("{}", snapshot.connection.state_text),
            Notification::ExitReady => break,
            _ => {}
        }
    }
}
```

## 新前端检查清单

- [ ] 进程内先订阅后读快照，接收器不阻塞、不直接改 UI，宿主持续驱动节拍。
- [ ] IPC 读取 `ready` 和初始 `state`，检查协议与 API 版本，按 `id` 匹配响应。示例见 [IPC 协议](ipc-protocol.md)。
- [ ] 区分编辑账号、保存账号与会话账号。验证同账号保留、跨账号清空和托盘还原。
- [ ] 验证预览取消、过期结果、无归属资料、只填网络、离线应用和在线限制。
- [ ] 分别保存普通偏好与凭据。密码清除、HTTP 传送账号、完整诊断导出和系统网络写入均先确认。
- [ ] 检测结果过期后提供重新检测操作。登录和网络写入互斥，忙碌状态禁止重复提交。
- [ ] 退出时发 `Shutdown` 并等待 `ExitReady`。不记录密码、原始导入页面或完整 IPC 报文。

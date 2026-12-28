# Windows / macOS / Linux 支持说明

## 分支与接入来源

- Windows、macOS 和 Linux 共用 `main` 分支的工作区，构建时通过 `--platform` 选择目标。早期 Linux 移植基于提交 `9735565e89c460b5bbf6e62041eb7095200e0ab2`，历史版本可通过标签 `v1.2.7` 查看。
- 复用其 sysfs + `ip -j` 网卡枚举、路由 JSON 解析、nmcli 静态设置、Unix 单实例唤醒、GNOME/KDE 配色探测、无托盘时最小化、`--silent` 与一行安装布局；适配到 `drcom-core` / `drcom-service` / `drcom-gui`。
- 安全差异：旧 Linux 的 0600 明文密码改为系统 Secret Service；网卡绑定权限失败不再静默降级为仅源地址绑定；已存在路由不作为本客户端新建路由清理。

## 平台能力

| 能力 | Windows | macOS | Linux |
| --- | --- | --- | --- |
| GUI / CLI / daemon | x64 | Apple Silicon / Intel | x64 / ARM64 |
| 物理网卡 | IP Helper / GUID | hardware ports + getifaddrs / BSD 名 | iproute2 + sysfs 设备 / 接口名 |
| 认证出口绑定 | IP_UNICAST_IF | IP_BOUND_IF | SO_BINDTODEVICE |
| 凭据 | DPAPI | 登录 Keychain | Secret Service |
| 下次登录自启 | HKCU Run | 用户 LaunchAgent | XDG autostart |
| 应用内 IPv4 / DNS | netsh + UAC | networksetup + 系统管理员授权 | NetworkManager / polkit |
| IPv6 切换 | 网卡绑定 | 当前网卡对应服务：关闭 / 自动 | 当前网卡对应连接：关闭 / 自动 |
| 关闭到后台 | 有托盘时释放窗口 | 有菜单栏图标时释放窗口，可从菜单栏或 Dock 恢复 | 有托盘宿主或 Wayland 时隐藏并释放窗口；X11 无托盘时最小化 |
| 正常退出 | 托盘或设置（无托盘时） | 菜单栏图标或设置 | 托盘或设置（后台模式） |
| 剪贴板 | Win32 | pbcopy | wl-copy / xclip / xsel |

协议帧沿用已验证的校园部署，不因操作系统变更擅改协议字段。新的 macOS/Linux 环境仍需在具有合法账号的校园网内验证认证、长时保活、断网恢复和睡眠唤醒。

## 自助平台与校园网之窗

五种桌面构建共用以下流程。安装包不附带浏览器。独立 CLI 和 daemon 不显示窗口，IPC 前端可提交 `ImportSelfService` 或处理 `OpenUrl` 通知。

| 桌面系统 | 自动导入所查找的浏览器 | 剪贴板和文件导入 | 公告的默认浏览器回退 |
| --- | --- | --- | --- |
| Windows x64 | 两个 Program Files 目录和用户 LocalAppData 下的 Edge、Chrome、Chromium | 系统剪贴板、Windows PowerShell 与 WinForms | 系统 URL 关联 |
| macOS Intel / Apple Silicon | `/Applications` 和 `~/Applications` 中的 Microsoft Edge、Google Chrome、Chromium | `pbpaste`、`osascript` | `/usr/bin/open` |
| Linux x64 / ARM64 | 在应用的 `PATH` 中查找 `microsoft-edge`、`google-chrome`（含两者的 `-stable` 名称）、`chromium`、`chromium-browser` | Wayland 使用 `wl-paste`，X11 使用 `xclip` 或 `xsel`。文件选择需要 `zenity` 或 `kdialog` | `xdg-utils` 提供的 `xdg-open` |

- 在「网络诊断」选择「从自助平台导入」，在独立浏览器窗口中手动完成登录并点击「信息」。客户端通过本机回环端口读取页面，使用单独的临时浏览器目录。浏览器需允许调试并能访问该目录。沙箱隔离、管理策略或只有 Safari、Firefox 时，请直接选择「剪贴板导入」或「文件导入」。这些入口不依赖 IPv4 编辑器。没有合适的网卡或系统工具时，导入参数可预览，无法直接应用。
- 「登录后打开校园网之窗」默认关闭。首次打开须同意通过 HTTP 发送当前登录账号。偏好自动保存，同一会话只自动打开一次。在线时也能从「连接」页手动打开 `http://login.jlu.edu.cn/notice.php?id=<账号>`。
- 公告优先请求 680×480 独立窗口，只有 Windows 主动计算居中位置。启动失败时依次尝试其他候选和系统默认浏览器。浏览器接受启动请求后，能否加载页面还取决于校园网连接和浏览器的 HTTP 策略。

## 网络设置与账号保存

修改前请核对网卡、网络服务和参数差异。写入后客户端会读取并验证实际值。异常中断后请按 [网络恢复说明](network-recovery.md) 还原原配置。账户切换和导入前，请查看 [隐私与诊断](privacy.md)。

- 正在应用 IPv4 或 IPv6 配置时，手动连接会提示稍后重试，等待中的自动登录仍受原超时限制。打开 IPv4 编辑器会取消待执行的自动登录。
- 三个平台都只在 DNS 填入不同地址时写入新的 DNS 列表。留空或保留原值会跳过写入。从 DHCP 改为静态地址后，系统可能不再提供原来的自动 DNS。需要固定地址或配置多个解析器时，请在系统网络设置中确认。
- 余额提醒、自助服务导入和 IPv6 设置只更新相应字段。若启动时无法读取凭据，请解锁密钥环后重启，或重新输入密码保存。明确选择“清除密码”才会在读取失败后尝试删除原凭据。

## Windows

使用安装 EXE 或解压 portable ZIP；三个程序分别是 GUI、CLI 和 IPC 后端，不默认安装系统服务。保持现有 DPAPI 文件、单实例与托盘行为。安装/卸载不会删除用户账号配置。

## macOS

1. 按 CPU 下载 `macos-aarch64`（M 系列）或 `macos-x86_64`（Intel）的 DMG。
2. 将 `DrCom Campus.app` 拖入 Applications，再启动和保存自启，避免 LaunchAgent 指向磁盘映像或临时目录。
3. 本地构建默认采用 ad-hoc 签名。受保护的原生构建可另行配置 Developer ID 和 Apple 公证。请核验下载来源和签名状态，再按系统提示打开。
4. 密码存于登录钥匙串，非敏感选项位于 `~/Library/Application Support/DrComCampusRust/preferences.dat`。钥匙串锁定/授权被拒会明确报错；仍可手动输入密码登录。
5. 自启条目位于 `~/Library/LaunchAgents/io.github.drcom-campus-rust.plist`，只影响下一次登录，不立即拉起第二个进程。

CLI 示例：

```sh
'/Applications/DrCom Campus.app/Contents/MacOS/drcom-cli' --help
'/Applications/DrCom Campus.app/Contents/MacOS/drcom-daemon' --help
```

「网络诊断 → 编辑 IPv4」使用与 Windows 相同的 IPv4 / 掩码 / 网关 / DNS 表单。macOS 根据 BSD 接口名查找启用的系统网络服务，名称不唯一或授权期间映射变化时拒绝继续。系统原生授权弹窗保留；IPv4 和 DNS 是两项系统操作，若只有地址生效，界面会明确提示部分应用，不会声称回滚成功。修改前会读取原模式。无法完整记录手动 IPv6 参数时会停止操作。

启用“关闭窗口后在后台运行”后，点红色关闭按钮会释放主窗口并保留会话。使用菜单栏的“显示主窗口”、点击 Dock 图标或从 Finder 再次打开应用即可恢复。静默启动时也可用这些方式打开窗口。如果菜单栏图标不可用，应用会保留最小化窗口。关闭该设置后，点红色关闭按钮会请求下线并退出。也可随时从菜单栏选择“退出程序”。

菜单栏只显示单色图标，悬停可查看状态。在 macOS 上构建时，客户端通过 AppKit 将现有按钮图像设为 `NSImage` 模板。系统会按各显示器的菜单栏背景分别着色，独立于应用内主题。如果启动时未找到对应按钮，客户端会退回 Slint 的明暗图标切换，此时两块屏幕共用同一颜色。

## Linux

### 依赖和安装

Linux 桌面端支持 glibc x86_64 和 aarch64。可选 DEB、RPM 或便携 `drcom-campus-linux-<ARCH>-v<VERSION>.tar.gz`，包含 GUI、CLI、daemon 和许可声明。独立 CLI 另有压缩包。

- 必需枚举工具：iproute2（`ip`）、sysfs；物理接口需要 backing device，不把 VPN / loopback / bridge 冒充校园物理网卡。
- GUI：GTK3、Ayatana AppIndicator、X11/Wayland、xkbcommon、D-Bus、libxdo、字体。推荐安装 `fonts-noto-cjk` 以显示中文。
- 保存密码：有登录会话 D-Bus 和已解锁的 Secret Service（如 GNOME Keyring；KWallet 需兼容 Secret Service）。不可用时保存明确失败，不写明文。
- 诊断：curl、ping；网络编辑：nmcli + 可用的 NetworkManager/polkit 与 `pkexec`；剪贴板：Wayland `wl-clipboard`，X11 `xclip` / `xsel`；文件导入对话框：`zenity` 或 `kdialog`。
- Linux 标题栏由应用绘制，可拖动页眉、从边缘缩放、最小化或关闭窗口。
- 检测到已注册的托盘宿主或处于 Wayland 会话时，关闭到后台、登录后自动隐藏与静默启动会隐藏并释放窗口（避免 niri、Hyprland 等合成器忽略最小化请求），可通过托盘图标或再次启动程序（单实例）唤回；仅在 X11 无托盘宿主时保留任务栏最小化窗口。GNOME 可安装 AppIndicator 扩展以显示状态图标；无托盘环境可通过设置中的“退出程序”安全下线。

解压后安装：

```sh
cd drcom-campus-linux-x86_64-v<VERSION>
bash install.sh
```

解压包中的 `install.sh` 安装到当前用户目录。默认不新增自启或系统服务，可选 `--autostart` 或 `--uninstall`，卸载保留账号数据。仓库根目录另有联网下载脚本，先检查脚本来源。它默认访问 GitHub，可用 `--mirror` 添加 HTTPS 回退源。默认根据 GitHub 的 latest 重定向选择版本，也可用 `--version` 指定。摘要文件始终从官方发布页获取，只有压缩包允许镜像回退。

### 网卡绑定权限

新版本不会吞掉 SO_BINDTODEVICE 的 EPERM/EACCES；否则 Linux 弱主机路由可能让凭据从另一接口出去。某些内核/安全策略允许普通用户首次绑定，某些需要 `CAP_NET_RAW`。如果收到明确的绑定权限错误，请由管理员按本机策略，仅对**可信并已验证**的需要联网程序赋予能力，不要 sudo 启动整个桌面 GUI：

```sh
# 按实际安装位置选择需要授权的二进制；不能照抄给不可信文件
sudo setcap cap_net_raw=ep /absolute/path/to/drcom-campus
# 若使用 CLI / daemon，分别授予对应程序；更新二进制后能力可能需重新授予
getcap /absolute/path/to/drcom-campus
# 撤销：sudo setcap -r /absolute/path/to/drcom-campus
```

设置文件能力还可能被挂载选项、容器或桌面安全策略禁止；此时应让管理员调整策略，而不是禁用出口校验。可选的主机路由管理另外需要路由修改权限，默认关闭，不自动提权。

### 旧 Linux 偏好迁移

旧分支可能在 `$XDG_DATA_HOME/drcom-campus/preferences.dat`（默认 `~/.local/share/drcom-campus/preferences.dat`）保存明文密码。
新实现可读取用户名/非敏感选项，但**不会自动使用或导入旧明文密码**，会提示重新输入并安全保存；新位置是 `$XDG_CONFIG_HOME/DrComCampusRust`（默认 `~/.config/DrComCampusRust`）。旧文件不会擅自删除，请在确认新设置已安全保存后自行移除旧明文文件。旧 `~/.config/drcom-campus/drcom.ini` 仍被搜索。

密钥环依赖升级后，客户端继续按旧版创建的 `target=default`、服务名及账号标识查找凭据，不跨目标盲目匹配。极早期没有 `target` 属性的旧密钥环条目不会自动读取；若提示已保存密码不存在，请重新输入并安全保存。旧条目不会自动删除，可在核实新凭据可用后通过系统密钥环管理器自行处理。

## 配置、状态与诊断

配置查找保持“可执行文件旁 → 工作目录 → 平台用户目录”。INI 由用户自己管理，若在其中填写密码仍是用户主动创建的明文配置，推荐留空。密钥环失败只恢复非敏感选项并关闭自动登录，不把失败当作成功。

IPC v1 的 `start_with_windows` 字段为了现有前端兼容保留原名字，语义现为当前平台的登录自启状态，不是宣称 macOS/Linux 使用 Windows 注册表。

## Actions 与发布验收

完整原生工具和命令见 [packaging/BUILDING.md](../packaging/BUILDING.md)。

- 非主分支推送运行轻量检查。主分支、PR、手动任务和版本标签执行五目标原生验证，手动任务只生成可下载产物。
- 校内实机验收应覆盖登录和下线、断网重连、无托盘恢复、系统凭据锁定、自启、权限拒绝及网络恢复。当前结果见 [跨平台记录](cross-platform-validation.md)。
- 正式发布需要匹配版本的标签和明确授权。校验 17 个主资产、17 个单独摘要和 `SHA256SUMS`，共 35 个文件。切勿覆盖旧版本。

Windows 上的跨目标静态检查不能代替原生链接、打包、安装和使用验证。

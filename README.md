# DrCom 校园网助手（Rust 版）

[![Release](https://img.shields.io/github/v/release/ZincGluxx/drcom-rs?style=flat-square&color=blue)](https://github.com/ZincGluxx/drcom-rs/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-1.98%20%7C%20edition%202024-DEA584?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![Slint](https://img.shields.io/badge/UI-Slint-23B0BD?style=flat-square)](https://slint.dev/)
[![Platforms](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-0078D6?style=flat-square)](docs/platforms.md)
[![License](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue?style=flat-square)](LICENSE)

DrCom 校园网助手是面向吉林大学（JLU）的 **Dr.COM 认证客户端**，支持 Windows、macOS 和 Linux。接入校园网后，用校园网账号登录即可保持在线。遇到断网时，可以分别检查校内网络、IPv4 和 IPv6 的连通性。

桌面端使用 Rust 和 Slint 开发，采用 **Material 3 Expressive（MD3E）** 界面。底部导航可在「连接」「网络诊断」「设置」之间切换。无桌面环境可使用 [命令行工具](#命令行-drcom-cli) 或无界面 IPC 后端。

| 连接 · 在线时长与预计余额 | 网络诊断 · 分项检测结果 | 设置 · 外观与启动偏好 |
| :---: | :---: | :---: |
| <picture><source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/connected-dark.png"><img src="docs/screenshots/connected-light.png" alt="已连接，显示在线时长、UDP 保活、预计余额和当前网卡"></picture> | ![深色网络诊断页，显示校园网可达、IPv4 需认证和 IPv6 不可达](docs/screenshots/network-tab-dark.png) | ![设置页顶部的外观与颜色入口，以及自动登录、自动重连和托盘开关](docs/screenshots/settings-tab-light.png) |

截图由 [Slint 预览程序](crates/drcom-gui/examples/ui_preview.rs) 使用示例数据生成。查看[首次登录界面](docs/screenshot.png)或[界面性能测试](docs/performance-md3e.md)。

<details>
<summary><strong>外观与颜色</strong> · 查看图标蓝、壁纸取色和自定义深色主题</summary>

打开「设置 → 外观与颜色」，可跟随系统或选择浅色、深色。选好颜色后，先在页面底部预览，再点「应用配色」。如果希望简化切页和连接动画，请开启「减少动态效果」。

| 主题色 · 默认图标蓝 | 壁纸颜色 · 从图片取色 | 自定义 · HEX 或 RGB |
| :---: | :---: | :---: |
| ![图标蓝和其余五种主题色](docs/screenshots/appearance-light.png) | ![从示例壁纸提取六种候选色，预览暖橙色](docs/screenshots/wallpaper-light.png) | ![深色模式下输入自定义青绿色，预览连接按钮](docs/screenshots/custom-dark.png) |

</details>

## v1.7.0 稳定版

[下载安装包](https://github.com/ZincGluxx/drcom-rs/releases/tag/v1.7.0) · [更新日志](CHANGELOG.md) · [版本说明](docs/release-v1.7.0.md) · [更新与校验](docs/update-system.md) · [网络恢复](docs/network-recovery.md) · [隐私与诊断](docs/privacy.md)

**2026 年 12 月 24 日重新发布**　本次构建替换 12 月 22 日的 v1.7.0。已安装旧版 v1.7.0 的用户不会收到同版本升级提示，请退出客户端，重新下载对应平台的安装包并手动安装。文件名沿用原版本，请使用本次发布的 SHA256SUMS 校验。

**从 v1.5.1 或更早版本升级**，请先正常退出旧客户端，再按下表手动安装一次。自 v1.6.0 起，可在「设置」中检查 GitHub 最新稳定版。下载和安装分别确认，选择「稍后安装」可保持当前连接。

- **账号与导入**　普通设置自动保存。切换账号时清空表单中的旧密码，点击「保存账号」才会替换已保存的凭据。导入资料时可逐项核对余额、登记 MAC 和网络参数。
- **网络恢复**　修改前显示目标网卡并备份原配置。确认期间切换网卡或连接配置时会停止写入。需要时可恢复原配置、自动获取 IP 和 DNS，或恢复 IPv6。
- **检查更新**　版本和校验信息直接来自 GitHub。检查和下载遇到临时网络故障时会有限次重试。可选的 HTTPS 镜像只用于下载安装包。命令行可运行 `drcom-cli update check --json` 或 `drcom-cli update download`。

## ✨ 核心特性

- **可调整大小的桌面端与动态配色**
  - 主窗口使用 Slint 软件渲染，默认客户区为 `400×500` 逻辑像素，最小 `360×410`，最大 `540×700`。内容较长时可纵向滚动。
  - 在「设置 → 外观与颜色」选择图标蓝 `#2563EB` 等预设，或从当前壁纸、本地图片取色，也可输入 HEX 或 RGB。预览满意后点「应用配色」。取色在本机完成，客户端不保存壁纸副本或路径。
  - 「连接 / 网络诊断 / 设置」支持跟随系统、浅色或深色主题，可通过 `DRCOM_THEME=light|dark` 覆盖。关闭到后台与登录后隐藏可分别设置。
  - 支持关闭到后台和单实例唤醒。无托盘时，Windows 和 Linux X11 保留任务栏入口，macOS 保留 Dock 窗口，Linux Wayland 隐藏窗口后可再次启动程序唤回。
  - 使用系统凭据存储（Windows DPAPI / macOS Keychain / Linux Secret Service）。
- **自助服务平台导入与余额 / MAC 核对**
  - 断开连接后，在「网络诊断」点「登录导入配置」。客户端会调用本机 Edge、Chrome 或 Chromium 打开独立窗口。手动登录并点击「信息」后，可导入账号、登记 MAC、IPv4 参数和余额。请核对参数后再应用网络设置。
  - 没有兼容浏览器或无法读取页面时，可用其他浏览器访问[自助平台](https://ip.jlu.edu.cn/pay/info.php)，复制信息页文字或保存网页，再在「网络诊断」选择「剪贴板导入」或「文件导入」。[各平台所需工具](docs/platforms.md#自助平台与校园网之窗)
  - 按每月 20 元（2 月、7 月寒暑假免扣费）本地估算校园网余额，在「连接 / 网络诊断」页展示状态徽标，并在余额归零（首次）或预计欠费（每次登录）时弹窗提醒前往缴费；当本机物理网卡 MAC 与登记 MAC 不一致时自动发出警告。
- **原生认证保活与欠费弹窗引导**
  - 逐字节对齐校园网实战协议，支持多认证服务器自动切换、逐网卡源 IP / 出接口绑定（`IP_UNICAST_IF` / `IP_BOUND_IF` / `SO_BINDTODEVICE`）、主机路由管理与长时自动重连保活。
  - 登录被拒绝且识别为欠费或停机时，自动弹出居中欠费提示窗并引导前往自助缴费平台 [`https://ip.jlu.edu.cn/pay/`](https://ip.jlu.edu.cn/pay/)。
- **可选的登录成功校园网公告弹窗**
  - 「登录后打开校园网之窗」默认关闭，公告网址使用 HTTP 并在查询参数中包含当前登录账号。手动或自动打开前须先同意。开启后每次登录成功打开一次，优先使用独立窗口。
- **命令行 `drcom-cli` 与无界面 IPC `drcom-daemon`**
  - `drcom-cli` 面向无桌面、SSH 与脚本场景；`drcom-daemon` 通过 JSON-lines（stdio / 回环 TCP）向其他进程或语言暴露与 GUI 相同的状态机服务；Rust 项目也可直接内嵌 `drcom-service`。

## 📦 全平台下载与发行格式

桌面包包含图形客户端、CLI 和 daemon。只需脚本或无界面服务时，选择独立命令行包。下载后可用同名 `.sha256` 或 [SHA256SUMS](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/SHA256SUMS) 核对文件。

| 平台 | 架构 | 桌面包 | 命令行包 |
| --- | --- | --- | --- |
| Windows | x64 | [安装版](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus-windows-x86_64-v1.7.0-setup.exe) · [便携 ZIP](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus-windows-x86_64-v1.7.0-portable.zip) | [ZIP](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-cli-windows-x86_64-v1.7.0.zip) |
| macOS | Apple Silicon | [DMG](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus-macos-aarch64-v1.7.0.dmg) · [APP.TAR.GZ](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus-macos-aarch64-v1.7.0.app.tar.gz) | [TAR.GZ](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-cli-macos-aarch64-v1.7.0.tar.gz) |
| macOS | Intel | [DMG](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus-macos-x86_64-v1.7.0.dmg) · [APP.TAR.GZ](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus-macos-x86_64-v1.7.0.app.tar.gz) | [TAR.GZ](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-cli-macos-x86_64-v1.7.0.tar.gz) |
| Linux | x64 | [DEB](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus_1.7.0_amd64.deb) · [RPM](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus-1.7.0-1.x86_64.rpm) · [TAR.GZ](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus-linux-x86_64-v1.7.0.tar.gz) | [TAR.GZ](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-cli-linux-x86_64-v1.7.0.tar.gz) |
| Linux | ARM64 | [DEB](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus_1.7.0_arm64.deb) · [RPM](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus-1.7.0-1.aarch64.rpm) · [TAR.GZ](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-campus-linux-aarch64-v1.7.0.tar.gz) | [TAR.GZ](https://github.com/ZincGluxx/drcom-rs/releases/download/v1.7.0/drcom-cli-linux-aarch64-v1.7.0.tar.gz) |

> - **macOS**：本地默认采用 ad-hoc 签名，公证状态以对应发布说明为准；首次打开若受 Gatekeeper 拦截，核验 SHA256 后在「系统设置 → 隐私与安全性」中允许即可。
> - **Linux**：`.tar.gz` 内附 `install.sh`（用户级安装，无需 root），或直接使用 `.deb` / `.rpm`；各平台能力差异与网卡权限说明见 [平台支持说明](docs/platforms.md)。

## 🚀 快速上手

### 图形界面 `drcom-campus`

启动 `drcom-campus`（Windows 为 `drcom-campus.exe`），在「连接」页输入校园网账号，按回车跳到密码框，输入密码后再按回车即可连接。也可使用输入框下方的「连接校园网」按钮。需要记住账号和密码时，点击「保存账号」。普通启动偏好会自动保存。

- **连接** · 在线时可查看当前会话和在线时长，点击「断开连接」下线。
- **网络诊断** · 点击「一键诊断」检查校园网、IPv4 和 IPv6。分享结果时可选择「复制脱敏报告」，需要保留全部信息时选择「导出完整报告」。
- **网络恢复** · 修改设置前核对网卡和差异。异常中断后可恢复修改前的配置。恢复期间可能短暂断网。
- **设置** · 调整自动登录、自动重连和开机启动后会自动保存。配色和动效偏好需在「外观与颜色」中点击「应用配色」。要删除已保存的密码，依次点「清除密码」「确认清除」，清除后保留账号并关闭自动登录。

#### 启动参数与配置文件

- 常用启动参数：`--tray` / `--silent` / `--background`（静默启动到托盘/后台），再次运行会唤醒已有实例。
- 可选配置文件 `drcom.ini`（模板见 [drcom.ini.example](drcom.ini.example)），按以下优先级查找首个存在的文件：
  1. 可执行文件所在目录
  2. 当前工作目录
  3. 平台用户配置目录（Windows `%LOCALAPPDATA%\DrComCampusRust`、macOS `~/Library/Application Support/DrComCampusRust`、Linux `$XDG_CONFIG_HOME/DrComCampusRust`）

### 命令行 `drcom-cli`

```bash
drcom-cli --user 20230001 --pass secret \
          [--server 10.100.61.3[,10.100.61.4]] [--local-ip 10.100.61.20] \
          [--mac aa:bb:cc:dd:ee:ff] [--duration 0] [--once] [--quiet]
```

- 可通过环境变量 `DRCOM_PASSWORD` 传递密码，避免明文留在命令行历史中。
- 默认 `--duration 0` 持续保活（按 Enter 或输入 `q` 退出并下线）；`--once` 认证一次后立即下线；`--auth-route` / `--auth-route-apply` 用于查看或应用认证服务器 `/32` 主机路由；`--verbose` 输出协议详情。
- 更新命令示例：`drcom-cli update check --json --no-mirror`，或使用 `drcom-cli update download --mirror https://mirror.example`。镜像只接受 HTTPS 根地址。

### 无界面后端 `drcom-daemon`

```bash
drcom-daemon --stdio --no-startup-probe --no-auto-login
drcom-daemon --listen 127.0.0.1:47800 --no-auto-login
```

通过标准输入输出或仅限回环地址的 TCP 提供 JSON-lines 接口，协议格式与示例见 [docs/ipc-protocol.md](docs/ipc-protocol.md)。

## 🛠 从源码构建

需要 **Rust 1.98+**（edition 2024）与 **Python 3.11+**（打包脚本仅依赖标准库）；Linux 需安装 GTK3 / AppIndicator / D-Bus / X11 & Wayland 开发包（完整清单见 [packaging/BUILDING.md](packaging/BUILDING.md)）。

```bash
# 使用 --platform 一键编译（默认发布模式；支持 windows-x64 / macos-arm64 / macos-x64 / linux-x64 / linux-arm64 / host）
python3 scripts/build.py --platform host

# 编译并直接打包当前平台发行产物（输出到 dist/）
python3 scripts/build.py --platform host --package

# 对全部五个目标执行离线/锁定跨端类型检查（不可替代原生链接与真机运行）
python3 scripts/build.py --platform all --check

# 或直接使用原生 Cargo 命令
cargo build --locked --release --workspace --bins

# 运行格式、Lint 与全量测试
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --all-targets

# 单独打包已编译产物（支持 --platform 或 --target）
python3 scripts/package.py package --platform windows-x64
```

`scripts/build.py` 在编译 `windows-x64` 时默认注入与 CI 一致的 `RUSTFLAGS="-C target-feature=+crt-static"`（可通过 `--no-crt-static` 关闭）；跨系统原生链接仍需对应平台的工具链与系统库（或由 [原生 CI](.github/workflows/native.yml) 分发构建）。

## 📂 项目结构

```text
drcom-rs/
├── Cargo.toml                 # Workspace 根清单与统一版本号
├── setup.iss                  # Windows Inno Setup 安装脚本
├── drcom.ini.example          # 可选 INI 配置模板
├── install.sh                 # Linux 在线安装入口
├── packaging/                 # 桌面入口、本地安装脚本与构建说明
├── scripts/                   # 全平台 --platform 编译（build.py）与打包校验（package.py）
├── docs/                      # 截图、平台差异、架构 / 前端 / IPC 文档
└── crates/
    ├── drcom-core/            # Dr.COM 协议、会话、网卡、配置、凭据与网络探针
    ├── drcom-service/         # 前端无关应用层（Command / Snapshot / Notification）
    ├── drcom-update/          # GitHub 版本检查、下载回退、缓存与平台安装交接
    ├── drcom-ipc/             # JSON-lines IPC 协议编解码
    ├── drcom-daemon/          # 无界面后端宿主进程
    ├── drcom-gui/             # Slint 桌面界面、系统托盘与浏览器引导
    └── drcom-cli/             # 命令行客户端
```

架构分层与前端接入说明见 [docs/backend-architecture.md](docs/backend-architecture.md) 与 [docs/frontend-guide.md](docs/frontend-guide.md)。

## 📄 许可与声明

- 本项目（及主仓库 [drcom-net-client](https://github.com/ZincGluxx/drcom-net-client)）采用 **[GNU Affero General Public License v3.0 or later (AGPL-3.0-or-later)](LICENSE)** 许可；完整归属与版权声明见 [NOTICE](NOTICE) 与 [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)。
- 认证协议以社区上游 [drcoms/jlu-drcom-client](https://github.com/drcoms/jlu-drcom-client) 为参考实现。
- 本项目仅限在**你本人拥有合法账号的校园网内**用于学习与日常联网接入，请遵守所在学校及网络运营方的相关规定。

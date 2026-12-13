# 跨平台验证记录

## v1.6.0 更新与审查复测 · 2026-12-12 至 2026-12-13

Windows 上使用隔离配置运行 `drcom-cli update check --json --no-mirror`。GitHub 返回 v1.5.1，本地 v1.6.0 返回无可用更新。将同一更新器代码复制到独立测试目录，仅将测试包版本设为 1.5.0，成功从 GitHub 获取 v1.5.1 Windows x64 安装版（7,395,428 字节）、便携版（7,779,959 字节）及 CLI 包（846,798 字节）。三份文件下载及落盘复查 SHA256 均通过。没有执行下载的程序。

Windows 与 WSL 各通过 24 项 Python 测试。发布流程验证 17 个主资产、17 个摘要和 `SHA256SUMS`。WSL 隔离 HTTPS 夹具覆盖官方摘要缺失和安装包镜像回退。

## v1.6.0 前期本地复核 · 2026-12-12

| 目标 | 已验证 | 待验证 |
| --- | --- | --- |
| Windows x64 | 工作区格式、严格 Clippy、332 项单元和集成测试、3 项文档测试、静态 CRT release 构建、隔离托盘采样 | 真实账号认证、UAC 写入与恢复、从旧版本升级 |
| Linux x86_64 和 aarch64 | 两架构工作区静态 Clippy，WSL 下隔离安装脚本和临时 HTTPS 测试 | 原生链接、桌面与系统凭据、NetworkManager、实际 DEB/RPM 安装、ARM64 执行 |
| macOS Intel 和 Apple Silicon | 两架构工作区静态 Clippy | 原生链接、DMG、授权、钥匙串、Dock、Cmd-Q、实际签名和公证 |

Windows 主机的四个跨目标工作区检查使用现有 NDK Clang 19 编译 ring。Linux 提供了临时 fontconfig 构建元数据。macOS 缺少 Apple SDK，通过临时 TargetConditionals.h 声明 macOS 和非 iPhone 两个宏。服务、IPC 和 daemon 另行通过无上述附加配置的四目标检查。这些结果只说明静态检查成功。临时配置未写入发布流程。

Windows 和 WSL 各通过 25 项 Python 测试。actionlint、三个脚本的 Bash 语法和 ShellCheck、desktop-file-validate 均通过。WSL x86_64 在临时 HOME 和本地 HTTPS 下测试安装、重复升级、保留自启与账号数据、卸载和篡改拒绝。安装夹具使用替代程序。Windows 主机没有运行 Linux 客户端。

隔离 daemon 接受了 [IPC 文档](ipc-protocol.md) 中的 24 个命令示例，覆盖预览、确认和取消。Python 与 PowerShell 示例正常退出，Rust 接入示例通过类型检查。

使用 Inno Setup 6 生成 Windows x64 安装包，并生成完整便携 ZIP 和独立 CLI ZIP。三项资产的单独摘要与 SHA256SUMS 匹配，两个 ZIP 的 CRC、内含 EXE 和第三方声明复核通过。构建指向本地代码提交 49f7f4e。daemon 报告应用 1.6.0、IPC 1、API 1。

[性能报告](performance-v1.6.0.md) 包含采样方法和范围。[发布说明](release-v1.6.0.md) 列出尚未完成的验收项。

---

## 历史记录 · 三端集成与原生 CI 验证

日期：2026-11-17；开发分支：`macos`；基线：workspace `e207997`。

## 已执行

- Windows 全工作区 `cargo check --workspace --all-targets` 成功。
- Windows `cargo clippy --locked --workspace --all-targets -- -D warnings` 成功。
- Windows `cargo test --locked --workspace --all-targets`：**195 passed / 0 failed**（core 132、daemon 集成 5、GUI 9、IPC 15、service 34）。GUI 使用 thread-local headless backend，断言不再因没有显示环境而跳过。
- Apple Silicon 和 Intel：分别执行完整 workspace / all-targets 的跨目标 Clippy，`-D warnings` 成功。包含 Slint UI、平台 Rust 代码与 Unix 专属测试的编译检查，**没有执行 Mac 二进制**。
- Linux 全 workspace（包含 Slint GUI 与 Unix 专属测试）：跨目标 Clippy / all-targets / `-D warnings` 成功。Windows 不具备 Linux sysroot，首次原样检查在 D-Bus/fontconfig pkg-config 失败；仅为无链接的类型检查使用 Cargo `links=dbus` / `links=fontconfig` build-script metadata override（声明库名 `dbus-1` / `fontconfig`）。这不是原生库链接验证，也不把这些 override 写进仓库或 CI；CI 必须安装真实 `libdbus-1-dev` / `libfontconfig1-dev`。
- Python 打包单元测试：**8 passed**；检查各平台格式与架构、bundle/deb/portable 布局、许可声明、标签版本、准确发布资产集合与 checksum 篡改。
- actionlint 1.7.11 成功；ShellCheck 0.11.0 和 Bash 语法检查成功。
- Windows 正式 release 配置：`RUSTFLAGS=-C target-feature=+crt-static` + `cargo build --locked --release --workspace --bins --target x86_64-pc-windows-msvc` 成功；实际生成三个 release EXE。
- 使用新打包脚本和真实 Inno Setup 6.7.3 构建 Windows portable ZIP 与安装 EXE 成功；CLI/daemon `--help` 成功，未发起认证。

## GitHub 原生 CI 首轮（2026-11-17）

已提交并推送 `macos` 分支：`a461577b88f1ecec6cf49a9e8312ffdeb14ca81f`。
运行链接：[Native CI #44091105227](https://github.com/ZincGluxx/drcom-rs/actions/runs/44091105227)。

- Windows x64：完整原生 Clippy、195 项测试、release 构建、安装 EXE/portable ZIP、Artifacts 上传通过。
- macOS Apple Silicon：完整原生 Clippy、195 项测试（core 131 / GUI 10 / daemon 5 / IPC 15 / service 34）、release 构建、ad-hoc codesign 严格验证、DMG 创建/校验、Artifacts 上传通过。
- 已下载上述两个目标的四个主资产，逐个 SHA256 校验通过；核验 `.app` 内 Mach-O 架构、三个可执行文件权限、Info.plist、签名资源与 BUILD-INFO 的源提交，Windows CI 的 CLI/daemon `--help` 本机执行通过。
- Linux：原生 Clippy 与 195 项测试通过，ShellCheck 0.8 在两处 `A && B || C` 写法报 SC2015，尚未到安装/打包。修复提交 `8f2b8b6` 改为明确 `if`，不抑制诊断。
- macOS Intel：原生 Clippy、195 项测试与 release 构建成功；打包时 codesign 主程序先于未签名辅助程序导致失败。改为先签 CLI/daemon，再签整个 App，并新增签名顺序回归测试。Apple Silicon 因链接器默认 ad-hoc 签名未暴露此顺序问题。

## 修复后原生 CI：四个目标全部成功

提交：`60810d6f6b25b478298d9306c164bd080a9ca035`。
运行：[Native CI #44097011011](https://github.com/ZincGluxx/drcom-rs/actions/runs/44097011011)，结论 **success**。

| 目标 | 原生验证 | 打包资产 |
| --- | --- | --- |
| Windows x64 | fmt / Clippy / 195 tests / release / CLI-daemon help | 安装 EXE + portable ZIP |
| macOS arm64 | fmt / Clippy / 195 tests / release / codesign strict / hdiutil verify | `.app.tar.gz` + DMG |
| macOS x64 | fmt / Clippy / 195 tests / release / codesign strict / hdiutil verify | `.app.tar.gz` + DMG |
| Linux x64 | fmt / Clippy / 195 tests / ShellCheck / 隔离 HOME 安装升级卸载 / release | tar.gz + DEB |

- 每个目标的 Python 包测试 **9/9**，增加 Intel 未签名辅助程序必须先于 App 签名的回归断言。
- Linux 安装集成实测：含空格路径安装全部三个程序、自启项保留、升级不重新启用禁用项、卸载保留账号、篡改/缺少 SHA256 都硬失败。
- Linux 真实 `dpkg-shlibdeps` 推导出的最低 glibc 为 **2.35**；`dpkg-deb --build/--info` 和 `desktop-file-validate` 成功。不是静态包或 AppImage。
- macOS 两种架构都成功执行本机 `codesign --verify --deep --strict` 和 `hdiutil verify`，但仍只是 ad-hoc 签名，未公证。
- 已下载本轮全部 8 个主资产和 8 个单独校验文件，用打包脚本的 exact-release verifier 核验资产集合与每个 SHA256，生成聚合 `SHA256SUMS`；额外验证 `.app` Mach-O 架构/可执行权限/Info.plist/签名资源、Linux tar 的 ELF 架构与权限、BUILD-INFO 源提交。
- Artifacts 在上述 run 页面，名称为 `packages-<target>`，保留 14 天。Release job 按预期 **skipped**；没有创建标签或发布。

## 未执行，不能据此宣称通过

- 未创建版本标签或 GitHub Release。
- 未在本机 Mac 安装 DMG、打开 GUI 或验证 Gatekeeper。
- 未在真实 Linux 桌面安装 DEB、启动 GUI 或对真实用户账号做操作（CI 已运行 dpkg 构建检查及隔离 HOME 安装测试）。
- 未操作真实 Keychain/Secret Service、真实自启项、实际修改网卡/路由。
- 未用真实校园网账号做三端认证、断线恢复或长时保活。

## 审查加固

- Unix 单实例采用私有用户目录 + 生命周期 flock；socket 仅负责唤醒，防止同时重启时互相删除 live endpoint。新增 stale-socket 并发测试由 Unix native runner 执行。
- Linux 旧分支复用而非重写；改进明文凭据策略、网卡绑定失败策略和已有路由归属。
- Linux 升级不自动重新开启用户禁用的登录启动项。
- macOS/Linux 保留最小化原生窗口；不替换、不注入、不 swizzle winit 的内部 AppKit delegate。macOS Cmd-Q / Dock Quit 不保证走服务下线，应按 [平台说明](platforms.md) 使用菜单栏图标“退出程序”。

四个原生 runner 已验证构建、测试和打包成功。三端桌面交互、真实密钥环与校园网认证/长时保活仍是后续发布验收，不应把原生 CI 打包成功描述为真实校园网实测成功。

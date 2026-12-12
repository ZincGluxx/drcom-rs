# 2026-12 依赖升级及验证记录

## 范围与兼容性

- Slint、slint-build、测试后端统一从 1.17.1 升级到 1.19.1；Linux 保留 X11/Wayland 后端和软件渲染。base64 升级到 0.23，Windows windows-sys 升级到 0.101、clipboard-win 升级到 5.5；所有直接与传递依赖已通过 `cargo update` 更新至当前兼容最新稳定版本（包括后续补齐的 `ab_glyph 0.2.33`、`cc 1.14.0`、`find-msvc-tools 0.1.18`、`owned_ttf_parser 0.25.3`，`cargo update --dry-run` 待更新数为 0）。
- keyring 3 的整体 API 已拆分。macOS 使用 keyring-core 和 apple-native-keyring-store 的 Keychain 后端；Linux 使用 keyring-core 和 zbus-secret-service-keyring-store。每次访问构造平台 store，不使用全局默认 store，也不永久缓存暂时性初始化失败。Linux 搜索条件保留旧版的 `target=default`，避免匹配其他目标的凭据。更早期未包含 target 的凭据需要重新输入并安全保存，见 [平台说明](platforms.md)。未改变协议或将密码回退到明文。
- CI 继续使用 Rust 1.98.0，Slint 1.19.1 声明的最低 Rust 版本为 1.95；本机测试使用 Rust 1.98.1。对锁文件全部 572 个包的元数据检查未发现声明需要高于 1.98 的包；这不是在 1.98.0 上的实际构建证明。
- 新增统一单分支构建入口 `scripts/build.py`（并在 `scripts/package.py package` 同步支持 `--platform`），将 `windows-x64`、`macos-arm64`、`macos-x64`、`linux-x64`、`linux-arm64` 及 `host`/`all` 映射到对应 Cargo `--target` 三元组。

## 本机验证

- Windows x64：`cargo fmt --all -- --check`、`cargo clippy --locked --workspace --all-targets -- -D warnings`、`cargo test --locked --workspace --all-targets` 通过，244 项 Rust 测试通过；Python 构建与打包单元测试 17 项通过（`python -m unittest discover -s scripts -p 'test_*.py' -v`）。通过 `python scripts/build.py --platform windows-x64`（默认注入 CI 同款 `+crt-static`）构建三个 release 二进制成功，CLI 和 daemon 的 `--help` 均以 0 退出；GUI 大小为 13,955,072 字节。
- macOS arm64 和 x64：分别通过 `python scripts/build.py --platform macos-arm64 --check` 与 `macos-x64 --check` 执行 `cargo check --locked --workspace --all-targets`，均通过。这是 Windows 主机的交叉类型检查，没有链接或执行 macOS 程序。
- Linux x64 和 arm64：通过 `python scripts/build.py --platform linux-x64 --check` 与 `linux-arm64 --check` 执行全 workspace、all-targets 交叉 `cargo check` 通过；为绕过本机没有 Linux sysroot，使用外部 `pkg-config` 占位程序（未写入仓库或 CI），**仅用于类型检查，不证明原生库可链接或程序可运行**。
- 在 Windows 使用示例数据捕获升级前后各 14 张 GUI 截图（7 种状态 × 明暗主题），像素变化约 2.62%–9.49%；检查了连接页和网络页，布局整体保持，但像素差异并非零，也不代表所有状态和平台都已通过人工验收。

## 发布前仍需执行

- 运行现有五目标原生 CI 的格式、Clippy、全部测试及打包；不把旧版本的 CI 结果当作本次结果。
- 在 macOS 和 Linux 桌面实际验证旧凭据读取、保存、删除、锁定/拒绝授权以及 D-Bus 恢复后的重试；验证托盘、窗口恢复、WebView 和安装包。
- 在三端校园网实测认证、下线、断网重连、睡眠唤醒与长时保活。未进行任何真实校园账号操作。

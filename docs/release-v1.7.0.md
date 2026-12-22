# DrCom 校园网助手 v1.7.0

## 界面重塑（Ceramic Native）

- 全新 **Ceramic Native（温润精工）** 浅色与深色桌面端视觉体系，统一暖瓷白（`#F6F5F2`）与深釉板岩（`#13151A`）层级，并继续完全兼容 Slint 软件渲染器（无模糊滤镜依赖）。
- 重塑卡片层级、凹槽图标分段导航（连接 / 网络诊断 / 设置）、在线与连接中 3 层同心信号环卡片、诊断结论语义卡与 hairline 探针面板、紧凑静态 IPv4 编辑器，以及带语义图标与徽章的更新/导入/欠费弹窗。
- 优化 `400×500` 默认窗口与 `360×410` 最小窗口的纵向留白，登录页、极限小窗及告警态 IPv4 编辑器均可完整展示操作按钮。
- 🥚 **完整保留 v1.6.1 连接页断网小彩蛋**（文案与悬停提示气泡润色为新风格）。

## 更新系统稳定性增强

- GitHub 更新检查与安装包下载遇到 `502`–`504` 网关异常或建立连接失败时，自动执行有限次指数退避重试，每个来源最多重试 4 次，等待重试期间可取消。
- 对 `403` 等非瞬态拒绝响应不在同一来源重试，保留原有 TLS 与代理策略。
- 区分「检查更新失败」与「安装包校验失败」的错误提示，便于定位网络访问问题。

**升级提示**　v1.6.x 用户可在「设置 → 软件更新」中点击「立即检查」。v1.5.1 及更早版本请先正常退出旧客户端，再手动安装对应平台的包。

## 选择安装包

Windows x64 可使用安装程序或解压便携 ZIP。升级时请允许旧版客户端正常退出。卸载会保留账号与偏好。

Linux x86_64 和 aarch64 可使用 DEB、RPM 或 TAR.GZ。解压后运行 ./install.sh 可安装到用户目录。系统需提供 GTK3、Ayatana AppIndicator、X11 或 Wayland、xkbcommon、libxdo 和 D-Bus，建议同时启用 Secret Service 凭据存储。

macOS 请按设备选择 Apple Silicon 或 Intel 版本。打开 DMG 后将 DrCom Campus.app 拖入应用程序文件夹，也可解压 APP.TAR.GZ。默认构建采用 ad-hoc 签名且未经公证，具体状态见包内 BUILD-INFO.json。

所有平台均提供独立 CLI 压缩包，包含 drcom-cli 和 drcom-daemon。桌面包还包括 drcom-campus。安装程序不启用系统服务。

下载后可用同名 `.sha256` 或 `SHA256SUMS` 校验文件。命令行可运行 `drcom-cli update check --json` 检查后续版本，或用 `drcom-cli update download` 下载。

[更新日志](https://github.com/ZincGluxx/drcom-rs/blob/v1.7.0/CHANGELOG.md) · [网络恢复](https://github.com/ZincGluxx/drcom-rs/blob/v1.7.0/docs/network-recovery.md) · [完整变更](https://github.com/ZincGluxx/drcom-rs/compare/v1.6.1...v1.7.0)

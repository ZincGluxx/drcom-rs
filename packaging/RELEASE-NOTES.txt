# DrCom 校园网助手 v1.7.0

**2026 年 12 月 24 日重新发布**　本次构建替换 12 月 22 日的 v1.7.0。已安装旧版 v1.7.0 的用户不会收到同版本升级提示，请退出客户端，重新下载对应平台的安装包并手动安装。文件名沿用原版本，请使用本次发布的 SHA256SUMS 校验。

## 桌面界面与个性化

- 连接、网络诊断、设置、IPv4 编辑器和弹窗采用 Material 3 Expressive 风格，浅色与深色主题共用新的配色和交互反馈。保留了连接页的断网彩蛋。
- 在「设置 → 外观与颜色」选择默认图标蓝（#2563EB）或其他预设，也可从当前壁纸、本地图片取色，或输入 HEX、RGB 自定义颜色。图片仅在本机处理，客户端不保存图片和路径。
- 新增「减少动态效果」，可简化页面切换与连接状态动画。
- 可在设置中撤回「校园网之窗」授权，同时关闭自动打开。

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

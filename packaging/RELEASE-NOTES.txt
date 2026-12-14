# DrCom 校园网助手 v1.6.1

🥚 应粉丝建议，连接页藏了一个小彩蛋。也许有一天，你会突然觉得自己老了。

本次仅调整桌面端的按钮文案和悬停提示。连接、断开和自动重连的行为保持不变。

**升级提示**　v1.6.0 用户可在「设置 → 软件更新」中点击「立即检查」。v1.5.1 及更早版本请先正常退出旧客户端，再手动安装对应平台的包。

## 选择安装包

Windows x64 可使用安装程序或解压便携 ZIP。升级时请允许旧版客户端正常退出。卸载会保留账号与偏好。

Linux x86_64 和 aarch64 可使用 DEB、RPM 或 TAR.GZ。解压后运行 ./install.sh 可安装到用户目录。系统需提供 GTK3、Ayatana AppIndicator、X11 或 Wayland、xkbcommon、libxdo 和 D-Bus，建议同时启用 Secret Service 凭据存储。

macOS 请按设备选择 Apple Silicon 或 Intel 版本。打开 DMG 后将 DrCom Campus.app 拖入应用程序文件夹，也可解压 APP.TAR.GZ。默认构建采用 ad-hoc 签名且未经公证，具体状态见包内 BUILD-INFO.json。

所有平台均提供独立 CLI 压缩包，包含 drcom-cli 和 drcom-daemon。桌面包还包括 drcom-campus。安装程序不启用系统服务。

下载后可用同名 `.sha256` 或 `SHA256SUMS` 校验文件。命令行可运行 `drcom-cli update check --json` 检查后续版本，或用 `drcom-cli update download` 下载。

[更新日志](https://github.com/ZincGluxx/drcom-rs/blob/v1.6.1/CHANGELOG.md) · [网络恢复](https://github.com/ZincGluxx/drcom-rs/blob/v1.6.1/docs/network-recovery.md) · [完整变更](https://github.com/ZincGluxx/drcom-rs/compare/v1.6.0...v1.6.1)

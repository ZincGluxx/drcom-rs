# DrCom 校园网助手 v1.7.1

## macOS 菜单栏与窗口

- 菜单栏只显示单色图标，保留状态提示和原有菜单。使用系统模板图像，让深浅壁纸不同的显示器分别调整图标颜色。
- 开启后台运行后，关闭主窗口即可释放窗口资源。点击菜单栏的「显示主窗口」或程序坞图标可恢复窗口。关闭后台运行后，关闭窗口会下线并退出。

## Windows、macOS 和 Linux

- 修复快速切换标签时选中标记反复回弹、缩小窗口时标记越界和下载进度错位的问题。
- 调整按钮、开关和主题色块的动效。按下按钮时文字和图标保持原位。开启「减少动态效果」后，进度波形保持静止。
- 修复等待保活响应时点击「断开连接」仍继续重试、最后一次超时可能跳过下线的问题。停止保活后，客户端会继续完成下线握手。

**升级提示**　v1.6.0 及以上版本可在「设置 → 软件更新」中点击「立即检查」。手动安装前请正常退出旧客户端，退出会断开当前校园网会话。

## 选择安装包

Windows x64 可使用安装程序或解压便携 ZIP。升级时请允许旧版客户端正常退出。卸载会保留账号与偏好。

Linux x86_64 和 aarch64 可使用 DEB、RPM 或 TAR.GZ。解压后运行 ./install.sh 可安装到用户目录。系统需提供 GTK3、Ayatana AppIndicator、X11 或 Wayland、xkbcommon、libxdo 和 D-Bus，建议同时启用 Secret Service 凭据存储。

macOS 请按设备选择 Apple Silicon 或 Intel 版本。打开 DMG 后将 DrCom Campus.app 拖入应用程序文件夹，也可解压 APP.TAR.GZ。默认构建采用 ad-hoc 签名且未经公证，具体状态见包内 BUILD-INFO.json。

所有平台均提供独立 CLI 压缩包，包含 drcom-cli 和 drcom-daemon。桌面包还包括 drcom-campus。安装程序不启用系统服务。

下载后可用同名 `.sha256` 或 `SHA256SUMS` 校验文件。命令行可运行 `drcom-cli update check --json` 检查后续版本，或用 `drcom-cli update download` 下载。

[更新日志](https://github.com/ZincGluxx/drcom-rs/blob/v1.7.1/CHANGELOG.md) · [网络恢复](https://github.com/ZincGluxx/drcom-rs/blob/v1.7.1/docs/network-recovery.md) · [完整变更](https://github.com/ZincGluxx/drcom-rs/compare/v1.7.0...v1.7.1)

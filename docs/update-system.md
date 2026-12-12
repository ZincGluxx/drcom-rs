# 更新系统

桌面更新器位于 `crates/drcom-update`，CLI 复用清单、签名、来源回退、缓存和安装包校验逻辑。daemon 不启动更新请求，也不提供执行安装程序的 IPC 命令。

## 清单与签名

发布清单是 `schema: 1` 的 JSON 信封，`key_id` 例如 `release-2026-01`，`payload` 是精确 JSON 字节的 Base64，`signature` 是对解码后 payload 的 Ed25519 签名。客户端按平台、架构和版本选择资产，固定检查大小与 SHA-256，并拒绝未知 key、过大的清单和超过 512 MiB 的资产。正式构建从 `DRCOM_RELEASE_PUBLIC_KEY_B64` 读取 32 字节原始公钥，可用 `DRCOM_RELEASE_NEXT_PUBLIC_KEY_B64` 做轮换。签名任务才读取 `DRCOM_RELEASE_PRIVATE_KEY_B64` 的 PKCS#8 DER Base64，私钥不进入客户端和仓库。缺少正式公钥或私钥时，发布脚本必须失败。

正式清单地址为 `https://github.com/ZincGluxx/drcom-rs/releases/latest/download/update-v1.json`，上限 1 MiB。payload 中 `repository` 必须是 `ZincGluxx/drcom-rs`，`channel` 必须为 `stable`。版本按 SemVer 解析，排除预发布和构建元数据。逐项校验提交号、发布时间、资产名、目标和格式。要求 17 个无重复的资产，其中 12 个桌面包、5 个独立 CLI 包。客户端记录已验最高版本和 payload 摘要，拒绝版本回退和同版本替换。

当前编译时主密钥 ID 为 `release-2026-01`，轮换槽为 `release-2027-01`。本地无公钥构建在发出请求前就停止。仓库根目录安装脚本的 `release_key_b64` 也必须与正式公钥一致。签名和再次验证流程见 [构建说明](../packaging/BUILDING.md)。

## 来源与缓存

默认来源是 GitHub Releases 的固定清单和资产路径。镜像只有在用户显式开启并输入 HTTPS 根地址后才使用，地址不能含用户信息、路径、查询参数或片段。来源返回 HTML、错误状态、旧版本、错误架构或不匹配资产都会被拒绝。下载先写入私有更新目录的 `.part` 文件，完整校验后才改名。状态和设置分别保存在 `update-state.json` 与 `update-settings.json`，已下载包位于 `updates/`。

镜像接收 `<HTTPS 根地址>/<完整 GitHub URL>`。例如地址设为 `https://mirror.example` 时，路径以 `/https://github.com/` 开头。镜像只提供传输，不能替换公钥或绕过完整性校验。检查清单时每个来源最多 10 秒，总截止时间 45 秒。重定向上限为 6 次。

## 生命周期

联网后自动检查等待至少 30 秒，成功后按 24 小时周期，失败使用 30 分钟、2 小时和 6 小时退避。自动检查失败不弹阻塞错误，也不自动下载。手动检查、下载和安装前复核均可取消，关闭自动检查后不产生后台更新请求。安装前再次校验路径、大小、哈希和签名，选择“立即安装”后先请求正常下线和退出，再交接给系统。

Windows 安装版请求 UAC，macOS 打开 DMG，Linux DEB/RPM 调用系统处理器。压缩包打开所在目录，用户解压和替换。无法确认安装类型时需要手动选择。选择“稍后安装”保留连接，下次启动重新校验本地文件。

## CLI

`drcom-cli update check --json --no-mirror` 只检查官方来源。`drcom-cli update download --mirror https://mirror.example` 允许一次性使用自定义 HTTPS 根地址。此处不内置第三方镜像。

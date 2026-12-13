# 网络配置备份与恢复

`drcom-core::network_recovery` 为显式的 IPv4、IPv6 配置操作提供事务边界。它读取操作系统保存的连接配置，在申请权限前写入当前用户的恢复记录，写入后重新读取并验证结果。认证密码、令牌和会话 Cookie 不会进入恢复记录。

桌面端在弹出确认框前读取目标网卡、连接配置和恢复记录。点击确认后再次核对网卡及连接标识，并在持有写入锁时比较原配置和备份。如果网卡被拔出、同一设备切换了 NetworkManager 连接或其他程序改动了配置，请重新预览后再确认。该次操作不会转到新选中的网卡。IPC v1 的直接命令格式保持不变。

## 遇到网络错误时

先断开校园网会话，确认“设置”中的认证网卡，再打开“网络”页的“网络恢复”。恢复过程可能短暂断网。管理员授权弹窗出现后不要拔插网卡或切换网络。

| 操作 | 适用情况 | 结果 |
| --- | --- | --- |
| 恢复修改前的配置 | 刚修改后无法联网、写入部分失败、上次操作意外中断 | 回到同一网卡和连接上最近一次变更前的配置。再次恢复不会在两个状态之间切换。 |
| 自动获取 IP 和 DNS | 网络支持 DHCP，希望删除静态地址和手动 DNS | 将 IPv4 设为 DHCP，清除手动 DNS。IPv6 模式保持不变。 |
| 恢复原始 IPv6 | 曾用客户端禁用 IPv6 | 恢复禁用前保存的模式和参数，保留当前 IPv4。 |

遇到未完成的记录，先用“恢复修改前的配置”。如果另一个程序已经更改参数，或当前网络服务无法和记录匹配，请在系统设置中核对。恢复记录损坏或丢失时，客户端无法还原原配置。没有可用 IPv4 地址且存在多份候选记录时，客户端会要求明确指定网卡。自动获取 IP 和 DNS 需要可用的当前网卡，或已手动指定且能唯一匹配备份的设备。

## 公共接口

`preview` 读取并展示 IPv4 变更前后的差异。`has_pending` 供启动时检查未完成记录。`restore` 的三种模式依次为 `RestoreMode::Previous`、`RestoreMode::Automatic` 和 `RestoreMode::Ipv6`。每次请求只执行一种模式。

服务层通过 `restore_for` 传入用户指定的网卡标识。指定设备离线时只检查该设备的记录。成功后返回已核验的 IPv6 禁用状态，用于同步界面和偏好。

`static_ipv4::Configuration::apply_to_adapter` 和 `ipv6_control::apply_to_adapter` 也会经过同一事务实现。按名称调用的旧入口先解析唯一的物理网卡，再转入按物理身份校验的接口。

## 恢复记录

记录按物理网卡、连接配置文件和 MAC 生成固定索引，记录本身仍保存完整身份和配置用于二次核验。每个目标只保留最近一次有效记录。记录包括 DHCP 或静态 IPv4、全部静态地址、网关及 DNS 顺序，IPv6 模式和本次禁用前的完整手动参数。记录中的 `pending` 表示写入或验证中断。启动时发现损坏、无法解密或未完成的记录会保守地报告需要处理。

备份保存在每个用户配置目录的 `network-backups` 子目录。文件包含网卡标识和网络地址，请勿附在公开的故障报告中。

| 平台 | 默认目录 |
| --- | --- |
| Windows | `%LOCALAPPDATA%\DrComCampusRust\network-backups` |
| Linux | `$XDG_CONFIG_HOME/DrComCampusRust/network-backups`，未指定时使用 `~/.config/DrComCampusRust/network-backups` |
| macOS | `~/Library/Application Support/DrComCampusRust/network-backups` |

Unix 新建目录使用 `0700`，文件使用 `0600`。Windows 使用当前用户的 DPAPI 加密记录。写入使用临时文件、`sync_all` 和原子替换。进程间锁防止客户端并发修改，写入前拒绝将符号链接用作备份目录。

## 事务行为

1. 读取持久配置，并拒绝缺失或无法解释的字段。
2. 固定目标身份。权限对话框期间会再次校验物理网卡、MAC、接口或连接 UUID。
3. 先保存 `pending` 记录，再调用平台授权工具。
4. 重新读取持久配置，检查请求的所有字段。
5. 验证活动地址和连接身份。DHCP 等待地址分配时会短暂重试。
6. 只有配置一致且激活成功才报告修改成功。拒绝授权且确认设置未变时，保留此前的有效备份。部分写入、网卡消失或激活失败会保留待处理记录。

恢复前如果系统设置已被其他程序修改，记录不会被猜测性覆盖。中断恢复只接受事务已知的原始、目标或地址已写入而 DNS 尚未完成的状态。IPv6 恢复不会在缺少原始快照时擅自改成自动模式。

## 平台实现

| 平台 | 持久配置 | 授权与写入 |
| --- | --- | --- |
| Windows | TCP/IP 接口注册表、IPv6 绑定状态 | PowerShell、`netsh` 和 UAC。IPv6 只切换 `ms_tcpip6` 绑定，不重写手工路由发现参数。 |
| Linux | NetworkManager UUID | `nmcli`、`pkexec`。设备名称、硬件地址和活动 UUID 在授权前后均复核。 |
| macOS | `networksetup` 网络服务 | `osascript` 管理员授权。网络服务列表和 BSD 设备在每个写入步骤前复核。 |

只处理能完整读取并还原的配置。Windows 的 IPv4 解析器拒绝混合地址族的 DNS 列表。Linux 需要 NetworkManager、`nmcli` 和 `pkexec`。macOS 的自定义 DHCP 客户端标识、无法唯一匹配的服务和手动 IPv6 参数缺失都会中止操作。写入后还要在该物理网卡上检测到可用 IPv4 地址。DHCP 尚未分配地址时会提示核验未完成。

平台后端不使用 shell 插值传入用户数据。Linux 和 macOS 的命令值通过参数传递，Windows 的网卡标识在授权进程中由 GUID、MAC 和当前接口索引重新解析。

## 测试

核心事务测试使用内存中的模拟后端，不执行真实网络写入，覆盖 DHCP 和静态切换、多个 DNS、IPv6 手动参数、授权拒绝、写入后激活失败、设备移除、外部修改、锁竞争、崩溃恢复和私有文件权限。

```text
cargo test --locked -p drcom-core --lib network_recovery --offline
cargo clippy --locked -p drcom-core --all-targets --offline -- -D warnings
```

真实平台写入测试只能在专用测试网卡和授权账号环境中执行。

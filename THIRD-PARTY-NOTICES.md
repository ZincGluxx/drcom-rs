# 第三方组件与上游归属声明（Third-Party Notices）

本项目（DrCom 校园网助手 Rust 版 / drcom-campus）在 Dr.COM 认证协议的实现上参考了下列开源项目。
本文件用于满足署名与许可要求，不改变各上游项目自身的许可条款。

## 1. drcoms/jlu-drcom-client

- 项目主页：<https://github.com/drcoms/jlu-drcom-client>
- 上游许可：GNU Affero General Public License v3.0（见上游仓库根目录 `LICENSE`）
- 本项目参考的内容：
  - `newclient.py`、`jlu-drcom-py3`：B 世代认证流程、登录帧分段与各字段取值；
  - `client.py` / `newclient.py`：challenge 计算、响应校验、心跳保活节奏；
  - 上述实现对 Dr.COM 服务端字段约定（固定偏移、魔数、填充规则）的整理。
- 使用方式：上述逻辑由本项目以 Rust 重新实现（Slint 桌面端），**未直接包含上游源码文件**；
  `reference/` 下的 Python 脚本为协议参考向量的生成/校验工具，同样据上游实现整理。
  `src/reference_login.rs` 与上游 B 世代实现逐字节对应，由测试钉住。
- 上游作者与贡献者保留其著作权。若上游作者认为本项目的署名或使用方式需要调整，
  请通过本项目仓库 Issue 联系，我们会及时更正。

> 说明：上游 README 另行注明其 Java 版 jar 产物采用 CC BY-NC-SA 4.0；本项目只参考其**源码**中的协议逻辑，
> 未使用、未分发其 jar 产物。

## 2. 运行时依赖

本项目通过 crates.io 引用的第三方库（`slint`、`socket2`、`serde`、`base64`、`image` 等）
各自遵循其自身许可（多为 MIT / Apache-2.0），详见各 crate 包内的 `LICENSE` 文件或
<https://crates.io> 上的元数据。这些依赖不改变本项目整体的 AGPL-3.0 授权。

## 3. v1.6.0 依赖变化

下表覆盖相对于 `0b75d0a` 新增的外部包及版本，另列更新验证、配置和平台集成所用的部分既有依赖。版本来自 `Cargo.lock`，许可表达式来自对应 crate 的 Cargo 元数据。包含构建、测试和特定平台依赖，各发行包实际使用的组件会有差异。

| 许可表达式 | crate 和版本 |
| --- | --- |
| `Apache-2.0` | `sync_wrapper 1.0.3` |
| `Apache-2.0 AND ISC` | `ring 0.17.14` |
| `Apache-2.0 OR BSL-1.0` | `ryu 1.0.23` |
| `Apache-2.0 OR ISC OR MIT` | `hyper-rustls 0.27.10`, `rustls 0.23.49` |
| `Apache-2.0 OR MIT` | `zeroize 1.9.2` |
| `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | `wasi 0.11.1+wasi-snapshot-preview1` |
| `BSD-3-Clause` | `subtle 2.6.1` |
| `CDLA-Permissive-2.0` | `webpki-roots 1.0.12` |
| `ISC` | `rustls-webpki 0.103.17`, `untrusted 0.9.0` |
| `MIT` | `http-body 1.1.0`, `http-body-util 0.1.5`, `hyper 1.13.1`, `hyper-util 0.1.22`, `mio 1.2.6`, `tower 0.5.3`, `tower-http 0.6.11`, `tower-layer 0.3.3`, `tower-service 0.3.3`, `try-lock 0.2.5`, `want 0.3.2` |
| `MIT OR Apache-2.0` | `base64 0.22.1`, `base64 0.23.1`, `chacha20 0.10.2`, `chrono 0.4.46`, `getrandom 0.2.17`, `http 1.6.0`, `httparse 1.10.1`, `ipnet 2.12.3`, `quinn 0.11.12`, `quinn-proto 0.11.19`, `quinn-udp 0.5.16`, `rand 0.10.5`, `rand_core 0.10.1`, `rand_pcg 0.10.3`, `reqwest 0.12.28`, `rustls-pki-types 1.16.0`, `semver 1.0.28`, `serde 1.0.230`, `serde_json 1.0.157`, `sha2 0.11.3`, `tempfile 3.27.0`, `tokio-rustls 0.26.6`, `url 2.5.9`, `windows-sys 0.101.0`, `windows-sys 0.48.0`, `windows-sys 0.52.0`, `windows-sys 0.59.0`, `windows-sys 0.61.2` |
| `MIT OR Apache-2.0 OR Zlib` | `lru-slab 0.1.3` |
| `MIT/Apache-2.0` | `serde_urlencoded 0.7.1` |

最后更新于 2026-12-12。

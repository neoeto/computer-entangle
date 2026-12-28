# Computer Entangle

纯 Rust 全栈（`Iced 0.14` + `wgpu` + `QUIC/TLS 1.3`）跨平台（macOS & Windows）局域网远程控制应用，主控与被控二合一，并面向公网远程控制预留了完整的传输层扩展架构。

## 核心能力（v1 局域网版）

- **低延迟桌面串流与 GPU 直出渲染**：
  - 跨平台多显示器采集（macOS `ScreenCaptureKit`/CoreGraphics、Windows `DXGI`/`WGC`）
  - Apple Silicon `VideoToolbox` 原生硬件 H.264/H.265 编码 + 跨平台 `OpenH264` 编解码兜底 + `RawRGBA` 调试模式
  - `Iced 0.14` `shader::Primitive` + `nv12.wgsl` 双平台统一 GPU 着色器直出（复用持久化纹理，零帧间显存抖动）
  - 基于 QUIC 遥测的自适应码率/帧率控制器（ABR）
- **完整键鼠与双向剪贴板**：
  - 统一物理键码映射，macOS ↔ Windows 智能 `Cmd ↔ Ctrl` 快捷键互转（支持切换为原样透传）
  - 高分屏 Retina / 多显示器不同 DPI 精确坐标映射，失焦/断连自动释放按键防卡键
  - 双向文本、PNG 图片与**跨端文件/文件夹剪贴板**同步（SHA-256 去重防回环 + BLAKE3 完整性校验，支持 Finder/资源管理器直接 `Cmd+C`/`Ctrl+V` 复制粘贴文件）
- **远程系统音频回传**：
  - `cpal 0.18` 跨平台系统音频环回采集（无需第三方虚拟声卡）+ 纯 Rust `rusty-opus` 编解码 + QUIC 不可靠数据报（Datagram）传输 + 无锁环形抖动缓冲播放
- **双栏文件传输管理器**：
  - 独立 QUIC 双向流多路复用（不阻塞键鼠与画面）
  - 双栏目录浏览、支持画布拖放快捷上传、256 KiB 分块传输、`.entangle.part` 断点续传与 BLAKE3 完整性校验
- **安全与发现**：
  - mDNS (`_entangle._udp.local.`) 局域网自动发现 + 手动 `IP:Port` 直连
  - Ed25519 设备身份 + 自签名 X.509 mTLS (TLS 1.3) + 绑定 TLS Exporter 的 Argon2id 6 位动态连接码/固定密码认证 + 可信设备免密直连与人工确认开关
- **公网远程控制（Cloudflare Workers 信令 + P2P 打洞 + 加密中继）与 Web 免安装主控端**：
  - `server/cloudflare-signaling`：基于 Cloudflare Workers + Durable Objects（WebSocket Hibernation API）的信令与 443 端口 WSS 加密中继服务器，支持通过 Workers Assets 同域托管 `web-client/`
  - `entangle-transport::wan`：纯 Rust RFC 5389 STUN 客户端 + `MagicUdpSocket`（`quinn::AsyncUdpSocket`），在公网下并发尝试 UDP NAT 打洞（`ENTP`/`ENTA`）与 Cloudflare WSS 加密中继，打洞成功后会话内无感切换为 `公网 P2P` 直连，端到端 TLS 1.3 始终终止在两端电脑之间
  - `web-client/` + `entangle-core::web_bridge` + `entangle-core::lan_web`：零运行时依赖的浏览器免安装主控端，支持**公网 Cloudflare 同域访问**与**局域网内置 HTTPS/WSS 直连**（默认 `https://<局域网IP>:29481`，无需部署 Cloudflare、零公网流量），均采用 Web Crypto API（ECDH P-256 + Ed25519 主机验真 + HKDF-SHA-256 + AES-256-GCM + PBKDF2 绑定凭证）与 `WebCodecs` H.264 硬件解码

## 快速运行

```bash
# 运行全部 Rust 测试
cargo test --workspace

# 启动应用（Release 模式推荐获得最佳编解码帧率）
cargo run -p entangle-app --release
```

### 登录前系统服务（试验功能）

被控机启动操作系统并联网后，获授权的桌面主控可以在**局域网（UDP `29482`）或公网（P2P / Cloudflare WSS 加密中继）**连接系统服务。服务使用独立设备码，由管理员安装，并在本机登录/解锁后自动衔接至同一物理控制台的实时桌面串流；锁屏、注销或切换用户时立即停止上一桌面数据及输入，避免跨会话泄漏。FileVault 开机启动解锁仍由 macOS 原生处理。

1. 先用普通桌面连接完成配对。在被控端的「可信设备」列表找到要授权的主控，点「复制公钥」。
2. 在被控机安装系统服务，并用复制的公钥运行 `allow`。每台主控单独授权；如需公网访问，使用 `wan set` 绑定信令服务器。
3. 在主控的局域网发现列表选择系统服务条目，或直接输入被控机的 `IP:29482`（局域网）/ 系统服务设备码（公网）。连接凭据来自已配对主控的设备身份。

在 Windows 解压发行包，然后用管理员 PowerShell 从解压目录运行：

```powershell
.\system-service-windows.ps1 install
.\system-service-windows.ps1 allow <设备公钥>
.\system-service-windows.ps1 list
# 可选：启用公网 P2P / 加密中继访问
.\system-service-windows.ps1 wan set https://your-worker.workers.dev <SIGNALING_TOKEN>
# 可选：允许远程交互 Windows UAC 安全桌面（默认关闭，保持最小权限）
.\system-service-windows.ps1 policy uac enable
```

Windows 安装脚本以 `LocalSystem` 注册无界面 Session 0 服务，并通过仅限 `SYSTEM` 访问的随机命名管道按需在活跃物理控制台（`winsta0\Winlogon` / `winsta0\Default`）拉起无网络权限的桌面代理；防火墙规则为域网络和专用网络的本地子网放行 UDP `29482`。

Windows 系统服务窗口支持请求 `Ctrl+Alt+Del`。这要求被控机的「计算机配置 → 管理模板 → Windows 组件 → Windows 登录选项 → 禁用或启用软件安全注意序列」策略允许「服务」。服务读取当前策略，并在每次请求时重新检查。显示「已向 Windows 请求」表示系统服务调用了 `SendSAS`，后续界面和凭据验证由 Windows 处理。[Microsoft SendSAS 文档](https://learn.microsoft.com/en-us/windows/win32/api/sas/nf-sas-sendsas)

实机验收时，在同一台 Windows 被控机上分别验证重启后首次登录前、已登录后锁屏、注销/切换用户以及弹出 UAC 时的状态变化。用获授权的主控经局域网与公网分别连接，核对登录/解锁后自动恢复同一桌面、锁屏/注销瞬间清屏停流、UAC 默认策略拦截以及撤权秒断。

在 macOS 把应用拖到「应用程序」后运行：

```bash
service="/Applications/Computer Entangle.app/Contents/Resources/system-service-macos.sh"
sudo bash "$service" install
sudo bash "$service" allow <设备公钥>
sudo bash "$service" list
# 可选：启用公网 P2P / 加密中继访问
sudo bash "$service" wan set https://your-worker.workers.dev <SIGNALING_TOKEN>
```

macOS 安装脚本会同时注册 root `LaunchDaemon` 与 `Aqua` / `LoginWindow` 两个 `LaunchAgent`，通过经 `LOCAL_PEERCRED` 与可执行路径校验的本地 Unix Socket 协同：已登录 Aqua 桌面与解锁后自动恢复完整支持（需授予 `/Library/ComputerEntangleService/entangle-service` 屏幕录制与辅助功能权限）；受 SIP/TCC 保护的 `LoginWindow` 若系统拒绝抓屏，会明确展示受保护状态并在本机登录后自动接管桌面串流。

将命令中的 `<设备公钥>` 替换为复制的公钥，共 64 个十六进制字符。两端脚本均支持 `revoke <设备公钥>` 断开并撤销该设备的访问，`wan disable` 关闭公网接入，`disable` 停止服务和开机启动，`enable` 恢复，`uninstall` 移除系统服务注册。服务身份、名单与公网配置保存在安装目录的 `state` 中，重装会继续使用这份配置。

### 部署公网信令与中继服务器（Cloudflare Workers）

```bash
cd server/cloudflare-signaling
pnpm install

# 设置私有访问令牌与中继签名密钥（推荐）
npx wrangler secret put SIGNALING_TOKEN
npx wrangler secret put RELAY_HMAC_SECRET

# 一键部署到 Cloudflare
pnpm run deploy
```

部署完成后：
1. 在被控端和主控端的「设置与安全 → 公网远程控制」中打开开关，填入 Worker 域名（如 `https://computer-entangle-signaling.<account>.workers.dev`）和 `SIGNALING_TOKEN`，点击「保存配置」；
2. 看到左上角徽章变为 **「LAN + 公网在线」** 后，在主控端首页直接输入对方设备码（如 `ENT-482-917-305`）和 6 位连接码即可跨公网发起远程控制。

### 单机双开回环测试（支持 `--profile` 与 `--port`）

```bash
# 终端 1：启动被控端实例
cargo run -p entangle-app --release -- --profile host --port 29480

# 终端 2：启动主控端实例
cargo run -p entangle-app --release -- --profile client --port 29481
```

### 打包发行版（macOS `.app`/`.dmg` & Windows `.zip`/`.exe`）

```bash
# macOS（默认按当前架构打包，兼容 macOS 11.0+）：
./scripts/package-macos.sh

# 指定架构打包（arm64 / x86_64 Intel / universal 通用包）：
TARGET_ARCH=x86_64 ./scripts/package-macos.sh
TARGET_ARCH=universal ./scripts/package-macos.sh
```

```powershell
# Windows (PowerShell)：在 dist/ 下生成无黑框、内嵌图标的 ComputerEntangle.exe 及绿色 .zip
.\scripts\package-windows.ps1
```

> 推送版本标签（如 `git tag v0.1.0 && git push --tags`）后，[.github/workflows/release.yml](.github/workflows/release.yml) 会自动构建并发布 macOS（Apple Silicon `arm64` + Intel `x86_64`，最低支持 macOS 11.0）`.dmg` 与 Windows `.zip` 发行包。

> **macOS 提示**：作为被控端使用时，请在「系统设置 → 隐私与安全性」中授予应用 **屏幕录制** 与 **辅助功能** 权限（应用左侧面板提供状态检测与一键跳转按钮）。macOS 12.3+ 自动使用 `ScreenCaptureKit` 流式采集，macOS 11.x～12.2 自动回退至 `CGDisplayStream` 硬件流式采集（系统内录音频需 macOS 14.2+）。

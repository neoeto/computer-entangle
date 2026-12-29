# Computer Entangle 开发路线图（Roadmap）

> 本文档规划 **Computer Entangle** 在 `v0.1.x` 基础能力之上的后续迭代方向、模块拆分与验收标准。

## 当前基线（`v0.1.x` 已完成）

- **跨平台桌面串流与渲染**：macOS 11+（`ScreenCaptureKit` / `CGDisplayStream` + `VideoToolbox` H.264/H.265 硬编硬解）与 Windows（`DXGI` / `WGC` + `OpenH264`）、`wgpu` GPU 直出渲染、CAS 锐化、4:4:4 静止无损补帧、自适应码率（ABR）、分辨率视口适配与 `MatchDisplay`。
- **交互与传输**：跨系统 `Cmd ↔ Ctrl` 智能键鼠映射、双向文本/PNG 剪贴板同步、`cpal` + `Opus` 低延迟系统音频回传、独立 QUIC 流的双栏单文件传输（断点续传 + BLAKE3 校验）。
- **组网与安全**：mDNS 局域网发现 + Cloudflare Workers 信令 / STUN P2P 打洞 / WSS 加密中继、Ed25519 设备身份 + mTLS (TLS 1.3) + 6 位动态连接码/固定密码/可信设备管理。
- **发布流水线**：GitHub Actions `v*` 标签自动构建 macOS（`arm64` / `x86_64`）`.dmg` 与 Windows `.zip`。

---

## 里程碑总览

| 阶段 | 版本目标 | 主题 | 核心价值 |
| --- | --- | --- | --- |
| **Phase 1** | `v0.2` | 性能与交互补齐（Quick Wins） | 补齐协议/底层已预留的高频能力，显著提升 Windows 性能与操作手感（已完成） |
| **Phase 2** | `v0.3` | 无人值守与稳定性 | 托盘常驻、开机自启、自动重连、地址簿在线态、WoL，满足日常主力远控（核心已完成） |
| **Phase 3** | `v0.4` | 进阶远控与生产力 | 隐私防窥、多屏分窗、只读观摩、快捷截屏/录屏、应用内检查更新（核心已完成） |
| **Phase 4** | `v0.5` | 极致生产力与零门槛访问 | 跨端文件剪贴板、Web 免安装主控端、纯文件/终端直连、120Hz/HDR、安全权限闭环 |
| **Phase 5** | `v0.6+` | 专业交互与全平台生态 | 系统服务与登录前远程访问、独享虚拟屏与 Windows IDD、相对鼠标/手势、双向语音/批注、Linux 端 |

---

## Phase 1（`v0.2`）：性能与交互补齐

> 优先落地协议或底层已有扩展点、投入产出比最高的功能。

### 1.1 Windows 硬件编解码（Media Foundation MFT）
- **优先级**：`P0` ｜ **涉及模块**：`entangle-media`、`entangle-core`
- **当前基线**：macOS 已支持 `VideoToolbox` H.264/H.265 硬件编解码；Windows 在 `crates/entangle-media/src/codec/mod.rs` 中仅接入了 `OpenH264` 软编，且未开放 H.265。
- **开发任务**：
  - [x] 接入 Windows Media Foundation（MFT）硬件编码器与解码器（自动调度 NVENC / Intel QSV / AMD AMF）。
  - [x] 启用低延迟预设（Low-Latency Mode、禁用 B 帧、支持动态调整码率与强制 IDR 关键帧）。
  - [x] 打通 Windows ↔ macOS 双向 H.265/HEVC 协商，硬件不可用时平滑回退至 `OpenH264`。
  - [x] 在遥测 HUD 中区分展示 `MFT H264 HW` / `MFT H265 HW` 与软件编解码状态。
- **验收标准**：Windows 被控端 1080p/2K 60fps 串流 CPU 占用明显低于 `OpenH264`，端到端编码延迟稳定在低延迟区间，双端断流/切分辨率不崩溃。

### 1.2 远端光标形态实时同步
- **优先级**：`P0` ｜ **涉及模块**：`entangle-proto`、`entangle-input`、`entangle-core`、`entangle-app`
- **当前基线**：`crates/entangle-proto/src/control.rs` 已定义 `ControlMessage::CursorUpdate { visible, shape }` 与 `CursorShape`，但主被控尚未收发与渲染。
- **开发任务**：
  - [x] 被控端采集当前系统光标形态并映射至 `CursorShape`（Windows `GetCursorInfo` / macOS `NSCursor`），变化时节流发送 `CursorUpdate`。
  - [x] 主控端接收 `CursorUpdate` 并映射到 Iced `mouse::Interaction`（`Arrow` / `IBeam` / `Pointer` / `Resize*` / `Grab` 等）。
  - [x] （可选增强）支持隐藏视频流内嵌光标，由主控端本地叠加零延迟光标层。
- **验收标准**：在远端编辑文本、悬停超链接、拖拽窗口边框时，主控端光标形态实时准确跟随变化。

### 1.3 文件管理器增强（目录管理 + 文件夹递归传输）
- **优先级**：`P1` ｜ **涉及模块**：`entangle-proto`、`entangle-files`、`entangle-core`、`entangle-app`
- **当前基线**：`crates/entangle-proto/src/files.rs` 与 `crates/entangle-files/src/browser.rs` 已实现 `CreateDir` / `Delete` 协议处理，但 `crates/entangle-app/src/ui/files.rs` 尚未露出相关操作，且仅支持单文件上传/下载。
- **开发任务**：
  - [x] 协议层新增 `Rename` 请求与响应，服务端做好路径合法性校验。
  - [x] UI 补齐远端/本地「新建文件夹」「重命名」「删除（二次确认）」操作。
  - [x] 支持文件多选与**文件夹递归上传/下载**（展开为有序队列任务，保留目录层级结构，单任务失败不影响其余任务）。
  - [x] 增强画布拖放体验：支持拖拽多个文件或整个文件夹直接上传到远端桌面/当前目录。
- **验收标准**：可从双栏管理器或画布拖拽完整上传/下载嵌套目录，中断后支持按单文件 `.entangle.part` 断点续传与 BLAKE3 校验。

### 1.4 跨系统中文 / 多语言 IME 文本直通
- **优先级**：`P1` ｜ **涉及模块**：`entangle-proto`、`entangle-input`、`entangle-app`
- **当前基线**：`crates/entangle-proto/src/input.rs` 与 `crates/entangle-input/src/injector.rs` 已预留 `InputEvent::TextInput { text }`，但主控端尚未完整接通 IME 提交事件。
- **开发任务**：
  - [x] 主控端拦截 Iced 键盘/IME 文本提交事件，新增「直通模式（本机输入法）」与「物理键码模式（远端输入法）」切换。
  - [x] 完善 Windows（`SendInput` + `KEYEVENTF_UNICODE`）与 macOS（`CGEventKeyboardSetUnicodeString`）长文本与 Emoji 注入稳定性。
  - [x] 处理快捷键与 IME 组合状态冲突，避免修饰键残留卡键。
- **验收标准**：在 macOS 主控 Windows（或反向）时，无需切换远端输入法即可流畅输入中英文标点与长句。

---

## Phase 2（`v0.3`）：无人值守与稳定性

> 解决“长期后台在线、网络波动不断联、多台设备好管理”的核心主力使用痛点。

### 2.1 系统托盘 / 菜单栏常驻与开机自启
- **优先级**：`P0` ｜ **涉及模块**：`entangle-app`、`entangle-identity`、`scripts/`
- **开发任务**：
  - [x] 接入跨平台系统托盘（macOS 菜单栏图标 / Windows 系统托盘），支持：显示主窗口、开关“允许被控”、一键复制设备码/连接码、查看当前接入主控并一键踢下线、完全退出。
  - [x] 新增「关闭主窗口时最小化到托盘」配置项（默认开启）。
  - [x] 支持应用随用户登录自动启动（macOS `LaunchAgent` / Windows 当前用户注册表启动项）。
- **进阶**见 [5.1 系统级服务与登录前远程访问](#51-系统级服务与登录前远程访问)。
- **验收标准**：关闭主界面后应用持续在后台响应 LAN/WAN 接入请求；电脑重启登录后自动恢复在线状态。

### 2.2 断线自动重连与会话状态恢复
- **优先级**：`P0` ｜ **涉及模块**：`entangle-core`、`entangle-transport`、`entangle-app`
- **开发任务**：
  - [x] 区分「用户主动断开 / 被控端拒绝踢出」与「网络超时 / 链路中断」两类断开原因。
  - [x] 对非主动断开触发指数退避自动重连（如 1s → 2s → 4s → 8s，支持手动立即重试或取消），会话窗口顶部/中央展示重连浮层。
  - [x] 重连成功后自动恢复原会话状态：目标显示器 ID、画质档位、视口适配模式、4:4:4 模式、锐化与音频静音状态。
  - [x] 配合 `MagicUdpSocket` 监听本机网卡切换，加速 Wi-Fi ↔ 有线/热点切换后的链路恢复。
- **验收标准**：模拟断网 5～15 秒或切换热点后，会话在恢复网络数秒内自动重连并恢复画面，无需重新输入设备码和连接码。

### 2.3 设备地址簿与公网在线状态订阅（Presence）
- **优先级**：`P1` ｜ **涉及模块**：`server/cloudflare-signaling`、`entangle-transport`、`entangle-identity`、`entangle-app`
- **当前基线**：首页包含「局域网发现 / 最近连接 / 可信设备」，尚未展示可信/常用设备的实时公网在线状态。
- **开发任务**：
  - [x] 扩展 `server/cloudflare-signaling` 协议，支持批量查询/订阅指定 `device_id` 列表的在线状态（仅返回在线/离线布尔态与心跳时间戳，保持隐私最小化）。
  - [x] 在 `AppConfig` 中将常用设备抽象为「设备地址簿」，支持自定义别名、分组标签、备注和置顶排序。
  - [x] 主控端首页实时渲染设备在线绿点 / 离线灰点、OS 标识，支持已信任设备一键免密直连。
- **验收标准**：打开主控端即可直观看到常用设备哪些在线（LAN 或公网），点击卡片一键进入控制会话。

### 2.4 局域网远程唤醒（Wake-on-LAN）
- **优先级**：`P2` ｜ **涉及模块**：`entangle-transport`、`entangle-identity`、`entangle-app`
- **开发任务**：
  - [x] mDNS 广播或握手元数据中附带本机主网卡 MAC 地址，保存至可信设备/地址簿记录中（同时允许手动编辑 MAC 与广播地址）。
  - [x] 在 `entangle-transport` 中实现标准 WoL UDP Magic Packet 发送（默认向子网广播地址 UDP 9 端口发送）。
  - [x] 在离线设备卡片上展示「唤醒」按钮，发送后可选择自动轮询等待主机上线并连接。
- **验收标准**：支持一键唤醒同一局域网内已开启 WoL 的休眠/关机主机。

---

## Phase 3（`v0.4`）：进阶远控与生产力

> 面向办公防窥、多屏协同、技术支持和日常运维的高阶能力。

### 3.1 隐私模式（被控端黑屏防窥 + 锁定本地键鼠）
- **优先级**：`P1` ｜ **涉及模块**：`entangle-proto`、`entangle-core`、`entangle-input`、`entangle-app`
- **开发任务**：
  - [x] 控制协议新增 `PrivacyModeUpdate { blank_screen: bool, block_local_input: bool }`，并允许被控端在设置中控制是否允许主控开启隐私模式。
  - [x] 被控端实现屏幕遮罩/黑屏与本地输入拦截（同时保留屏幕采集可见，确保主控端正常看到画面）。
  - [x] 强制安全兜底：会话断开、进程异常退出、或被控端按下紧急解锁热键（如 `Ctrl+Alt+Del` / 连续按 `Esc`）时**务必自动解除黑屏与输入锁定**。
- **验收标准**：开启隐私模式后被控端物理屏幕黑屏且本地鼠标键盘不干扰操作；任意异常断连均自动恢复被控端显示与输入。

### 3.2 多显示器进阶视图（多窗口分屏 & 拼接总览）
- **优先级**：`P1` ｜ **涉及模块**：`entangle-proto`、`entangle-core`、`entangle-app`
- **开发任务**：
  - [x] 支持同一会话下并行订阅多个显示器视频流，允许主控端点击「独立窗口打开」把 `屏2` 弹出到第二个窗口（适配双屏主控双屏）。
  - [ ] 提供「全屏拼接视图」选项，支持鼠标跨屏自然移动。
  - [x] 增加快捷切屏热键与显示器物理排布缩略图选择器。
- **验收标准**：双屏主控端可同时独立全屏显示远端双屏，两路画面帧率与坐标映射互不串扰。

### 3.3 只读观摩模式 & 会话内快捷截屏 / 录屏
- **优先级**：`P1` ｜ **涉及模块**：`entangle-proto`、`entangle-core`、`entangle-media`、`entangle-app`
- **开发任务**：
  - [x] **只读模式**：支持主控端一键切换为「仅观看（拦截本地键鼠事件下发）」，以及被控端在连接确认时指定“仅允许观看”。
  - [x] **一键截屏**：工具栏新增「截屏」按钮，直接将当前最新解码帧（原始远端分辨率）保存为 PNG 或写入本地剪贴板。
  - [x] **本地录屏**：工具栏新增「录制」按钮，直接复用已接收的 H.264/H.265 码流封装为本地 MP4（零二次编码开销），可选混入远端 Opus 音频轨。
- **验收标准**：只读模式下任何键鼠操作均不触发远端响应；截屏清晰度为远端原画；录屏文件可在系统默认播放器（QuickTime / Windows Media Player / VLC）正常播放。

### 3.4 应用内自动检查更新
- **优先级**：`P2` ｜ **涉及模块**：`entangle-app`、`.github/workflows/release.yml`
- **开发任务**：
  - [x] 启动时后台请求 GitHub Releases API（可配置关闭），对比当前版本号与最新 `v*` 发行版。
  - [x] 发现新版本时在首页右下角/设置页展示更新日志与一键跳转/下载按钮。
  - [ ] （进阶）支持校验发布包 SHA-256 哈希并引导一键覆盖安装。
- **验收标准**：存在更高版本 tag 时准确提示，无网络或接口限流时静默失败不影响主流程。

---

## Phase 4（`v0.5`）：极致生产力与零门槛访问

> 聚焦高频办公爽感、画质上限与免安装应急远控能力。

### 4.1 跨端文件剪贴板（直接 `Cmd+C` / `Ctrl+V` 复制粘贴文件）
- **优先级**：`P0` ｜ **涉及模块**：`entangle-proto`、`entangle-input`、`entangle-files`、`entangle-core`、`entangle-app`
- **当前基线**：`ClipboardPayload` 仅支持纯文本与 PNG 图片同步；传输文件需手动打开双栏文件管理器或拖拽。
- **开发任务**：
  - [x] 协议层扩展 `ClipboardPayload::FileOffer { offer_id, root_names, entries, total_bytes }` 与 `BiStreamKind::ClipboardFile` 同步流（含内容哈希防回环）。
  - [x] 实现 macOS（`NSPasteboard` `NSURL`）与 Windows（`CF_HDROP`）原生系统文件剪贴板读取与写入（优先于文件名文本检测，杜绝 Finder 文本覆盖）。
  - [x] 复用现有分块传输与 BLAKE3 校验，按需通过 `ClipboardFileVault` 授权拉取对端复制的文件/文件夹至本地隔离暂存目录并写入本机系统文件剪贴板（支持 500 项 / 256 MiB 上限保护与过期清理）。
  - [x] 会话浮层实时展示文件剪贴板同步状态提示并更新设置/工具栏说明。
- **验收标准**：在 macOS Finder（或 Windows 资源管理器）中选中文件 `Cmd+C`/`Ctrl+C`，切到远端桌面（或本机反向）直接 `Ctrl+V`/`Cmd+V` 即可无感粘贴落地。

### 4.2 轻量 Web 免安装主控端（浏览器快速操控）
- **优先级**：`P0` ｜ **涉及模块**：`server/cloudflare-signaling`、`entangle-core`、`entangle-transport`、新增 `web-client/`
- **目标**：复用现有 Cloudflare Workers 信令与 WSS 加密中继基础设施，无需安装桌面客户端，通过现代浏览器（桌面端 / iPad）直接输入设备码与连接码即可安全远程操控。
- **开发任务**：
  - [x] 在 `server/cloudflare-signaling` 与 `entangle-core::web_bridge` 之间补齐面向浏览器 WebSocket 通道的端到端加密桥接协议（ECDH P-256 + Ed25519 主机签名验真 + HKDF-SHA-256 + AES-256-GCM + 绑定会话导出密钥的 PBKDF2-HMAC-SHA256 PIN 校验，中继服务器始终零明文可见）。
  - [x] 基于 Vite + TypeScript + `WebCodecs`（H.264 硬件解码 + 动态 SPS 编解码协商 + 分片重组）+ `Canvas 2D` 构建零运行时依赖的暗色极简 Web 主控端 `web-client/`。
  - [x] 支持跨系统键鼠/触控板/IME 输入、快捷组合键、多显示器切换、画质档位切换、只读观摩、原画截屏、双向文本剪贴板与实时遥测 HUD，同时支持 Cloudflare Workers 一键同域托管及被控端内置 HTTPS/WSS **局域网直连免安装访问**（默认 `https://<局域网IP>:29481`）。
- **验收标准**：通过浏览器访问 Web 主控端，输入在线被控端设备码与 6 位连接码（或固定密码），端到端加密握手成功后流畅渲染远端桌面并可实时键鼠操作。

### 4.3 「纯文件传输」免画面直连 & 轻量远程终端
- **优先级**：`P1` ｜ **涉及模块**：`entangle-proto`、`entangle-core`、`entangle-files`、`entangle-app`
- **开发任务**：
  - [x] 首页与地址簿卡片新增「仅传文件」快捷按钮，握手后跳过屏幕采集与视频编码，直接打开双栏文件管理器（零 GPU/视频带宽开销，不干扰被控端当前桌面用户）。
  - [x] 新增独立 QUIC 双向流 `BiStreamKind::Terminal` 与跨平台 PTY（ConPTY / Unix PTY），提供会话内/免画面轻量远程 Shell 面板，方便运维与开发者快速排障。

### 4.4 120Hz 高刷档位 & HDR 自动色调映射
- **优先级**：`P1` ｜ **涉及模块**：`entangle-media`、`entangle-core`、`entangle-app`
- **当前基线**：底层已实现 `HighRefresh`（60→90→120fps）与局域网协商，但 `on_local_subnet()` 仅放行 RFC 1918 私网（未覆盖 Tailscale `100.64.0.0/10` 与低延迟公网 P2P）；Windows 开启 HDR 时远程画面存在发灰/过曝问题。
- **开发任务**：
  - [ ] 放宽 90/120fps 准入策略，支持 Tailscale（`100.64.0.0/10`）与低延迟 `WanP2pDirect`（详见下方 Phase 6.1 P0.2）。
  - [ ] 在采集或 `nv12.wgsl` 渲染管线中补齐 HDR10/scRGB → SDR 色调映射（Tone Mapping），防止 HDR 被控端画面偏色。

### 4.5 安全权限细粒度控制、断开自动锁屏与审计日志
- **优先级**：`P1` ｜ **涉及模块**：`entangle-identity`、`entangle-proto`、`entangle-core`、`entangle-app`
- **开发任务**：
  - [x] 新增「主控断开连接后自动锁定被控端系统」安全开关。
  - [x] 为可信设备与人工确认弹窗支持细粒度能力授权（仅观看 / 允许键鼠 / 允许文件传输 / 允许剪贴板 / 允许音频 / 允许终端），并增加跨 QUIC / Web 通道统一的 PIN 爆破渐进限流与连续 5 次输错自动轮换机制。
  - [x] 本地持久化安全审计日志（记录认证失败与自动轮换、拒绝接入、接入设备、路由方式 LAN/P2P/Relay/Web、起止时间、文件传输明细与安全策略变更），在设置页支持按类别筛选、查阅、清空与导出 JSON。

### 4.6 应用内一键自动更新安装
- **优先级**：`P2` ｜ **涉及模块**：`entangle-app`、`.github/workflows/release.yml`
- **开发任务**：
  - [ ] 发布流水线自动生成 `SHA256SUMS` 校验清单。
  - [ ] 补齐应用内下载安装包、校验 SHA-256 哈希并引导/执行一键覆盖重启。

---

## Phase 5（`v0.6+`）：专业交互与全平台生态

> 面向无人值守深度集成、专业创作/协作以及 Linux 跨平台生态。

### 5.1 系统级服务与登录前远程访问
- **优先级**：`P1` ｜ **涉及模块**：`entangle-core`、`entangle-proto`、`entangle-app`、`entangle-media`、`entangle-input`、`scripts/`
- **目标**是让获授权的主控端在 Entangle 内连接重启后尚未登录或已锁屏的被控机，经操作系统认证后继续操作同一个物理控制台。
- **开发任务**：
  - [x] 提供试验性的 Windows Service 和 macOS `LaunchDaemon` + `LaunchAgent`（`Aqua` / `LoginWindow`），支持管理员安装、停用和卸载。系统服务使用独立设备码和局域网端口。
  - [x] 支持从已配对主控中逐台授权，撤权后断开该设备的系统服务会话。主控端显示服务连接状态。
  - [x] Windows 系统服务支持请求 `Ctrl+Alt+Del`，发送前检查设备授权、系统策略和物理控制台状态，并限制连续请求。收到「已向 Windows 请求」回执表示服务已调用 `SendSAS`。
  - [x] 监听 Windows `WTS` 和 macOS 控制台会话变化，在本机完成登录或解锁后恢复同一桌面的串流。锁屏、注销和切换用户时立即停止上一桌面数据、清空帧缓冲并拦截输入。
  - [x] 确认并实现两端受保护登录画面采集与原生远程认证路径：Windows 通过 `LocalSystem` + `SYSTEM` 隔离命名管道在 `winsta0\Winlogon` / `winsta0\Default` 拉起桌面代理（UAC 安全桌面支持独立策略开关，默认受保护）；macOS 通过 `LOCAL_PEERCRED` UDS Broker 协同 `Aqua` / `LoginWindow` 代理并优雅处理 SIP/TCC 限制，FileVault 启动解锁由系统处理。
  - [x] 将系统服务从局域网扩展到公网 P2P 和中继（支持 `wan set/disable/status` 与热重载），自动化测试验证逐台授权、流式桌面与实时撤权断连在公网路由下生效。
- **验证进度**：自动化回环测试覆盖逐台授权与撤权、SAS 策略复查与限流、`PreLogin → Unlocked → Locked → UAC → UserSwitch` 全状态机零泄漏隔离、本地 IPC Broker 串流以及公网信令/中继端到端授权与撤权。Windows 与 macOS 重启未登录、锁屏切换及 UAC 安全桌面仍需按 [登录前系统服务](README.md#登录前系统服务试验功能) 完成实机物理屏幕验收。
- **验收标准**：获授权的主控在重启未登录和锁屏状态下均可连接。完整远程登录需在 Entangle 内完成系统认证，并恢复同一个物理控制台的桌面串流。实机步骤见 [登录前系统服务](README.md#登录前系统服务试验功能)。

### 5.2 虚拟显示器增强（独享虚拟屏 + Windows IDD）
- **优先级**：`P1` ｜ **涉及模块**：`entangle-media`、`entangle-core`、`entangle-app`
- **当前基线**：已支持 macOS 无物理显示器时自动创建 `CGVirtualDisplay` 虚拟屏（`v0.2+`）。
- **开发任务**：
  - [x] macOS 无屏被控端自动创建 GPU 虚拟显示器并在断连时自动销毁。
  - [x] macOS 支持「主动独享虚拟屏」模式：即使已连接物理显示器，也按主控端视口精确分辨率/HiDPI 动态创建虚拟屏，不打乱物理屏窗口排布。
  - [ ] Windows 支持虚拟显示器驱动（IDD）检测、安装引导与自动创建，解决 Windows 笔记本合盖与无头主机黑屏问题。

### 5.3 多显示器「全景拼接视图」与鼠标贴边切屏
- **优先级**：`P1` ｜ **涉及模块**：`entangle-core`、`entangle-app`
- **开发任务**：
  - [ ] 提供按 `DisplayInfo` 物理拓扑排布的「全景拼接总览」视图，单屏主控可同时看到所有远端屏幕并自由跨屏移动鼠标。
  - [ ] 支持单屏浏览时「鼠标触及屏幕边缘自动切换相邻显示器」。

### 5.4 相对鼠标模式（Pointer Lock）与触控板原生手势
- **优先级**：`P2` ｜ **涉及模块**：`entangle-proto`、`entangle-input`、`entangle-app`
- **开发任务**：
  - [ ] 协议与注入层新增 `InputEvent::MouseDelta { dx, dy }` 与窗口光标锁定，适配 3D 建模（Blender/CAD）与全屏游戏。
  - [x] 支持 macOS / Windows 触控板双指捏合缩放、平滑惯性滚动与侧键手势透传。

### 5.5 双向语音 / 麦克风转发、屏幕批注与一控多观
- **优先级**：`P2` ｜ **涉及模块**：`entangle-proto`、`entangle-media`、`entangle-core`、`entangle-app`
- **开发任务**：
  - [ ] 复用 `rusty-opus` + QUIC Datagram 通道支持主控端麦克风回传 / 一键对讲（Push-to-Talk）。
  - [x] 增加会话内快捷聊天/发链接气泡与被控端屏幕自动渐隐批注画笔（红圈/箭头），方便远程技术支持。
  - [ ] 将 `HostService` 扩展为支持 `1 主控 + N 只读观摩者` 并发接入，满足结对编程与远程演示需求。

### 5.6 Linux 桌面端与无头工作站支持
- **优先级**：`P2` ｜ **涉及模块**：`entangle-media`、`entangle-input`、`entangle-core`、`scripts/`
- **目标**：
  - 采集：Wayland（`xdg-desktop-portal` + `PipeWire`）与 X11（`XShm`）。
  - 编码：VA-API / NVENC 硬件编解码 + `OpenH264` 回退。
  - 输入与音频：XTest / `uinput` / `libei` 键鼠注入，PipeWire / PulseAudio 环回音频。
  - 打包：提供 `.deb` / `AppImage` 自动构建流程。

---

## Phase 6（`v0.7+`）：传输效率、帧率与零拷贝深度优化

> 基于代码审计梳理的真实热路径瓶颈，按投入产出比（P0 → P3）分批落地。音视频码流本身已由 H.265/H.264/Opus 压缩，**不对编码后码流或 QUIC 加密包再套通用压缩**。

### 6.1 P0：低成本高收益修复（编码复用 / 高刷解锁 / 发送策略 / QUIC 调优）
- **优先级**：`P0` ｜ **涉及模块**：`entangle-media`、`entangle-transport`、`entangle-core`
- **开发任务**：
  - [ ] **`VideoToolboxEncoder` 缓冲复用与动态码率上限**：引入 `CVPixelBufferPool` 消除每帧 `CVPixelBufferCreate` 开销；`set_bitrate_kbps()` 同步更新 `DataRateLimits`（保持 1.5× 峰值比例）；配置 `PrioritizeEncodingSpeedOverQuality` / `MaxFrameDelayCount = 0` 并评估异步回调替代 `VTCompressionSessionCompleteFrames` 强行同步排空。
  - [ ] **放宽 `HighRefresh`（90/120fps）准入策略**：在 `on_local_subnet()` / `is_fast_direct_peer()` 中识别 Tailscale 等 CGNAT 网段（`100.64.0.0/10`），并允许低 RTT 无丢包的 `WanP2pDirect` 动态进入 90/120fps 阶梯；遥测 UI 区分展示 `Tailscale/VPN` / `直连高刷`。
  - [ ] **发送队列掉帧追赶策略**：优化 `host.rs` 中 `vid_tx` 满时 `blocking_send()` 导致阻塞堆积旧帧的问题，网络抖动时主动丢弃陈旧非关键帧并置位 `force_keyframe`；补充 `queue_drop_count` 与 `capture_to_send_ms` trace 指标。
  - [ ] **QUIC 窗口与拥塞控制评估**：显式调大 `stream_receive_window` / `receive_window` / `send_window`；对 `quinn::congestion::BbrConfig` 与默认 CUBIC 进行弱网（1%–3% 丢包、40ms RTT）A/B 对比；评估为 `MagicUdpSocket` 引入 UDP 批量收发（GSO/GRO）。

### 6.2 P1：公网直连率、WSS 中继聚合与无损帧提速
- **优先级**：`P1` ｜ **涉及模块**：`entangle-transport`、`server/cloudflare-signaling`、`entangle-media`
- **开发任务**：
  - [ ] **NAT 打洞增强（IPv6 + 持续保活重探）**：`gather_candidates()` 补充全球单播 IPv6 Host 候选；多 STUN 服务器并发择优；会话处于 `WanRelayed` 时保留每 15–30s 的低频重打洞探测以自动升级回 P2P 直连。
  - [ ] **WSS 中继帧聚合与零拷贝收包**：在 `relay_rx` 循环内将同时间片积压的多个 QUIC UDP 包按 `[len:u16][pkt]...` 聚合进单条 WS Binary 帧（保留单包兼容标志）；接收侧消除 `data.to_vec()` 冗余拷贝，并在拥塞时优先保活控制流与关键帧。
  - [ ] **无损 4:4:4 静止帧升级 LZ4 / Zstd + 脏矩形**：在 `lossless.rs` 引入 `lz4_flex` 或 `zstd` 替代 `flate2` zlib（保留 `EL44` 向后兼容魔数），配合 `rayon` 分带并行滤波；进阶支持小幅变化区域脏矩形增量更新。

### 6.3 P2：采集到编码与渲染的全链路零拷贝
- **优先级**：`P1` ｜ **涉及模块**：`entangle-media`、`entangle-app`
- **开发任务**：
  - [ ] **macOS 零拷贝管线**：直接从 `ScreenCaptureKit` 接收 `IOSurface`-backed `CVPixelBuffer`（NV12 / BGRA），用 `VTPixelTransferSession` 在硬件内完成缩放/色彩转换后直投 `VTCompressionSessionEncodeFrame`，绕过 CPU RGBA 与 `rgba_to_nv12()`。
  - [ ] **Windows 零拷贝管线**：通过 D3D11 Video Processor 在显存内完成 HDR→SDR / 缩放 / RGBA→NV12，使用 `MFCreateDXGISurfaceBuffer` 零拷贝送入硬件 MFT 编码器。
  - [ ] **接收端解码→渲染零拷贝**：探索 macOS `IOSurface` / Metal 外部纹理与 Windows D3D11 Shared Texture 与 `wgpu` 互操作，消除解码后逐行拷回 CPU 再上传纹理。

### 6.4 P3：架构级传输演进（中长期）
- **优先级**：`P2` ｜ **涉及模块**：新增 `entangle-relay`、`entangle-core`、`web-client/`、`entangle-files`
- **开发任务**：
  - [ ] **自建就近 UDP 中继（替代 TCP/WSS Relay）**：提供可自部署的轻量化单二进制 `entangle-relay`，纯 UDP 转发加密 QUIC 数据包，彻底消除 TCP 队头阻塞与 Cloudflare DO 单条 960 KiB 消息限制，支持多地域测速选路。
  - [ ] **浏览器端引入 WebRTC / WebTransport（UDP）**：替代 `web_bridge.rs` 的 WSS 传输，降低浏览器端丢包卡顿与分片重组延迟。
  - [ ] **硬件 AV1 编码协商**：适配 M3 / RTX 40+ / Arc / RX 7000+，同等主观清晰度下较 H.265 节省约 20%–35% 码率。
  - [ ] **文件传输可选 Zstd 流式压缩**：仅针对 `BiStreamKind::FileTransfer` 中的未压缩文本/源码类文件与大文本剪贴板按需压缩，跳过 `.zip`/`.png`/`.mp4` 等已压缩格式。

---

## 推荐推进顺序

```mermaid
flowchart LR
    P1["v0.2~v0.4 基线（已完成）"] --> P4A["4.1 跨端文件剪贴板"]
    P1 --> P4B["4.2 Web 免安装主控端"]
    P4A --> P4C["4.3 纯文件/终端直连 + 4.4 120Hz/HDR"]
    P4B --> P4D["4.5 细粒度权限/自动锁屏/审计"]
    P4C --> P5A["5.1 系统服务与登录前远程访问"]
    P4D --> P5B["5.2 独享虚拟屏/Windows IDD + 5.3 全景多屏"]
    P5A --> P5C["5.4 相对鼠标 + 5.5 双向语音/批注 + 5.6 Linux"]
    P5B --> P5C
    P5C --> P6["Phase 6: 传输效率/帧率/零拷贝 (6.1 P0 → 6.4 P3)"]
```

> **建议排期原则**：每个子特性拆分为独立提交/分支，优先保证 `cargo test --workspace` 与前端测试全部通过，且 macOS（`arm64` + `x86_64`）/ Windows 双平台编译零警告。

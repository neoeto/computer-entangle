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
| **Phase 1** | `v0.2` | 性能与交互补齐（Quick Wins） | 补齐协议/底层已预留的高频能力，显著提升 Windows 性能与操作手感 |
| **Phase 2** | `v0.3` | 无人值守与稳定性 | 托盘常驻、开机自启、自动重连、地址簿在线态、WoL，满足日常主力远控 |
| **Phase 3** | `v0.4` | 进阶远控与生产力 | 隐私防窥、多屏分窗、只读观摩、快捷截屏/录屏、应用内检查更新 |
| **Phase 4** | `v0.5+` | 多端生态与扩展 | 虚拟显示器、Linux 端支持、Web 免安装主控端 |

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
  - [x] 支持「开机自动启动」（macOS `LaunchAgent` / Windows 注册表启动项或计划任务）。
  - [ ] （进阶）探索 Windows Service / macOS LaunchDaemon 模式，支持系统未登录或锁屏界面下即可建立远程连接与发送 `Ctrl+Alt+Del` 解锁。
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
  - [ ] 控制协议新增 `PrivacyModeUpdate { blank_screen: bool, block_local_input: bool }`，并允许被控端在设置中控制是否允许主控开启隐私模式。
  - [ ] 被控端实现屏幕遮罩/黑屏与本地输入拦截（同时保留屏幕采集可见，确保主控端正常看到画面）。
  - [ ] 强制安全兜底：会话断开、进程异常退出、或被控端按下紧急解锁热键（如 `Ctrl+Alt+Del` / 连续按 `Esc`）时**务必自动解除黑屏与输入锁定**。
- **验收标准**：开启隐私模式后被控端物理屏幕黑屏且本地鼠标键盘不干扰操作；任意异常断连均自动恢复被控端显示与输入。

### 3.2 多显示器进阶视图（多窗口分屏 & 拼接总览）
- **优先级**：`P1` ｜ **涉及模块**：`entangle-proto`、`entangle-core`、`entangle-app`
- **开发任务**：
  - [ ] 支持同一会话下并行订阅多个显示器视频流，允许主控端点击「独立窗口打开」把 `屏2` 弹出到第二个窗口（适配双屏主控双屏）。
  - [ ] 提供「全屏拼接视图」选项，支持鼠标跨屏自然移动。
  - [ ] 增加快捷切屏热键与显示器物理排布缩略图选择器。
- **验收标准**：双屏主控端可同时独立全屏显示远端双屏，两路画面帧率与坐标映射互不串扰。

### 3.3 只读观摩模式 & 会话内快捷截屏 / 录屏
- **优先级**：`P1` ｜ **涉及模块**：`entangle-proto`、`entangle-core`、`entangle-media`、`entangle-app`
- **开发任务**：
  - [ ] **只读模式**：支持主控端一键切换为「仅观看（拦截本地键鼠事件下发）」，以及被控端在连接确认时指定“仅允许观看”。
  - [ ] **一键截屏**：工具栏新增「截屏」按钮，直接将当前最新解码帧（原始远端分辨率）保存为 PNG 或写入本地剪贴板。
  - [ ] **本地录屏**：工具栏新增「录制」按钮，直接复用已接收的 H.264/H.265 码流封装为本地 MP4（零二次编码开销），可选混入远端 Opus 音频轨。
- **验收标准**：只读模式下任何键鼠操作均不触发远端响应；截屏清晰度为远端原画；录屏文件可在系统默认播放器（QuickTime / Windows Media Player / VLC）正常播放。

### 3.4 应用内自动检查更新
- **优先级**：`P2` ｜ **涉及模块**：`entangle-app`、`.github/workflows/release.yml`
- **开发任务**：
  - [ ] 启动时后台请求 GitHub Releases API（可配置关闭），对比当前版本号与最新 `v*` 发行版。
  - [ ] 发现新版本时在首页右下角/设置页展示更新日志与一键跳转/下载按钮。
  - [ ] （进阶）支持校验发布包 SHA-256 哈希并引导一键覆盖安装。
- **验收标准**：存在更高版本 tag 时准确提示，无网络或接口限流时静默失败不影响主流程。

---

## Phase 4（`v0.5+`）：多端生态与扩展

> 拓展使用边界与平台覆盖面。

### 4.1 虚拟显示器支持（Headless / 完美分辨率匹配）
- **优先级**：`P2` ｜ **涉及模块**：`entangle-media`、`entangle-core`
- **目标**：针对无外接显示器的 Mac mini / 笔记本合盖 / 服务器场景，以及主被控屏幕比例完全不一致的场景，通过虚拟显示器（macOS VirtualDisplay API / Windows Indirect Display Driver）按主控视口动态创建 1:1 高刷虚拟屏，断开后自动销毁。

### 4.2 Linux 桌面端支持
- **优先级**：`P2` ｜ **涉及模块**：`entangle-media`、`entangle-input`、`entangle-core`、`scripts/`
- **目标**：
  - 采集：Wayland（`xdg-desktop-portal` + `PipeWire`）与 X11（`XShm`）。
  - 编码：VA-API / NVENC 硬件编解码 + `OpenH264` 回退。
  - 输入与音频：XTest / `uinput` / `libei` 键鼠注入，PipeWire / PulseAudio 环回音频。
  - 打包：提供 `.deb` / `AppImage` 自动构建流程。

### 4.3 轻量 Web 主控端（浏览器免安装访问）
- **优先级**：`P2` ｜ **涉及模块**：`server/cloudflare-signaling`、新增 `web-client/`
- **目标**：复用现有 Cloudflare Workers 信令与 WSS 中继（或 WebRTC DataChannel 桥接），使用浏览器原生 `WebCodecs` 解码 H.264/H.265 + `Canvas/WebGPU` 渲染，实现临时借用他人电脑或平板浏览器即可快速操控，同时保持端到端加密。

---

## 推荐推进顺序

```mermaid
flowchart LR
    P1A["v0.2 Windows MFT 硬编"] --> P2A["v0.3 托盘常驻 + 开机自启"]
    P1B["v0.2 光标同步 + IME"] --> P2B["v0.3 断线自动重连"]
    P1C["v0.2 文件管理目录递归"] --> P2C["v0.3 地址簿 + 在线态"]
    P2A --> P3A["v0.4 隐私防窥 + 多屏分窗"]
    P2B --> P3B["v0.4 只读 + 截屏录屏 + 自动更新"]
    P3A --> P4["v0.5+ 虚拟屏 / Linux / Web 端"]
    P3B --> P4
```

> **建议排期原则**：每个子特性拆分为独立分支与 PR，优先保证 `cargo test --workspace` 全部通过且 macOS（`arm64` + `x86_64`）/ Windows 双平台编译零警告。

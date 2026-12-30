import "./styles.css";
import {
  ANNOTATION_COLOR_PRESETS,
  AnnotationStore,
  DEFAULT_ANNOTATION_FADE_MS,
  DEFAULT_ANNOTATION_HOLD_MS,
  DEFAULT_ANNOTATION_STROKE_WIDTH,
  DEFAULT_ERASER_RADIUS,
  appendFreehandPoint,
  cloneAnnotationStroke,
  renderAnnotationsToCanvas,
  type AnnotationStroke,
  type AnnotationTool,
  type NormalizedPoint,
  type RgbaColor,
} from "./annotation";
import { attachCanvasInput, detectBrowserOs, mapClientCoordsToNormalized } from "./input";
import {
  EntangleWebSession,
  checkDeviceOnline,
  fetchLanDirectInfo,
  formatDeviceIdInput,
  isValidDeviceId,
  normalizeWorkerHttpUrl,
  type DisplayInfo,
  type LanDirectInfo,
  type QualityPreset,
} from "./session";
import {
  applyWebTheme,
  cycleWebThemeMode,
  loadWebThemeMode,
  saveWebThemeMode,
  subscribeSystemTheme,
  themeModeIconSvg,
  themeModeLabel,
  type WebThemeMode,
} from "./theme";

interface RecentDevice {
  deviceId: string;
  hostName: string;
  hostOs: string;
  lastConnectedAt: number;
}

const STORAGE_SERVER_URL = "entangle_web_server_url";
const STORAGE_AUTH_TOKEN = "entangle_web_auth_token";
const STORAGE_RECENT = "entangle_web_recent_devices";

function loadRecentDevices(): RecentDevice[] {
  try {
    const raw = localStorage.getItem(STORAGE_RECENT);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? (parsed as RecentDevice[]).slice(0, 6) : [];
  } catch {
    return [];
  }
}

function saveRecentDevice(entry: RecentDevice): void {
  const existing = loadRecentDevices().filter((d) => d.deviceId !== entry.deviceId);
  existing.unshift(entry);
  localStorage.setItem(STORAGE_RECENT, JSON.stringify(existing.slice(0, 6)));
}

function escapeHtml(s: string): string {
  return s
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

class EntangleWebApp {
  private root: HTMLElement;
  private themeMode: WebThemeMode;
  private serverUrl: string;
  private authToken: string;
  private targetDeviceId = "";
  private pinOrPassword = "";
  private lanDirectInfo: LanDirectInfo | null = null;
  private connectMode: "lan" | "wan" = "wan";
  private showAdvanced = false;
  private connecting = false;
  private connectPhase = "";
  private connectError = "";
  private onlineBadge: { state: "idle" | "checking" | "online" | "offline"; text: string } = {
    state: "idle",
    text: "输入设备码可检测在线状态",
  };

  // Active session state
  private detachInput: (() => void) | null = null;
  private detachAnnotation: (() => void) | null = null;
  private resizeObserver: ResizeObserver | null = null;
  private hostName = "";
  private hostOs = "";
  private displays: DisplayInfo[] = [];
  private activeDisplayId = 1;
  private quality: QualityPreset = "auto";
  private maxFpsCap: number | null = null;
  private scaleMode: "fit" | "actual" = "fit";
  private keyMapMode: "smart" | "raw" = "smart";
  private viewOnly = false;
  private toolbarPinned = true;
  private toolbarVisible = true;
  private activeModal: "none" | "clipboard" | "shortcuts" = "none";
  private remoteClipboardText = "";
  private toastText = "";
  private toastTimer: number | null = null;

  // Screen annotation state
  private annotationMode = false;
  private annotationTool: AnnotationTool = "ellipse";
  private annotationColor: RgbaColor = [...ANNOTATION_COLOR_PRESETS[0].rgba] as RgbaColor;
  private annotationStore = new AnnotationStore();
  private nextAnnotationId = 1;
  private activeDragStroke: AnnotationStroke | null = null;
  private activeDragPointerId: number | null = null;
  private lastEraserPoint: NormalizedPoint | null = null;
  private lastAnnotationSendMs = 0;
  private annotationRafId: number | null = null;
  private remoteCanvas: HTMLCanvasElement | null = null;
  private annotationCanvas: HTMLCanvasElement | null = null;

  constructor(root: HTMLElement) {
    this.root = root;
    this.themeMode = loadWebThemeMode();
    applyWebTheme(this.themeMode);
    subscribeSystemTheme(() => {
      if (this.themeMode === "system") {
        applyWebTheme(this.themeMode);
      }
    });
    const savedUrl = localStorage.getItem(STORAGE_SERVER_URL);
    this.serverUrl = savedUrl ?? window.location.origin;
    this.authToken = localStorage.getItem(STORAGE_AUTH_TOKEN) ?? "";
    const recent = loadRecentDevices();
    if (recent.length > 0) {
      this.targetDeviceId = recent[0].deviceId;
    }
    this.renderConnectView();
    void this.detectLanDirectHost();
  }

  private async detectLanDirectHost(): Promise<void> {
    const info = await fetchLanDirectInfo();
    if (!info) return;
    this.lanDirectInfo = info;
    this.connectMode = "lan";
    this.onlineBadge = info.host_enabled
      ? { state: "online", text: "局域网直连就绪" }
      : { state: "offline", text: "被控端已暂停接入" };
    if (!this.connecting && !this.detachInput) {
      this.renderConnectView();
    }
  }

  private toggleTheme(): void {
    this.themeMode = cycleWebThemeMode(this.themeMode);
    saveWebThemeMode(this.themeMode);
    applyWebTheme(this.themeMode);
    this.syncThemeToggleUi();
  }

  private syncThemeToggleUi(): void {
    const label = themeModeLabel(this.themeMode);
    const icon = themeModeIconSvg(this.themeMode);
    const connectBtn = this.root.querySelector<HTMLButtonElement>("#btn-connect-theme");
    if (connectBtn) {
      connectBtn.innerHTML = `${icon}<span>${escapeHtml(label)}</span>`;
      connectBtn.title = `外观主题：${label}（点击切换）`;
    }
    const tbBtn = this.root.querySelector<HTMLButtonElement>("#btn-theme");
    if (tbBtn) {
      tbBtn.innerHTML = `${icon}<span>${escapeHtml(label)}</span>`;
      tbBtn.title = `外观主题：${label}（点击切换）`;
    }
  }

  private renderConnectView(): void {
    const recent = loadRecentDevices();
    const recentHtml =
      recent.length > 0
        ? `
        <div class="recent-section">
          <div class="section-label">最近连接</div>
          <div class="recent-list">
            ${recent
              .map(
                (r) => `
              <button class="recent-item" data-pick-device="${escapeHtml(r.deviceId)}">
                <div>
                  <div class="recent-name">${escapeHtml(r.hostName)}</div>
                  <div class="recent-meta">${escapeHtml(r.deviceId)} · ${escapeHtml(r.hostOs)}</div>
                </div>
                <span style="color: var(--accent); font-size: 12px;">填入 →</span>
              </button>
            `,
              )
              .join("")}
          </div>
        </div>`
        : "";

    const badgeClass =
      this.onlineBadge.state === "online"
        ? "status-chip online"
        : this.onlineBadge.state === "offline"
          ? "status-chip offline"
          : "status-chip";

    const isLanMode = this.connectMode === "lan" && this.lanDirectInfo !== null;
    const lanInfo = this.lanDirectInfo;

    const modeSwitcherHtml = lanInfo
      ? `
      <div class="input-row" style="background: var(--bg-base); padding: 4px; border-radius: 10px; border: 1px solid var(--border-subtle);">
        <button type="button" class="btn ${isLanMode ? "btn-primary" : "btn-secondary"}" style="flex:1; padding: 7px 10px; font-size: 12.5px;" id="mode-lan">局域网直连</button>
        <button type="button" class="btn ${!isLanMode ? "btn-primary" : "btn-secondary"}" style="flex:1; padding: 7px 10px; font-size: 12.5px;" id="mode-wan">公网信令模式</button>
      </div>`
      : "";

    const targetSectionHtml = isLanMode && lanInfo
      ? `
      <div class="advanced-box" style="gap: 6px;">
        <div style="font-size: 11.5px; color: var(--text-muted);">当前直连局域网主机（零中继 · 内网低延迟）</div>
        <div style="font-size: 15px; font-weight: 650; color: var(--text-primary);">${escapeHtml(lanInfo.device_name)}</div>
        <div style="font-size: 12px; font-family: var(--font-mono); color: var(--accent);">${escapeHtml(lanInfo.device_id)} · ${escapeHtml(lanInfo.os)}</div>
      </div>`
      : `
      <div class="field">
        <div class="field-label-row">
          <label for="device-id">目标设备码</label>
        </div>
        <div class="input-row">
          <input
            id="device-id"
            class="input mono"
            type="text"
            placeholder="ENT-482-917-305"
            autocomplete="off"
            value="${escapeHtml(this.targetDeviceId)}"
            ${this.connecting ? "disabled" : ""}
          />
          <button type="button" class="btn btn-secondary" id="check-online-btn" ${this.connecting ? "disabled" : ""}>
            检测在线
          </button>
        </div>
      </div>`;

    const wanAdvancedHtml = isLanMode
      ? ""
      : `
      <button type="button" class="advanced-toggle" id="toggle-advanced">
        ${this.showAdvanced ? "▾ 隐藏信令服务器设置" : "▸ 信令服务器与访问令牌设置"}
      </button>

      ${
        this.showAdvanced
          ? `
        <div class="advanced-box">
          <div class="field">
            <label for="server-url">Cloudflare Worker 信令地址</label>
            <input
              id="server-url"
              class="input"
              type="url"
              placeholder="https://computer-entangle-signaling.xxx.workers.dev"
              value="${escapeHtml(this.serverUrl)}"
              ${this.connecting ? "disabled" : ""}
            />
          </div>
          <div class="field">
            <label for="auth-token">信令访问令牌（SIGNALING_TOKEN，可选）</label>
            <input
              id="auth-token"
              class="input mono"
              type="password"
              placeholder="未配置可留空"
              value="${escapeHtml(this.authToken)}"
              ${this.connecting ? "disabled" : ""}
            />
          </div>
        </div>`
          : ""
      }`;

    this.root.innerHTML = `
      <div class="connect-shell">
        <div class="connect-layout">
          <section class="brand-pane">
            <div class="brand-header">
              <div class="brand-mark">
                <div class="brand-icon" aria-hidden="true">
                  <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                    <rect x="2" y="3" width="20" height="14" rx="3"></rect>
                    <path d="M8 21h8"></path>
                    <path d="M12 17v4"></path>
                    <circle cx="12" cy="10" r="2.5"></circle>
                  </svg>
                </div>
                <div>
                  <div class="brand-title">Computer Entangle</div>
                  <div class="brand-subtitle">Web 免安装主控端 · Zero-Install Controller</div>
                </div>
              </div>
              <button
                type="button"
                class="theme-toggle"
                id="btn-connect-theme"
                title="外观主题：${escapeHtml(themeModeLabel(this.themeMode))}（点击切换）"
              >
                ${themeModeIconSvg(this.themeMode)}<span>${escapeHtml(themeModeLabel(this.themeMode))}</span>
              </button>
            </div>

            <h1 class="hero-headline">${isLanMode ? "局域网直连，打开浏览器即刻低延迟远控" : "打开浏览器，即刻安全操控你的远程桌面"}</h1>
            <p class="hero-desc">
              ${
                isLanMode
                  ? "当前已直连本局域网被控端内置 HTTPS/WSS 服务，视频与输入全程走内网链路、零公网中继，依然保持端到端加密与硬件级 WebCodecs 解码。"
                  : "无需安装任何客户端。通过现有 Cloudflare Workers 信令与加密中继，端到端加密直连你的 macOS / Windows 主机，硬件级 WebCodecs 流畅解码渲染。"
              }
            </p>

            <div class="security-pills">
              <span class="pill"><span class="pill-dot"></span>ECDH P-256 + AES-256-GCM</span>
              <span class="pill">Ed25519 主机签名验真</span>
              <span class="pill">${isLanMode ? "局域网直连 · 零中继" : "WebCodecs H.264 硬件解码"}</span>
            </div>

            ${!isLanMode ? recentHtml : ""}
          </section>

          <form class="connect-card" id="connect-form">
            <div class="card-header">
              <h2 class="card-title">${isLanMode ? "局域网 Web 直连" : "连接远程主机"}</h2>
              <span class="${badgeClass}" id="online-badge">${escapeHtml(this.onlineBadge.text)}</span>
            </div>

            ${modeSwitcherHtml}
            ${targetSectionHtml}

            <div class="field">
              <label for="pin-input">6 位动态连接码或固定访问密码</label>
              <input
                id="pin-input"
                class="input mono"
                type="password"
                placeholder="输入被控端连接码或访问密码"
                autocomplete="current-password"
                value="${escapeHtml(this.pinOrPassword)}"
                ${this.connecting ? "disabled" : ""}
              />
            </div>

            ${wanAdvancedHtml}

            ${this.connectError ? `<div class="alert alert-error">${escapeHtml(this.connectError)}</div>` : ""}
            ${this.connecting ? `<div class="alert alert-info" id="connect-phase">${escapeHtml(this.connectPhase || "正在建立连接...")}</div>` : ""}

            <button type="submit" class="btn btn-primary" ${this.connecting ? "disabled" : ""}>
              ${this.connecting ? "连接中..." : isLanMode ? "发起局域网加密控制" : "发起加密远程控制"}
            </button>
          </form>
        </div>
      </div>
    `;

    const form = this.root.querySelector<HTMLFormElement>("#connect-form");
    const deviceInput = this.root.querySelector<HTMLInputElement>("#device-id");
    const pinInput = this.root.querySelector<HTMLInputElement>("#pin-input");
    const serverInput = this.root.querySelector<HTMLInputElement>("#server-url");
    const tokenInput = this.root.querySelector<HTMLInputElement>("#auth-token");
    const checkBtn = this.root.querySelector<HTMLButtonElement>("#check-online-btn");
    const advBtn = this.root.querySelector<HTMLButtonElement>("#toggle-advanced");

    deviceInput?.addEventListener("input", () => {
      const formatted = formatDeviceIdInput(deviceInput.value);
      deviceInput.value = formatted;
      this.targetDeviceId = formatted;
    });

    pinInput?.addEventListener("input", () => {
      this.pinOrPassword = pinInput.value;
    });

    serverInput?.addEventListener("input", () => {
      this.serverUrl = serverInput.value;
      localStorage.setItem(STORAGE_SERVER_URL, this.serverUrl);
    });

    tokenInput?.addEventListener("input", () => {
      this.authToken = tokenInput.value;
      localStorage.setItem(STORAGE_AUTH_TOKEN, this.authToken);
    });

    advBtn?.addEventListener("click", () => {
      this.showAdvanced = !this.showAdvanced;
      this.renderConnectView();
    });

    this.root.querySelector("#btn-connect-theme")?.addEventListener("click", () => {
      this.toggleTheme();
    });

    this.root.querySelector("#mode-lan")?.addEventListener("click", () => {
      this.connectMode = "lan";
      this.connectError = "";
      this.renderConnectView();
    });

    this.root.querySelector("#mode-wan")?.addEventListener("click", () => {
      this.connectMode = "wan";
      this.connectError = "";
      this.renderConnectView();
    });

    checkBtn?.addEventListener("click", () => {
      void this.handleCheckOnline();
    });

    this.root.querySelectorAll<HTMLButtonElement>("[data-pick-device]").forEach((btn) => {
      btn.addEventListener("click", () => {
        this.targetDeviceId = btn.dataset.pickDevice ?? "";
        this.connectError = "";
        this.renderConnectView();
        void this.handleCheckOnline();
      });
    });

    form?.addEventListener("submit", (e) => {
      e.preventDefault();
      void this.handleConnect();
    });
  }

  private async handleCheckOnline(): Promise<void> {
    if (!isValidDeviceId(this.targetDeviceId)) {
      this.onlineBadge = { state: "offline", text: "设备码格式无效" };
      this.renderConnectView();
      return;
    }
    this.onlineBadge = { state: "checking", text: "检测中..." };
    this.renderConnectView();
    try {
      const res = await checkDeviceOnline(this.serverUrl, this.authToken, this.targetDeviceId);
      if (res.error) {
        this.onlineBadge = { state: "offline", text: res.error };
      } else if (res.online) {
        this.onlineBadge = { state: "online", text: "公网在线" };
      } else {
        this.onlineBadge = { state: "offline", text: "设备离线" };
      }
    } catch {
      this.onlineBadge = { state: "offline", text: "无法访问信令服务" };
    }
    this.renderConnectView();
  }

  private async handleConnect(): Promise<void> {
    if (this.connecting) return;
    this.connectError = "";
    this.connecting = true;
    this.connectPhase = "初始化端到端加密会话...";
    this.renderConnectView();

    const isLanMode = this.connectMode === "lan" && this.lanDirectInfo !== null;
    if (!isLanMode) {
      // Persist normalized server settings in WAN mode
      try {
        const norm = normalizeWorkerHttpUrl(this.serverUrl);
        this.serverUrl = norm;
        localStorage.setItem(STORAGE_SERVER_URL, norm);
        localStorage.setItem(STORAGE_AUTH_TOKEN, this.authToken);
      } catch {
        this.connecting = false;
        this.connectError = "信令服务器 URL 格式无效";
        this.renderConnectView();
        return;
      }
    }

    // Create offscreen canvas that will be mounted into the session view upon auth success
    const canvas = document.createElement("canvas");
    canvas.className = "remote-canvas";
    canvas.tabIndex = 0;

    const session = new EntangleWebSession(canvas, {
      onPhaseChange: (phase) => {
        this.connectPhase = phase;
        const el = this.root.querySelector("#connect-phase");
        if (el) el.textContent = phase;
      },
      onConnected: (info) => {
        this.connecting = false;
        this.hostName = info.hostName;
        this.hostOs = info.hostOs;
        this.displays = info.displays;
        const primary = info.displays.find((d) => d.is_primary) ?? info.displays[0];
        this.activeDisplayId = primary?.id ?? 1;
        this.quality = "auto";
        this.viewOnly = false;
        this.activeModal = "none";
        this.annotationMode = false;
        this.annotationStore.clearAll();
        this.activeDragStroke = null;
        this.activeDragPointerId = null;
        this.lastEraserPoint = null;

        saveRecentDevice({
          deviceId: info.hostDeviceId,
          hostName: info.hostName,
          hostOs: info.hostOs,
          lastConnectedAt: Date.now(),
        });

        this.mountSessionView(canvas, session);
        session.selectDisplay(this.activeDisplayId, this.quality, "h264", this.maxFpsCap);
        this.sendCurrentViewport(session);
        this.showToast(
          info.signatureStatus === "verified"
            ? `已通过 Ed25519 验真并建立端到端加密连接`
            : `已建立端到端加密连接（AES-256-GCM）`,
        );
      },
      onDisplaysUpdated: (displays) => {
        this.displays = displays;
        this.refreshDisplaySelector();
      },
      onCursorUpdate: (visible, cssCursor) => {
        canvas.style.cursor = visible ? cssCursor : "none";
      },
      onRemoteClipboard: (text) => {
        this.remoteClipboardText = text;
        if (navigator.clipboard?.writeText) {
          navigator.clipboard.writeText(text).catch(() => {
            // Browser may require user gesture; text remains available in Clipboard modal
          });
        }
        this.showToast("收到远端剪贴板文本（可点击「剪贴板」查看或直接粘贴）");
      },
      onTelemetry: (stats) => {
        const hud = this.root.querySelector("#hud-metrics");
        if (hud) {
          const res = stats.width > 0 ? `${stats.width}×${stats.height} · ` : "";
          const mbps = (stats.kbps / 1000).toFixed(1);
          hud.textContent = `${res}${stats.rttMs}ms · ${stats.fps.toFixed(0)}fps · ${mbps}M · E2EE`;
        }
      },
      onDisconnected: (reason) => {
        this.teardownSessionView();
        this.connecting = false;
        this.connectError = reason === "用户主动断开" ? "" : reason;
        this.renderConnectView();
      },
    });

    try {
      if (isLanMode && this.lanDirectInfo) {
        await session.connectLanDirect({
          expectedHostDeviceId: this.lanDirectInfo.device_id,
          pinOrPassword: this.pinOrPassword,
          controllerName: `Web LAN (${detectBrowserOs()})`,
          canvas,
        });
      } else {
        await session.connect({
          serverUrl: this.serverUrl,
          authToken: this.authToken,
          targetDeviceId: this.targetDeviceId,
          pinOrPassword: this.pinOrPassword,
          controllerName: `Web (${detectBrowserOs()})`,
          canvas,
        });
      }
    } catch (err) {
      this.connecting = false;
      this.connectError = err instanceof Error ? err.message : String(err);
      this.renderConnectView();
    }
  }

  private mountSessionView(canvas: HTMLCanvasElement, session: EntangleWebSession): void {
    this.root.innerHTML = `
      <div class="viewer-shell" id="viewer-shell">
        <div class="toolbar-reveal-zone" id="toolbar-reveal"></div>
        <header class="toolbar" id="viewer-toolbar">
          <div class="host-badge" title="远端系统：${escapeHtml(this.hostOs)}">
            <span class="pill-dot"></span>
            <span>${escapeHtml(this.hostName)}</span>
          </div>
          <span class="hud-metrics" id="hud-metrics">同步画面中...</span>
          <span class="toolbar-divider"></span>

          <select class="tb-select" id="display-select" title="切换远端显示器"></select>
          <select class="tb-select" id="quality-select" title="画质与码率档位">
            <option value="auto">画质: 自动</option>
            <option value="ultra">画质: 超清原画</option>
            <option value="balanced">画质: 流畅均衡</option>
            <option value="low_latency">画质: 极速低延迟</option>
          </select>
          <select class="tb-select" id="fps-select" title="最高帧率上限（降低帧率可同步节省带宽）">
            <option value="auto">帧率: 自动</option>
            <option value="60">帧率: ≤ 60 fps</option>
            <option value="30">帧率: ≤ 30 fps</option>
            <option value="20">帧率: ≤ 20 fps</option>
            <option value="15">帧率: ≤ 15 fps</option>
          </select>

          <button class="tb-btn" id="btn-scale" title="切换窗口适配 / 1:1 原画">适配窗口</button>
          <button class="tb-btn active" id="btn-keymap" title="macOS 与 Windows 自动互换 Cmd/Ctrl">智能 Cmd↔Ctrl</button>
          <button class="tb-btn" id="btn-viewonly" title="仅观看，拦截本地键鼠发送">仅观看</button>
          <button class="tb-btn" id="btn-annotate" title="在远端屏幕上绘制持久标注（红圈 / 箭头 / 画笔 / 橡皮擦 / 一键清除）">标注</button>
          <button class="tb-btn" id="btn-shortcuts" title="发送远端系统组合键">快捷组合键</button>
          <button class="tb-btn" id="btn-clipboard" title="收发双向文本剪贴板">剪贴板</button>
          <button class="tb-btn" id="btn-screenshot" title="保存当前远端原画截图">截屏</button>
          <button class="tb-btn" id="btn-fullscreen" title="全屏显示">全屏</button>
          <button
            class="tb-btn"
            id="btn-theme"
            title="外观主题：${escapeHtml(themeModeLabel(this.themeMode))}（点击切换）"
          >
            ${themeModeIconSvg(this.themeMode)}<span>${escapeHtml(themeModeLabel(this.themeMode))}</span>
          </button>
          <button class="tb-btn active" id="btn-pin" title="固定/自动隐藏工具栏">固定栏</button>
          <button class="tb-btn danger" id="btn-disconnect">断开</button>
        </header>

        <main class="stage fit" id="video-stage"></main>
        <div id="annotation-bar-root"></div>
        <input class="ime-proxy" id="ime-proxy" type="text" autocomplete="off" autocapitalize="off" spellcheck="false" />
        <div id="modal-root"></div>
        <div id="toast-root"></div>
      </div>
    `;

    const stage = this.root.querySelector<HTMLElement>("#video-stage")!;
    const imeInput = this.root.querySelector<HTMLInputElement>("#ime-proxy")!;
    const toolbar = this.root.querySelector<HTMLElement>("#viewer-toolbar")!;
    const revealZone = this.root.querySelector<HTMLElement>("#toolbar-reveal")!;
    const annotationCanvas = document.createElement("canvas");
    annotationCanvas.className = "annotation-canvas";
    this.remoteCanvas = canvas;
    this.annotationCanvas = annotationCanvas;
    stage.appendChild(canvas);
    stage.appendChild(annotationCanvas);

    this.refreshDisplaySelector();

    this.detachInput = attachCanvasInput(canvas, imeInput, {
      isViewOnly: () => this.viewOnly,
      isModalOpen: () => this.activeModal !== "none",
      isAnnotating: () => this.annotationMode,
      getKeyMapMode: () => this.keyMapMode,
      getActiveDisplayId: () => this.activeDisplayId,
      sendMouseMove: (displayId, nx, ny) =>
        session.sendControl({ type: "mouse_move", display_id: displayId, nx, ny }),
      sendMouseButton: (displayId, nx, ny, button, pressed) =>
        session.sendControl({ type: "mouse_button", display_id: displayId, nx, ny, button, pressed }),
      sendMouseWheel: (dx, dy) => session.sendControl({ type: "mouse_wheel", dx, dy }),
      sendSmoothScroll: (displayId, nx, ny, dx, dy, unit, phase) =>
        session.sendControl({
          type: "smooth_scroll",
          display_id: displayId,
          nx,
          ny,
          dx,
          dy,
          unit,
          phase,
        }),
      sendPinchGesture: (displayId, nx, ny, delta, phase) =>
        session.sendControl({
          type: "pinch_gesture",
          display_id: displayId,
          nx,
          ny,
          delta,
          phase,
        }),
      sendNavigateGesture: (displayId, nx, ny, direction) =>
        session.sendControl({
          type: "navigate_gesture",
          display_id: displayId,
          nx,
          ny,
          direction,
        }),
      sendKey: (code, pressed, mode) => session.sendControl({ type: "key", code, pressed, mode }),
      sendTextInput: (text) => session.sendControl({ type: "text_input", text }),
      sendReleaseAll: () => session.sendControl({ type: "release_all" }),
    });

    // ResizeObserver updates host target viewport dims cleanly and keeps annotation overlay aligned
    let resizeDebounce: number | null = null;
    this.resizeObserver = new ResizeObserver(() => {
      this.syncAnnotationOverlayGeometry();
      this.renderAnnotationFrame();
      if (resizeDebounce) clearTimeout(resizeDebounce);
      resizeDebounce = window.setTimeout(() => this.sendCurrentViewport(session), 250);
    });
    this.resizeObserver.observe(stage);
    this.resizeObserver.observe(canvas);

    this.detachAnnotation = this.attachAnnotationHandlers(annotationCanvas, canvas, session);

    // Auto-hide toolbar hover logic
    const setTbVisible = (vis: boolean) => {
      this.toolbarVisible = vis || this.toolbarPinned;
      toolbar.classList.toggle("hidden", !this.toolbarVisible);
    };
    revealZone.addEventListener("mouseenter", () => setTbVisible(true));
    toolbar.addEventListener("mouseleave", () => {
      if (!this.toolbarPinned) setTbVisible(false);
    });

    // Wire controls
    const dispSel = this.root.querySelector<HTMLSelectElement>("#display-select")!;
    dispSel.addEventListener("change", () => {
      this.finishActiveAnnotationStroke(session, null);
      this.activeDisplayId = Number(dispSel.value);
      session.selectDisplay(this.activeDisplayId, this.quality, "h264", this.maxFpsCap);
      this.renderAnnotationFrame();
      this.showToast(`已切换至显示器 #${this.activeDisplayId}`);
    });

    const qualSel = this.root.querySelector<HTMLSelectElement>("#quality-select")!;
    qualSel.value = this.quality;
    qualSel.addEventListener("change", () => {
      this.quality = qualSel.value as QualityPreset;
      session.selectDisplay(this.activeDisplayId, this.quality, "h264", this.maxFpsCap);
    });

    const fpsSel = this.root.querySelector<HTMLSelectElement>("#fps-select")!;
    fpsSel.value = this.maxFpsCap === null ? "auto" : String(this.maxFpsCap);
    fpsSel.addEventListener("change", () => {
      const val = fpsSel.value;
      this.maxFpsCap = val === "auto" ? null : Number(val);
      session.setMaxFps(this.maxFpsCap);
      this.showToast(
        this.maxFpsCap === null
          ? "最高帧率已恢复为自动"
          : `最高帧率已设为 ${this.maxFpsCap} fps（已同步降码率省流）`,
      );
    });

    const btnScale = this.root.querySelector<HTMLButtonElement>("#btn-scale")!;
    btnScale.addEventListener("click", () => {
      this.scaleMode = this.scaleMode === "fit" ? "actual" : "fit";
      stage.classList.toggle("fit", this.scaleMode === "fit");
      btnScale.textContent = this.scaleMode === "fit" ? "适配窗口" : "1:1 原画";
      btnScale.classList.toggle("active", this.scaleMode === "actual");
      requestAnimationFrame(() => {
        this.syncAnnotationOverlayGeometry();
        this.renderAnnotationFrame();
      });
    });

    const btnKeymap = this.root.querySelector<HTMLButtonElement>("#btn-keymap")!;
    btnKeymap.addEventListener("click", () => {
      this.keyMapMode = this.keyMapMode === "smart" ? "raw" : "smart";
      btnKeymap.textContent = this.keyMapMode === "smart" ? "智能 Cmd↔Ctrl" : "原样键位";
      btnKeymap.classList.toggle("active", this.keyMapMode === "smart");
    });

    const btnViewOnly = this.root.querySelector<HTMLButtonElement>("#btn-viewonly")!;
    btnViewOnly.addEventListener("click", () => {
      this.viewOnly = !this.viewOnly;
      btnViewOnly.classList.toggle("active", this.viewOnly);
      btnViewOnly.textContent = this.viewOnly ? "仅观看中" : "仅观看";
      if (this.viewOnly) {
        session.sendControl({ type: "release_all" });
      }
      this.showToast(this.viewOnly ? "已切换为只读观摩模式" : "已恢复键鼠控制");
    });

    this.root.querySelector("#btn-annotate")?.addEventListener("click", () => {
      this.setAnnotationMode(!this.annotationMode, session);
    });

    this.root.querySelector("#btn-shortcuts")?.addEventListener("click", () => {
      if (this.annotationMode) {
        this.setAnnotationMode(false, session);
      }
      this.activeModal = this.activeModal === "shortcuts" ? "none" : "shortcuts";
      this.renderSessionModal(session);
    });

    this.root.querySelector("#btn-clipboard")?.addEventListener("click", () => {
      if (this.annotationMode) {
        this.setAnnotationMode(false, session);
      }
      this.activeModal = this.activeModal === "clipboard" ? "none" : "clipboard";
      this.renderSessionModal(session);
    });

    this.root.querySelector("#btn-screenshot")?.addEventListener("click", () => {
      const dataUrl = session.captureScreenshotDataUrl();
      if (!dataUrl) {
        this.showToast("尚未收到可截取的画面帧");
        return;
      }
      const a = document.createElement("a");
      a.href = dataUrl;
      a.download = `entangle-${this.hostName || "remote"}-${Date.now()}.png`;
      a.click();
      this.showToast("已保存远端原画截图 PNG");
    });

    this.root.querySelector("#btn-fullscreen")?.addEventListener("click", () => {
      const shell = this.root.querySelector<HTMLElement>("#viewer-shell");
      if (!document.fullscreenElement) {
        shell?.requestFullscreen?.().catch(() => {});
      } else {
        document.exitFullscreen?.().catch(() => {});
      }
    });

    this.root.querySelector("#btn-theme")?.addEventListener("click", () => {
      this.toggleTheme();
      this.showToast(`外观主题已切换为「${themeModeLabel(this.themeMode)}」`);
    });

    const btnPin = this.root.querySelector<HTMLButtonElement>("#btn-pin")!;
    btnPin.addEventListener("click", () => {
      this.toolbarPinned = !this.toolbarPinned;
      btnPin.classList.toggle("active", this.toolbarPinned);
      btnPin.textContent = this.toolbarPinned ? "固定栏" : "自动隐藏";
      setTbVisible(this.toolbarPinned);
    });

    this.root.querySelector("#btn-disconnect")?.addEventListener("click", () => {
      session.disconnect("用户主动断开");
    });

    imeInput.focus({ preventScroll: true });
  }

  private refreshDisplaySelector(): void {
    const sel = this.root.querySelector<HTMLSelectElement>("#display-select");
    if (!sel) return;
    sel.innerHTML = this.displays
      .map(
        (d, idx) =>
          `<option value="${d.id}" ${d.id === this.activeDisplayId ? "selected" : ""}>屏${idx + 1} (${d.width}×${d.height})</option>`,
      )
      .join("");
    sel.style.display = this.displays.length > 1 ? "inline-flex" : "none";
  }

  private renderSessionModal(session: EntangleWebSession): void {
    const modalRoot = this.root.querySelector<HTMLElement>("#modal-root");
    if (!modalRoot) return;

    if (this.activeModal === "none") {
      modalRoot.innerHTML = "";
      return;
    }

    if (this.activeModal === "clipboard") {
      modalRoot.innerHTML = `
        <div class="modal-backdrop" id="modal-backdrop">
          <div class="modal-card">
            <div class="modal-header">
              <strong>双向文本剪贴板</strong>
              <button class="tb-btn" id="modal-close">关闭</button>
            </div>
            <textarea class="modal-textarea" id="cb-text" placeholder="在此粘贴要发送到远端的文本，或复制远端同步来的文本...">${escapeHtml(this.remoteClipboardText)}</textarea>
            <div class="modal-actions">
              <button class="btn btn-secondary" id="cb-copy-local">复制到本机</button>
              <button class="btn btn-primary" style="width:auto;" id="cb-send-remote">发送到远端</button>
            </div>
          </div>
        </div>
      `;
      modalRoot.querySelector("#cb-copy-local")?.addEventListener("click", () => {
        const val = modalRoot.querySelector<HTMLTextAreaElement>("#cb-text")?.value ?? "";
        navigator.clipboard?.writeText(val).then(
          () => this.showToast("已复制到本机剪贴板"),
          () => this.showToast("请手动按 Cmd+C / Ctrl+C 复制"),
        );
      });
      modalRoot.querySelector("#cb-send-remote")?.addEventListener("click", () => {
        const val = modalRoot.querySelector<HTMLTextAreaElement>("#cb-text")?.value ?? "";
        this.remoteClipboardText = val;
        session.sendClipboardText(val);
        this.activeModal = "none";
        this.renderSessionModal(session);
        this.showToast("已推送到远端剪贴板");
      });
    } else if (this.activeModal === "shortcuts") {
      modalRoot.innerHTML = `
        <div class="modal-backdrop" id="modal-backdrop">
          <div class="modal-card">
            <div class="modal-header">
              <strong>发送远端系统组合键</strong>
              <button class="tb-btn" id="modal-close">关闭</button>
            </div>
            <div class="shortcut-grid">
              <button class="btn btn-secondary" data-combo="spotlight_or_start">Spotlight / 开始菜单</button>
              <button class="btn btn-secondary" data-combo="task_switch">应用切换 (Cmd/Alt+Tab)</button>
              <button class="btn btn-secondary" data-combo="lock_screen">锁定远端屏幕</button>
              <button class="btn btn-danger" data-combo="ctrl_alt_del">Ctrl + Alt + Del</button>
            </div>
          </div>
        </div>
      `;
      modalRoot.querySelectorAll<HTMLButtonElement>("[data-combo]").forEach((btn) => {
        btn.addEventListener("click", () => {
          const combo = btn.dataset.combo as
            | "ctrl_alt_del"
            | "lock_screen"
            | "spotlight_or_start"
            | "task_switch";
          session.sendSpecialCombo(combo);
          this.activeModal = "none";
          this.renderSessionModal(session);
          this.showToast(`已发送组合键：${btn.textContent}`);
        });
      });
    }

    modalRoot.querySelector("#modal-close")?.addEventListener("click", () => {
      this.activeModal = "none";
      this.renderSessionModal(session);
    });
    modalRoot.querySelector("#modal-backdrop")?.addEventListener("click", (e) => {
      if (e.target === e.currentTarget) {
        this.activeModal = "none";
        this.renderSessionModal(session);
      }
    });
  }

  private setAnnotationMode(enabled: boolean, session: EntangleWebSession): void {
    if (this.annotationMode === enabled) return;
    this.annotationMode = enabled;

    const shell = this.root.querySelector<HTMLElement>("#viewer-shell");
    const btn = this.root.querySelector<HTMLButtonElement>("#btn-annotate");
    const imeInput = this.root.querySelector<HTMLInputElement>("#ime-proxy");

    shell?.classList.toggle("annotating", enabled);
    btn?.classList.toggle("annot-active", enabled);
    if (btn) {
      btn.textContent = enabled ? "标注中" : "标注";
    }
    this.annotationCanvas?.classList.toggle("active", enabled);
    this.annotationCanvas?.classList.toggle("eraser", enabled && this.annotationTool === "eraser");

    if (enabled) {
      if (this.activeModal !== "none") {
        this.activeModal = "none";
        this.renderSessionModal(session);
      }
      session.sendControl({ type: "release_all" });
      this.syncAnnotationOverlayGeometry();
      this.renderAnnotationBar(session);
      this.showToast("已进入屏幕标注模式（支持持久标注、橡皮擦与一键清除，按 Esc 退出）");
    } else {
      this.finishActiveAnnotationStroke(session, null);
      this.lastEraserPoint = null;
      this.renderAnnotationBar(session);
      imeInput?.focus({ preventScroll: true });
    }
  }

  private renderAnnotationBar(session: EntangleWebSession): void {
    const barRoot = this.root.querySelector<HTMLElement>("#annotation-bar-root");
    if (!barRoot) return;
    if (!this.annotationMode) {
      barRoot.innerHTML = "";
      return;
    }

    const isColorActive = (rgba: readonly [number, number, number, number]) =>
      rgba[0] === this.annotationColor[0] &&
      rgba[1] === this.annotationColor[1] &&
      rgba[2] === this.annotationColor[2];

    const swatchesHtml = ANNOTATION_COLOR_PRESETS.map(
      (preset, idx) => `
        <button
          type="button"
          class="annotation-swatch ${isColorActive(preset.rgba) ? "active" : ""}"
          data-annot-color="${idx}"
          title="${escapeHtml(preset.label)}"
          aria-label="${escapeHtml(preset.label)}"
        >
          <span class="annotation-swatch-dot" style="background: ${preset.hex};"></span>
        </button>
      `,
    ).join("");

    barRoot.innerHTML = `
      <div class="annotation-bar-wrap">
        <div class="annotation-bar">
          <span class="annotation-title">
            <span class="annotation-live-dot"></span>
            <span>屏幕批注</span>
          </span>
          <button
            type="button"
            class="tb-btn ${this.annotationTool === "ellipse" ? "active" : ""}"
            data-annot-tool="ellipse"
            title="红圈 / 椭圆标注"
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2">
              <circle cx="12" cy="12" r="9"></circle>
            </svg>
            <span>红圈</span>
          </button>
          <button
            type="button"
            class="tb-btn ${this.annotationTool === "arrow" ? "active" : ""}"
            data-annot-tool="arrow"
            title="方向箭头标注"
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
              <path d="M7 17L17 7"></path>
              <path d="M7 7h10v10"></path>
            </svg>
            <span>箭头</span>
          </button>
          <button
            type="button"
            class="tb-btn ${this.annotationTool === "freehand" ? "active" : ""}"
            data-annot-tool="freehand"
            title="自由画笔标注"
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
              <path d="M12 20h9"></path>
              <path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z"></path>
            </svg>
            <span>画笔</span>
          </button>
          <button
            type="button"
            class="tb-btn ${this.annotationTool === "eraser" ? "active" : ""}"
            data-annot-tool="eraser"
            title="橡皮擦：点击或滑过标注即可局部擦除"
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
              <path d="m7 21-4.3-4.3c-1-1-1-2.5 0-3.4l9.6-9.6c1-1 2.5-1 3.4 0l5.6 5.6c1 1 1 2.5 0 3.4L13 21"></path>
              <path d="M22 21H7"></path>
              <path d="m5 11 9 9"></path>
            </svg>
            <span>橡皮擦</span>
          </button>
          <span class="toolbar-divider"></span>
          <div class="annotation-swatches">${swatchesHtml}</div>
          <span class="toolbar-divider"></span>
          <button type="button" class="tb-btn" id="btn-annot-clear" title="清除所有标注内容">
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
              <polyline points="3 6 5 6 21 6"></polyline>
              <path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6m3 0V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"></path>
            </svg>
            <span>清除</span>
          </button>
          <button type="button" class="tb-btn danger" id="btn-annot-exit" title="退出标注模式 (Esc)">退出 (Esc)</button>
        </div>
        <div class="annotation-hint">${
          this.annotationTool === "eraser"
            ? "按住并拖动滑过标注即可局部擦除 · 点击「清除」可清空全部标注"
            : "直接在画面上拖动绘制，双端持久同步 · 可用橡皮擦局部擦除或一键清除"
        }</div>
      </div>
    `;

    barRoot.querySelectorAll<HTMLButtonElement>("[data-annot-tool]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const tool = btn.dataset.annotTool as AnnotationTool | undefined;
        if (!tool) return;
        this.annotationTool = tool;
        this.lastEraserPoint = null;
        this.annotationCanvas?.classList.toggle("eraser", this.annotationMode && tool === "eraser");
        this.renderAnnotationBar(session);
      });
    });

    barRoot.querySelectorAll<HTMLButtonElement>("[data-annot-color]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const idx = Number(btn.dataset.annotColor);
        const preset = ANNOTATION_COLOR_PRESETS[idx];
        if (!preset) return;
        this.annotationColor = [...preset.rgba] as RgbaColor;
        this.renderAnnotationBar(session);
      });
    });

    barRoot.querySelector("#btn-annot-clear")?.addEventListener("click", () => {
      this.activeDragStroke = null;
      this.activeDragPointerId = null;
      this.lastEraserPoint = null;
      this.annotationStore.clearAll();
      session.sendAnnotationClear(null);
      this.renderAnnotationFrame();
    });

    barRoot.querySelector("#btn-annot-exit")?.addEventListener("click", () => {
      this.setAnnotationMode(false, session);
    });
  }

  private attachAnnotationHandlers(
    overlay: HTMLCanvasElement,
    videoCanvas: HTMLCanvasElement,
    session: EntangleWebSession,
  ): () => void {
    const getPoint = (clientX: number, clientY: number) => {
      const coords = mapClientCoordsToNormalized(
        clientX,
        clientY,
        videoCanvas.getBoundingClientRect(),
      );
      return coords ? { x: coords.nx, y: coords.ny } : null;
    };

    const getAspectRatio = () => {
      const w = videoCanvas.clientWidth || videoCanvas.width;
      const h = videoCanvas.clientHeight || videoCanvas.height;
      return w > 0 && h > 0 ? w / h : 16 / 9;
    };

    const eraseSegment = (from: NormalizedPoint, to: NormalizedPoint) => {
      const hitIds = this.annotationStore.hitTestIds(
        this.activeDisplayId,
        from,
        to,
        getAspectRatio(),
        DEFAULT_ERASER_RADIUS,
      );
      if (hitIds.length > 0) {
        this.annotationStore.erase(hitIds);
        session.sendAnnotationErase(hitIds);
        this.ensureAnnotationLoop();
      }
    };

    const onPointerDown = (e: PointerEvent) => {
      if (!this.annotationMode || this.activeModal !== "none") return;
      if (e.pointerType === "mouse" && e.button !== 0) return;
      e.preventDefault();
      e.stopPropagation();

      this.syncAnnotationOverlayGeometry();
      const pt = getPoint(e.clientX, e.clientY);
      if (!pt) return;

      if (this.annotationTool === "eraser") {
        this.activeDragStroke = null;
        this.activeDragPointerId = e.pointerId;
        this.lastEraserPoint = pt;
        overlay.setPointerCapture?.(e.pointerId);
        eraseSegment(pt, pt);
        return;
      }

      const id = this.nextAnnotationId;
      this.nextAnnotationId = this.nextAnnotationId >= Number.MAX_SAFE_INTEGER ? 1 : this.nextAnnotationId + 1;

      const shape =
        this.annotationTool === "ellipse"
          ? { kind: "ellipse" as const, start: pt, end: pt }
          : this.annotationTool === "arrow"
            ? { kind: "arrow" as const, start: pt, end: pt }
            : { kind: "freehand" as const, points: [pt] };

      const stroke: AnnotationStroke = {
        id,
        display_id: this.activeDisplayId,
        shape,
        color_rgba: [...this.annotationColor] as RgbaColor,
        stroke_width: DEFAULT_ANNOTATION_STROKE_WIDTH,
        in_progress: true,
        hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
        fade_ms: DEFAULT_ANNOTATION_FADE_MS,
      };

      this.activeDragStroke = stroke;
      this.activeDragPointerId = e.pointerId;
      this.lastAnnotationSendMs = performance.now();
      overlay.setPointerCapture?.(e.pointerId);

      this.annotationStore.upsert(stroke, this.lastAnnotationSendMs);
      session.sendAnnotationUpsert(cloneAnnotationStroke(stroke));
      this.ensureAnnotationLoop();
    };

    const onPointerMove = (e: PointerEvent) => {
      if (!this.annotationMode || e.pointerId !== this.activeDragPointerId) {
        return;
      }
      if (this.annotationTool === "eraser" && this.lastEraserPoint) {
        e.preventDefault();
        const pt = getPoint(e.clientX, e.clientY);
        if (!pt) return;
        const prev = this.lastEraserPoint;
        this.lastEraserPoint = pt;
        eraseSegment(prev, pt);
        return;
      }
      if (!this.activeDragStroke) {
        return;
      }
      e.preventDefault();
      const pt = getPoint(e.clientX, e.clientY);
      if (!pt) return;

      let changed = false;
      if (this.activeDragStroke.shape.kind === "ellipse" || this.activeDragStroke.shape.kind === "arrow") {
        this.activeDragStroke.shape.end = pt;
        changed = true;
      } else {
        changed = appendFreehandPoint(this.activeDragStroke.shape.points, pt);
      }

      if (!changed) return;

      const now = performance.now();
      this.annotationStore.upsert(this.activeDragStroke, now);
      this.ensureAnnotationLoop();

      // Throttle live drag sync to ~30Hz while keeping local rendering at 60fps
      if (now - this.lastAnnotationSendMs >= 32) {
        this.lastAnnotationSendMs = now;
        session.sendAnnotationUpsert(cloneAnnotationStroke(this.activeDragStroke));
      }
    };

    const onPointerUpOrCancel = (e: PointerEvent) => {
      if (e.pointerId !== this.activeDragPointerId) return;
      e.preventDefault();
      const pt = getPoint(e.clientX, e.clientY);
      if (this.annotationTool === "eraser") {
        const prev = this.lastEraserPoint;
        this.lastEraserPoint = null;
        this.activeDragPointerId = null;
        if (prev && pt) {
          eraseSegment(prev, pt);
        }
        return;
      }
      if (!this.activeDragStroke) return;
      this.finishActiveAnnotationStroke(session, pt);
    };

    const onContextMenu = (e: MouseEvent) => {
      e.preventDefault();
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (this.annotationMode && this.activeModal === "none" && e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        this.setAnnotationMode(false, session);
      }
    };

    overlay.addEventListener("pointerdown", onPointerDown);
    overlay.addEventListener("pointermove", onPointerMove);
    overlay.addEventListener("pointerup", onPointerUpOrCancel);
    overlay.addEventListener("pointercancel", onPointerUpOrCancel);
    overlay.addEventListener("contextmenu", onContextMenu);
    window.addEventListener("keydown", onKeyDown, true);

    return () => {
      overlay.removeEventListener("pointerdown", onPointerDown);
      overlay.removeEventListener("pointermove", onPointerMove);
      overlay.removeEventListener("pointerup", onPointerUpOrCancel);
      overlay.removeEventListener("pointercancel", onPointerUpOrCancel);
      overlay.removeEventListener("contextmenu", onContextMenu);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }

  private finishActiveAnnotationStroke(
    session: EntangleWebSession,
    endPoint: { x: number; y: number } | null,
  ): void {
    const stroke = this.activeDragStroke;
    this.activeDragStroke = null;
    this.activeDragPointerId = null;
    if (!stroke) return;

    if (endPoint) {
      if (stroke.shape.kind === "ellipse" || stroke.shape.kind === "arrow") {
        stroke.shape.end = endPoint;
      } else {
        appendFreehandPoint(stroke.shape.points, endPoint);
      }
    }
    stroke.in_progress = false;
    const now = performance.now();
    this.annotationStore.upsert(stroke, now);
    session.sendAnnotationUpsert(cloneAnnotationStroke(stroke));
    this.ensureAnnotationLoop();
  }

  private syncAnnotationOverlayGeometry(): void {
    const video = this.remoteCanvas;
    const overlay = this.annotationCanvas;
    if (!video || !overlay) return;
    const w = video.clientWidth;
    const h = video.clientHeight;
    if (w <= 0 || h <= 0) return;
    overlay.style.left = `${video.offsetLeft}px`;
    overlay.style.top = `${video.offsetTop}px`;
    overlay.style.width = `${w}px`;
    overlay.style.height = `${h}px`;
  }

  private renderAnnotationFrame(nowMs = performance.now()): boolean {
    const video = this.remoteCanvas;
    const overlay = this.annotationCanvas;
    if (!video || !overlay) return false;
    this.syncAnnotationOverlayGeometry();
    const stillActive = this.annotationStore.pruneExpired(nowMs);
    const active = this.annotationStore.activeForDisplay(this.activeDisplayId, nowMs);
    renderAnnotationsToCanvas(overlay, active, video.clientWidth, video.clientHeight);
    return stillActive;
  }

  private ensureAnnotationLoop(): void {
    // Persistent strokes (`hold_ms === 0`) do not need a continuous RAF animation loop:
    // render immediately and only keep RAF ticking if any legacy expiring strokes exist.
    this.renderAnnotationFrame(performance.now());
    if (!this.annotationStore.hasExpiringStrokes()) {
      return;
    }
    if (this.annotationRafId !== null) return;
    const tick = () => {
      this.annotationRafId = null;
      const stillActive = this.renderAnnotationFrame(performance.now());
      if (stillActive && this.annotationStore.hasExpiringStrokes()) {
        this.annotationRafId = requestAnimationFrame(tick);
      }
    };
    this.annotationRafId = requestAnimationFrame(tick);
  }

  private sendCurrentViewport(session: EntangleWebSession): void {
    const stage = this.root.querySelector<HTMLElement>("#video-stage");
    if (!stage) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const w = Math.max(640, Math.round(stage.clientWidth * dpr));
    const h = Math.max(360, Math.round(stage.clientHeight * dpr));
    session.updateViewport(w, h, dpr);
  }

  private showToast(msg: string): void {
    this.toastText = msg;
    const host = this.root.querySelector<HTMLElement>("#toast-root");
    if (!host) return;
    host.innerHTML = `<div class="toast">${escapeHtml(this.toastText)}</div>`;
    if (this.toastTimer) clearTimeout(this.toastTimer);
    this.toastTimer = window.setTimeout(() => {
      host.innerHTML = "";
    }, 3200);
  }

  private teardownSessionView(): void {
    this.detachInput?.();
    this.detachInput = null;
    this.detachAnnotation?.();
    this.detachAnnotation = null;
    this.resizeObserver?.disconnect();
    this.resizeObserver = null;
    if (this.annotationRafId !== null) {
      cancelAnimationFrame(this.annotationRafId);
      this.annotationRafId = null;
    }
    this.annotationMode = false;
    this.activeDragStroke = null;
    this.activeDragPointerId = null;
    this.lastEraserPoint = null;
    this.annotationStore.clearAll();
    this.remoteCanvas = null;
    this.annotationCanvas = null;
  }
}

const root = document.getElementById("app");
if (root) {
  new EntangleWebApp(root);
}

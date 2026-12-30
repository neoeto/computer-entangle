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

type SessionPopover = "none" | "display" | "input" | "tools" | "telemetry";
type ScaleMode = "fit" | "actual" | "stretch";

const ICONS = {
  monitor: `<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="14" rx="2"/><line x1="8" y1="21" x2="16" y2="21"/><line x1="12" y1="17" x2="12" y2="21"/></svg>`,
  keyboard: `<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="4" width="20" height="16" rx="2"/><path d="M6 8h.01M10 8h.01M14 8h.01M18 8h.01M8 12h.01M12 12h.01M16 12h.01M7 16h10"/></svg>`,
  grid: `<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="14" y="14" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/></svg>`,
  penTool: `<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M12 19l7-7 3 3-7 7-3-3z"/><path d="M18 13l-1.5-7.5L2 2l3.5 14.5L13 18l5-5z"/><path d="M2 2l7.586 7.586"/><circle cx="11" cy="11" r="2"/></svg>`,
  eye: `<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z"/><circle cx="12" cy="12" r="3"/></svg>`,
  eyeOff: `<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M9.88 9.88a3 3 0 1 0 4.24 4.24"/><path d="M10.73 5.08A10.43 10.43 0 0 1 12 5c7 0 10 7 10 7a13.16 13.16 0 0 1-1.67 2.68"/><path d="M6.61 6.61A13.526 13.526 0 0 0 2 12s3 7 10 7a9.74 9.74 0 0 0 5.39-1.61"/><line x1="2" y1="2" x2="22" y2="22"/></svg>`,
  chevronDown: `<svg class="tb-chevron" width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="6 9 12 15 18 9"/></svg>`,
  chevronUp: `<svg class="tb-chevron" width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="18 15 12 9 6 15"/></svg>`,
  collapseUp: `<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><polyline points="18 15 12 9 6 15"/></svg>`,
  maximize: `<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M8 3H5a2 2 0 0 0-2 2v3m18 0V5a2 2 0 0 0-2-2h-3m0 18h3a2 2 0 0 0 2-2v-3M3 16v3a2 2 0 0 0 2 2h3"/></svg>`,
  minimize: `<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M8 3v3a2 2 0 0 1-2 2H3m18 0h-3a2 2 0 0 1-2-2V3m0 18v-3a2 2 0 0 1 2-2h3M3 16h3a2 2 0 0 1 2 2v3"/></svg>`,
  clipboard: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="8" y="2" width="8" height="4" rx="1"/><path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2"/></svg>`,
  camera: `<svg width="13.5" height="13.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M23 19a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4l2-3h6l2 3h4a2 2 0 0 1 2 2z"/><circle cx="12" cy="13" r="4"/></svg>`,
  lock: `<svg width="12.5" height="12.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="11" width="18" height="11" rx="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/></svg>`,
  sliders: `<svg width="12.5" height="12.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><line x1="4" y1="21" x2="4" y2="14"/><line x1="4" y1="10" x2="4" y2="3"/><line x1="12" y1="21" x2="12" y2="12"/><line x1="12" y1="8" x2="12" y2="3"/><line x1="20" y1="21" x2="20" y2="16"/><line x1="20" y1="12" x2="20" y2="3"/><line x1="1" y1="14" x2="7" y2="14"/><line x1="9" y1="8" x2="15" y2="8"/><line x1="17" y1="16" x2="23" y2="16"/></svg>`,
  zap: `<svg width="12.5" height="12.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><polygon points="13 2 3 14 12 14 11 22 21 10 12 10 13 2"/></svg>`,
  fitScreen: `<svg width="12.5" height="12.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="5" width="18" height="14" rx="2"/><path d="M7 9h2v2M17 15h-2v-2"/></svg>`,
  checkCircle: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="var(--green)" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M22 11.08V12a10 10 0 1 1-5.93-9.14"/><polyline points="22 4 12 14.01 9 11.01"/></svg>`,
};

function qualityLabel(q: QualityPreset): string {
  switch (q) {
    case "ultra":
      return "超清";
    case "balanced":
      return "均衡";
    case "low_latency":
      return "低延迟";
    default:
      return "自动";
  }
}

function fpsCapHint(cap: number | null): string {
  switch (cap) {
    case null:
      return "跟随屏幕与画质";
    case 60:
      return "≤ 60 fps";
    case 30:
      return "≤ 30 fps · 省带宽";
    case 20:
      return "≤ 20 fps · 较省流";
    case 15:
      return "≤ 15 fps · 极致省流";
    default:
      return `≤ ${cap} fps`;
  }
}

function scaleModeLabel(mode: ScaleMode): string {
  switch (mode) {
    case "actual":
      return "1:1 原寸";
    case "stretch":
      return "拉伸铺满";
    default:
      return "等比适应";
  }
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
  private activeSession: EntangleWebSession | null = null;
  private detachInput: (() => void) | null = null;
  private detachAnnotation: (() => void) | null = null;
  private detachFullscreen: (() => void) | null = null;
  private resizeObserver: ResizeObserver | null = null;
  private hostDeviceId = "";
  private hostName = "";
  private hostOs = "";
  private activeRoute: "lan" | "wan" = "wan";
  private displays: DisplayInfo[] = [];
  private activeDisplayId = 1;
  private quality: QualityPreset = "auto";
  private maxFpsCap: number | null = null;
  private scaleMode: ScaleMode = "fit";
  private keyMapMode: "smart" | "raw" = "smart";
  private viewOnly = false;
  private toolbarVisible = true;
  private activePopover: SessionPopover = "none";
  private activeModal: "none" | "clipboard" = "none";
  private remoteClipboardText = "";
  private latestTelemetry = {
    fps: 0,
    kbps: 0,
    width: 0,
    height: 0,
    codecLabel: "H.264 WebCodecs",
    rttMs: 0,
  };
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

  private setThemeMode(mode: WebThemeMode): void {
    this.themeMode = mode;
    saveWebThemeMode(this.themeMode);
    applyWebTheme(this.themeMode);
    this.syncThemeToggleUi();
  }

  private toggleTheme(): void {
    this.setThemeMode(cycleWebThemeMode(this.themeMode));
  }

  private syncThemeToggleUi(): void {
    const label = themeModeLabel(this.themeMode);
    const icon = themeModeIconSvg(this.themeMode);
    const connectBtn = this.root.querySelector<HTMLButtonElement>("#btn-connect-theme");
    if (connectBtn) {
      connectBtn.innerHTML = `${icon}<span>${escapeHtml(label)}</span>`;
      connectBtn.title = `外观主题：${label}（点击切换）`;
    }
    if (this.activePopover === "tools" && this.activeSession) {
      this.renderSessionPopover(this.activeSession);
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
        this.activeSession = session;
        this.hostDeviceId = info.hostDeviceId;
        this.hostName = info.hostName;
        this.hostOs = info.hostOs;
        this.activeRoute = isLanMode ? "lan" : "wan";
        this.displays = info.displays;
        const primary = info.displays.find((d) => d.is_primary) ?? info.displays[0];
        this.activeDisplayId = primary?.id ?? 1;
        this.quality = "auto";
        this.viewOnly = false;
        this.toolbarVisible = true;
        this.activePopover = "none";
        this.activeModal = "none";
        this.annotationMode = false;
        this.annotationStore.clearAll();
        this.activeDragStroke = null;
        this.activeDragPointerId = null;
        this.lastEraserPoint = null;
        this.latestTelemetry = {
          fps: 0,
          kbps: 0,
          width: 0,
          height: 0,
          codecLabel: "H.264 WebCodecs",
          rttMs: 0,
        };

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
        this.renderToolbar(session);
        if (this.activePopover === "display") {
          this.renderSessionPopover(session);
        }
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
        this.showToast("收到远端剪贴板文本（可在「控制 → 双向文本剪贴板」查看或直接粘贴）");
      },
      onTelemetry: (stats) => {
        this.latestTelemetry = stats;
        this.updateTelemetryUi();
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
        <header class="session-toolbar" id="viewer-toolbar"></header>
        <div class="viewer-body" id="viewer-body">
          <main class="stage fit" id="video-stage"></main>
          <div id="collapsed-pill-root"></div>
          <div id="popover-root"></div>
          <div id="annotation-bar-root"></div>
          <div id="modal-root"></div>
          <div id="toast-root"></div>
        </div>
        <input class="ime-proxy" id="ime-proxy" type="text" autocomplete="off" autocapitalize="off" spellcheck="false" />
      </div>
    `;

    const stage = this.root.querySelector<HTMLElement>("#video-stage")!;
    const imeInput = this.root.querySelector<HTMLInputElement>("#ime-proxy")!;
    const annotationCanvas = document.createElement("canvas");
    annotationCanvas.className = "annotation-canvas";
    this.remoteCanvas = canvas;
    this.annotationCanvas = annotationCanvas;
    stage.appendChild(canvas);
    stage.appendChild(annotationCanvas);

    this.renderToolbar(session);
    this.renderCollapsedPill(session);

    this.detachInput = attachCanvasInput(canvas, imeInput, {
      isViewOnly: () => this.viewOnly,
      isModalOpen: () => this.activeModal !== "none" || this.activePopover !== "none",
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

    const onFullscreenChange = () => {
      this.renderToolbar(session);
      requestAnimationFrame(() => {
        this.syncAnnotationOverlayGeometry();
        this.renderAnnotationFrame();
      });
    };
    document.addEventListener("fullscreenchange", onFullscreenChange);
    this.detachFullscreen = () => {
      document.removeEventListener("fullscreenchange", onFullscreenChange);
    };

    imeInput.focus({ preventScroll: true });
  }

  private getTelemetrySeverity(): "good" | "warn" | "bad" {
    const rtt = this.latestTelemetry.rttMs;
    if (rtt <= 0 || rtt < 50) return "good";
    if (rtt < 120) return "warn";
    return "bad";
  }

  private formatTelemetrySummary(): string {
    const s = this.latestTelemetry;
    const mbps = (s.kbps / 1000).toFixed(1);
    if (s.width > 0) {
      return `${s.rttMs}ms · ${s.fps.toFixed(0)}fps · ${mbps}M`;
    }
    return "同步画面中...";
  }

  private renderToolbar(session: EntangleWebSession): void {
    const toolbar = this.root.querySelector<HTMLElement>("#viewer-toolbar");
    if (!toolbar) return;

    toolbar.classList.toggle("collapsed", !this.toolbarVisible);
    if (!this.toolbarVisible) {
      toolbar.innerHTML = "";
      return;
    }

    const activeDisplayIdx = Math.max(
      0,
      this.displays.findIndex((d) => d.id === this.activeDisplayId),
    );
    const displayLabel =
      this.displays.length > 1 ? `画面·屏${activeDisplayIdx + 1}` : "画面";
    const displayOpen = this.activePopover === "display";
    const inputOpen = this.activePopover === "input";
    const toolsOpen = this.activePopover === "tools";
    const telemetryOpen = this.activePopover === "telemetry";
    const isFullscreen = Boolean(document.fullscreenElement);
    const routeShort = this.activeRoute === "lan" ? "局域网" : "公网中继";
    const severity = this.getTelemetrySeverity();

    const toolsTriggerHtml = this.viewOnly
      ? `<button type="button" class="tb-btn alert-amber" id="tb-tools" title="截屏、只读观摩与界面外观">
          ${ICONS.eye}
          <span>只读</span>
          ${toolsOpen ? ICONS.chevronUp : ICONS.chevronDown}
        </button>`
      : `<button type="button" class="tb-btn ${toolsOpen ? "active" : ""}" id="tb-tools" title="截屏、只读观摩与界面外观">
          ${ICONS.grid}
          <span>工具</span>
          ${toolsOpen ? ICONS.chevronUp : ICONS.chevronDown}
        </button>`;

    toolbar.innerHTML = `
      <button type="button" class="tb-btn ${displayOpen ? "active" : ""}" id="tb-display" title="显示器切换、画质档位、最高帧率上限与视图缩放">
        ${ICONS.monitor}
        <span>${escapeHtml(displayLabel)}</span>
        ${displayOpen ? ICONS.chevronUp : ICONS.chevronDown}
      </button>
      <button type="button" class="tb-btn ${inputOpen ? "active" : ""}" id="tb-input" title="双向剪贴板、跨系统键位映射与远端系统快捷键">
        ${ICONS.keyboard}
        <span>控制</span>
        ${inputOpen ? ICONS.chevronUp : ICONS.chevronDown}
      </button>
      ${toolsTriggerHtml}
      <span class="toolbar-divider"></span>
      <button type="button" class="tb-btn ${this.annotationMode ? "annot-active" : ""}" id="btn-annotate" title="${
        this.annotationMode
          ? "退出屏幕批注模式（或按 Esc）"
          : "开启被控端屏幕持久批注（红圈 / 箭头 / 画笔 / 橡皮擦 / 一键清除，支持只读模式）"
      }">
        ${ICONS.penTool}
        <span>批注</span>
      </button>

      <span class="toolbar-spacer"></span>

      <button type="button" class="telemetry-pill ${telemetryOpen ? "active" : ""}" id="tb-telemetry" title="点击查看完整链路遥测详情">
        <span class="status-dot ${severity}" id="telemetry-dot"></span>
        <span class="route-tag">${routeShort}</span>
        <span class="route-sep">·</span>
        <span class="mono" id="hud-metrics">${escapeHtml(this.formatTelemetrySummary())}</span>
      </button>

      <button type="button" class="tb-btn icon-only ${isFullscreen ? "active" : ""}" id="btn-fullscreen" title="${isFullscreen ? "退出全屏" : "进入全屏"}">
        ${isFullscreen ? ICONS.minimize : ICONS.maximize}
      </button>
      <button type="button" class="tb-btn icon-only" id="btn-collapse-tb" title="收起工具栏（顶部悬浮胶囊模式）">
        ${ICONS.collapseUp}
      </button>
      <button type="button" class="tb-btn danger" id="btn-disconnect">断开</button>
    `;

    toolbar.querySelector("#tb-display")?.addEventListener("click", () => {
      this.togglePopover("display", session);
    });
    toolbar.querySelector("#tb-input")?.addEventListener("click", () => {
      this.togglePopover("input", session);
    });
    toolbar.querySelector("#tb-tools")?.addEventListener("click", () => {
      this.togglePopover("tools", session);
    });
    toolbar.querySelector("#tb-telemetry")?.addEventListener("click", () => {
      this.togglePopover("telemetry", session);
    });
    toolbar.querySelector("#btn-annotate")?.addEventListener("click", () => {
      this.setAnnotationMode(!this.annotationMode, session);
    });
    toolbar.querySelector("#btn-fullscreen")?.addEventListener("click", () => {
      const shell = this.root.querySelector<HTMLElement>("#viewer-shell");
      if (!document.fullscreenElement) {
        shell?.requestFullscreen?.().catch(() => {});
      } else {
        document.exitFullscreen?.().catch(() => {});
      }
    });
    toolbar.querySelector("#btn-collapse-tb")?.addEventListener("click", () => {
      this.activePopover = "none";
      this.toolbarVisible = false;
      this.renderToolbar(session);
      this.renderSessionPopover(session);
      this.renderCollapsedPill(session);
      requestAnimationFrame(() => {
        this.syncAnnotationOverlayGeometry();
        this.renderAnnotationFrame();
      });
    });
    toolbar.querySelector("#btn-disconnect")?.addEventListener("click", () => {
      session.disconnect("用户主动断开");
    });
  }

  private renderCollapsedPill(session: EntangleWebSession): void {
    const pillRoot = this.root.querySelector<HTMLElement>("#collapsed-pill-root");
    if (!pillRoot) return;
    if (this.toolbarVisible) {
      pillRoot.innerHTML = "";
      return;
    }

    const severity = this.getTelemetrySeverity();
    const compactStats = `${this.latestTelemetry.rttMs}ms · ${this.latestTelemetry.fps.toFixed(0)} FPS`;

    pillRoot.innerHTML = `
      <div class="collapsed-pill-wrap">
        <div class="collapsed-pill">
          <span class="status-dot ${severity}" id="collapsed-dot"></span>
          <strong>${escapeHtml(this.hostName)}</strong>
          <span style="color: var(--text-muted);">·</span>
          <span class="collapsed-stats" id="collapsed-stats">${escapeHtml(compactStats)}</span>
          <button type="button" class="collapsed-expand-btn" id="btn-expand-tb">
            ${ICONS.chevronDown}
            <span>展开</span>
          </button>
        </div>
      </div>
    `;

    pillRoot.querySelector("#btn-expand-tb")?.addEventListener("click", () => {
      this.toolbarVisible = true;
      this.renderCollapsedPill(session);
      this.renderToolbar(session);
      requestAnimationFrame(() => {
        this.syncAnnotationOverlayGeometry();
        this.renderAnnotationFrame();
      });
    });
  }

  private togglePopover(menu: Exclude<SessionPopover, "none">, session: EntangleWebSession): void {
    this.activePopover = this.activePopover === menu ? "none" : menu;
    if (this.activePopover !== "none") {
      this.activeModal = "none";
      this.renderSessionModal(session);
    }
    this.renderToolbar(session);
    this.renderSessionPopover(session);
    if (this.activePopover === "none" && !this.annotationMode) {
      this.root.querySelector<HTMLInputElement>("#ime-proxy")?.focus({ preventScroll: true });
    }
  }

  private closePopover(session: EntangleWebSession): void {
    if (this.activePopover === "none") return;
    this.activePopover = "none";
    this.renderToolbar(session);
    this.renderSessionPopover(session);
    if (!this.annotationMode && this.activeModal === "none") {
      this.root.querySelector<HTMLInputElement>("#ime-proxy")?.focus({ preventScroll: true });
    }
  }

  private renderSessionPopover(session: EntangleWebSession): void {
    const popRoot = this.root.querySelector<HTMLElement>("#popover-root");
    if (!popRoot) return;

    if (this.activePopover === "none" || !this.toolbarVisible) {
      popRoot.innerHTML = "";
      return;
    }

    const triggerSelectorMap: Record<Exclude<SessionPopover, "none">, string> = {
      display: "#tb-display",
      input: "#tb-input",
      tools: "#tb-tools",
      telemetry: "#tb-telemetry",
    };
    const widthMap: Record<Exclude<SessionPopover, "none">, number> = {
      display: 356,
      input: 320,
      tools: 296,
      telemetry: 300,
    };

    const panelW = widthMap[this.activePopover];
    const alignRight = this.activePopover === "telemetry";
    const bodyEl = this.root.querySelector<HTMLElement>("#viewer-body");
    const triggerEl = this.root.querySelector<HTMLElement>(triggerSelectorMap[this.activePopover]);
    let posStyle = `width: ${panelW}px; right: 10px;`;
    if (!alignRight) {
      const bodyW = bodyEl?.clientWidth || window.innerWidth;
      const rawLeft = triggerEl ? triggerEl.offsetLeft : 10;
      const clampedLeft = Math.max(8, Math.min(rawLeft, Math.max(8, bodyW - panelW - 10)));
      posStyle = `width: ${panelW}px; left: ${clampedLeft}px;`;
    }

    let innerHtml = "";
    if (this.activePopover === "display") {
      const displaysHtml =
        this.displays.length > 0
          ? `
          <div class="popover-section">
            <div class="popover-section-head">
              <span>显示器</span>
              ${this.displays.length > 1 ? `<span class="popover-section-val">共 ${this.displays.length} 块</span>` : ""}
            </div>
            <div class="popover-chip-grid ${this.displays.length === 1 ? "single" : ""}">
              ${this.displays
                .map((d, idx) => {
                  const selected = d.id === this.activeDisplayId;
                  const primaryTag = d.is_primary ? " 主" : "";
                  const dims = d.width > 0 && d.height > 0 ? ` · ${d.width}×${d.height}` : "";
                  return `<button type="button" class="popover-chip ${selected ? "active" : ""}" data-pick-display="${d.id}">屏${idx + 1}${primaryTag}${dims}</button>`;
                })
                .join("")}
            </div>
          </div>
          <div class="popover-rule"></div>`
          : "";

      innerHtml = `
        ${displaysHtml}
        <div class="popover-section">
          <div class="popover-section-head">
            ${ICONS.sliders}
            <span>画质与码率档位</span>
            <span class="popover-section-val">${qualityLabel(this.quality)}</span>
          </div>
          <div class="segmented-row">
            ${(["auto", "ultra", "balanced", "low_latency"] as QualityPreset[])
              .map(
                (q) =>
                  `<button type="button" class="segmented-btn ${this.quality === q ? "active" : ""}" data-set-quality="${q}">${qualityLabel(q)}</button>`,
              )
              .join("")}
          </div>
        </div>
        <div class="popover-section">
          <div class="popover-section-head">
            ${ICONS.zap}
            <span>最高帧率上限</span>
            <span class="popover-section-val">${escapeHtml(fpsCapHint(this.maxFpsCap))}</span>
          </div>
          <div class="segmented-row">
            ${([null, 60, 30, 20, 15] as Array<number | null>)
              .map(
                (cap) =>
                  `<button type="button" class="segmented-btn ${this.maxFpsCap === cap ? "active" : ""}" data-set-fps="${cap === null ? "auto" : cap}">${cap === null ? "自动" : cap}</button>`,
              )
              .join("")}
          </div>
        </div>
        <div class="popover-section">
          <div class="popover-section-head">
            ${ICONS.fitScreen}
            <span>视图缩放</span>
            <span class="popover-section-val">${scaleModeLabel(this.scaleMode)}</span>
          </div>
          <div class="segmented-row">
            ${(["fit", "actual", "stretch"] as ScaleMode[])
              .map(
                (m) =>
                  `<button type="button" class="segmented-btn ${this.scaleMode === m ? "active" : ""}" data-set-scale="${m}">${scaleModeLabel(m)}</button>`,
              )
              .join("")}
          </div>
        </div>
      `;
    } else if (this.activePopover === "input") {
      const isSmart = this.keyMapMode === "smart";
      const cbPreview = this.remoteClipboardText.trim()
        ? `已同步 ${this.remoteClipboardText.length} 字 · 点击查看或推送文本`
        : "在本机浏览器与远端主机间收发文本剪贴板";

      innerHtml = `
        <button type="button" class="toggle-card active-sky" id="pop-open-clipboard">
          <span style="color: var(--accent); display: inline-flex;">${ICONS.clipboard}</span>
          <span class="toggle-card-body">
            <span class="toggle-card-title">双向文本剪贴板</span>
            <span class="toggle-card-desc">${escapeHtml(cbPreview)}</span>
          </span>
          <span class="state-badge on-sky">打开</span>
        </button>

        <div class="popover-section">
          <div class="popover-section-head">
            ${ICONS.keyboard}
            <span>键位映射</span>
            <span class="popover-section-val">${isSmart ? "Cmd ↔ Ctrl 智能互转" : "物理键位原样透传"}</span>
          </div>
          <div class="segmented-row">
            <button type="button" class="segmented-btn ${isSmart ? "active" : ""}" data-set-keymap="smart">智能跨系统</button>
            <button type="button" class="segmented-btn ${!isSmart ? "active" : ""}" data-set-keymap="raw">原样透传</button>
          </div>
        </div>

        <div class="popover-rule"></div>

        <div class="popover-section">
          <div class="popover-section-head">
            <span>远端系统快捷键</span>
          </div>
          <div class="popover-action-grid">
            <button type="button" class="popover-action-btn mono" data-send-combo="ctrl_alt_del">Ctrl+Alt+Del</button>
            <button type="button" class="popover-action-btn" data-send-combo="lock_screen">${ICONS.lock}<span>锁定屏幕</span></button>
            <button type="button" class="popover-action-btn" data-send-combo="spotlight_or_start">Spotlight / 开始</button>
            <button type="button" class="popover-action-btn" data-send-combo="task_switch">应用切换</button>
          </div>
        </div>
      `;
    } else if (this.activePopover === "tools") {
      innerHtml = `
        <div class="popover-section">
          <div class="popover-section-head">
            <span>画面捕获</span>
          </div>
          <div class="popover-action-grid">
            <button type="button" class="popover-action-btn full" id="pop-screenshot">
              ${ICONS.camera}
              <span>原画截屏 (PNG)</span>
            </button>
          </div>
        </div>

        <div class="popover-rule"></div>

        <div class="popover-section">
          <div class="popover-section-head">
            <span>会话防护</span>
          </div>
          <button type="button" class="toggle-card ${this.viewOnly ? "active-amber" : ""}" id="pop-toggle-viewonly">
            <span style="color: ${this.viewOnly ? "var(--amber)" : "var(--text-secondary)"}; display: inline-flex;">
              ${this.viewOnly ? ICONS.eye : ICONS.eyeOff}
            </span>
            <span class="toggle-card-body">
              <span class="toggle-card-title">只读观摩模式</span>
              <span class="toggle-card-desc">仅观看画面，不向远端发送键鼠操作</span>
            </span>
            <span class="state-badge ${this.viewOnly ? "on-amber" : ""}">${this.viewOnly ? "开" : "关"}</span>
          </button>
        </div>

        <div class="popover-rule"></div>

        <div class="popover-section">
          <div class="popover-section-head">
            ${themeModeIconSvg(this.themeMode)}
            <span>界面外观</span>
            <span class="popover-section-val">${escapeHtml(themeModeLabel(this.themeMode))}</span>
          </div>
          <div class="segmented-row">
            ${(["dark", "light", "system"] as WebThemeMode[])
              .map(
                (m) =>
                  `<button type="button" class="segmented-btn ${this.themeMode === m ? "active" : ""}" data-set-theme="${m}">${escapeHtml(themeModeLabel(m))}</button>`,
              )
              .join("")}
          </div>
        </div>
      `;
    } else if (this.activePopover === "telemetry") {
      const s = this.latestTelemetry;
      const severity = this.getTelemetrySeverity();
      const routeFull = this.activeRoute === "lan" ? "局域网直连" : "公网加密中继";
      const resStr = s.width > 0 && s.height > 0 ? `${s.width} × ${s.height}` : "等待画面...";
      const mbpsStr = (s.kbps / 1000).toFixed(1);
      const fpsStr =
        this.maxFpsCap !== null
          ? `${s.fps.toFixed(0)} / ${this.maxFpsCap} fps · ${mbpsStr} Mbps`
          : `${s.fps.toFixed(0)} fps · ${mbpsStr} Mbps`;

      innerHtml = `
        <div class="telemetry-header">
          <span class="status-dot ${severity}" id="pop-tel-dot"></span>
          <span class="telemetry-host">${escapeHtml(this.hostName)}</span>
          <span class="telemetry-route-badge">${routeFull}</span>
        </div>
        <div class="popover-rule"></div>
        <div class="telemetry-kv">
          <span class="telemetry-kv-label">设备 ID</span>
          <span class="telemetry-kv-val mono">${escapeHtml(this.hostDeviceId)}</span>
        </div>
        <div class="telemetry-kv">
          <span class="telemetry-kv-label">远端系统</span>
          <span class="telemetry-kv-val">${escapeHtml(this.hostOs)}</span>
        </div>
        <div class="telemetry-kv">
          <span class="telemetry-kv-label">视频分辨率</span>
          <span class="telemetry-kv-val mono" id="pop-tel-res">${escapeHtml(resStr)}</span>
        </div>
        <div class="telemetry-kv">
          <span class="telemetry-kv-label">往返延迟</span>
          <span class="telemetry-kv-val mono" id="pop-tel-rtt">${s.rttMs} ms</span>
        </div>
        <div class="telemetry-kv">
          <span class="telemetry-kv-label">帧率 / 码率</span>
          <span class="telemetry-kv-val mono" id="pop-tel-fps">${escapeHtml(fpsStr)}</span>
        </div>
        <div class="telemetry-kv">
          <span class="telemetry-kv-label">视频解码</span>
          <span class="telemetry-kv-val" id="pop-tel-codec">${escapeHtml(s.codecLabel)}</span>
        </div>
        <div class="telemetry-kv">
          <span class="telemetry-kv-label">端到端加密</span>
          <span class="telemetry-kv-val mono">ECDH P-256 · AES-256-GCM</span>
        </div>
      `;
    }

    popRoot.innerHTML = `
      <div class="popover-backdrop" id="popover-backdrop"></div>
      <div class="popover-card" id="popover-card" style="${posStyle}">
        ${innerHtml}
      </div>
    `;

    popRoot.querySelector("#popover-backdrop")?.addEventListener("click", () => {
      this.closePopover(session);
    });
    popRoot.querySelector("#popover-backdrop")?.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      this.closePopover(session);
    });

    // Wire Display popover actions
    popRoot.querySelectorAll<HTMLButtonElement>("[data-pick-display]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const id = Number(btn.dataset.pickDisplay);
        if (!Number.isFinite(id) || id === this.activeDisplayId) return;
        this.finishActiveAnnotationStroke(session, null);
        this.activeDisplayId = id;
        session.selectDisplay(this.activeDisplayId, this.quality, "h264", this.maxFpsCap);
        this.renderAnnotationFrame();
        this.renderToolbar(session);
        this.renderSessionPopover(session);
        this.showToast(`已切换至显示器 #${this.activeDisplayId}`);
      });
    });

    popRoot.querySelectorAll<HTMLButtonElement>("[data-set-quality]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const q = btn.dataset.setQuality as QualityPreset | undefined;
        if (!q || q === this.quality) return;
        this.quality = q;
        session.selectDisplay(this.activeDisplayId, this.quality, "h264", this.maxFpsCap);
        this.renderSessionPopover(session);
        this.showToast(`画质档位已切换为「${qualityLabel(q)}」`);
      });
    });

    popRoot.querySelectorAll<HTMLButtonElement>("[data-set-fps]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const raw = btn.dataset.setFps;
        const cap = raw === "auto" ? null : Number(raw);
        if (cap === this.maxFpsCap) return;
        this.maxFpsCap = cap;
        session.setMaxFps(this.maxFpsCap);
        this.renderSessionPopover(session);
        this.showToast(
          this.maxFpsCap === null
            ? "最高帧率已恢复为自动"
            : `最高帧率已设为 ${this.maxFpsCap} fps（已同步降码率省流）`,
        );
      });
    });

    popRoot.querySelectorAll<HTMLButtonElement>("[data-set-scale]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const m = btn.dataset.setScale as ScaleMode | undefined;
        if (!m || m === this.scaleMode) return;
        this.scaleMode = m;
        const stage = this.root.querySelector<HTMLElement>("#video-stage");
        if (stage) {
          stage.classList.toggle("fit", m === "fit");
          stage.classList.toggle("stretch", m === "stretch");
        }
        this.renderSessionPopover(session);
        requestAnimationFrame(() => {
          this.syncAnnotationOverlayGeometry();
          this.renderAnnotationFrame();
        });
      });
    });

    // Wire Input popover actions
    popRoot.querySelector("#pop-open-clipboard")?.addEventListener("click", () => {
      this.activePopover = "none";
      if (this.annotationMode) {
        this.setAnnotationMode(false, session);
      }
      this.activeModal = "clipboard";
      this.renderToolbar(session);
      this.renderSessionPopover(session);
      this.renderSessionModal(session);
    });

    popRoot.querySelectorAll<HTMLButtonElement>("[data-set-keymap]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const mode = btn.dataset.setKeymap as "smart" | "raw" | undefined;
        if (!mode || mode === this.keyMapMode) return;
        this.keyMapMode = mode;
        this.renderSessionPopover(session);
        this.showToast(mode === "smart" ? "已切换为智能跨系统键位映射" : "已切换为物理键位原样透传");
      });
    });

    popRoot.querySelectorAll<HTMLButtonElement>("[data-send-combo]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const combo = btn.dataset.sendCombo as
          | "ctrl_alt_del"
          | "lock_screen"
          | "spotlight_or_start"
          | "task_switch";
        session.sendSpecialCombo(combo);
        this.closePopover(session);
        this.showToast(`已发送组合键：${btn.textContent?.trim()}`);
      });
    });

    // Wire Tools popover actions
    popRoot.querySelector("#pop-screenshot")?.addEventListener("click", () => {
      const dataUrl = session.captureScreenshotDataUrl();
      if (!dataUrl) {
        this.showToast("尚未收到可截取的画面帧");
        return;
      }
      const a = document.createElement("a");
      a.href = dataUrl;
      a.download = `entangle-${this.hostName || "remote"}-${Date.now()}.png`;
      a.click();
      this.closePopover(session);
      this.showToast("已保存远端原画截图 PNG");
    });

    popRoot.querySelector("#pop-toggle-viewonly")?.addEventListener("click", () => {
      this.viewOnly = !this.viewOnly;
      if (this.viewOnly) {
        session.sendControl({ type: "release_all" });
      }
      this.renderToolbar(session);
      this.renderSessionPopover(session);
      this.showToast(this.viewOnly ? "已切换为只读观摩模式" : "已恢复键鼠控制");
    });

    popRoot.querySelectorAll<HTMLButtonElement>("[data-set-theme]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const mode = btn.dataset.setTheme as WebThemeMode | undefined;
        if (!mode || mode === this.themeMode) return;
        this.setThemeMode(mode);
        this.showToast(`外观主题已切换为「${themeModeLabel(mode)}」`);
      });
    });
  }

  private updateTelemetryUi(): void {
    const s = this.latestTelemetry;
    const severity = this.getTelemetrySeverity();

    const hud = this.root.querySelector("#hud-metrics");
    if (hud) {
      hud.textContent = this.formatTelemetrySummary();
    }
    const dot = this.root.querySelector("#telemetry-dot");
    if (dot) {
      dot.className = `status-dot ${severity}`;
    }

    const cStats = this.root.querySelector("#collapsed-stats");
    if (cStats) {
      cStats.textContent = `${s.rttMs}ms · ${s.fps.toFixed(0)} FPS`;
    }
    const cDot = this.root.querySelector("#collapsed-dot");
    if (cDot) {
      cDot.className = `status-dot ${severity}`;
    }

    if (this.activePopover === "telemetry") {
      const mbpsStr = (s.kbps / 1000).toFixed(1);
      const resEl = this.root.querySelector("#pop-tel-res");
      if (resEl) {
        resEl.textContent = s.width > 0 && s.height > 0 ? `${s.width} × ${s.height}` : "等待画面...";
      }
      const rttEl = this.root.querySelector("#pop-tel-rtt");
      if (rttEl) rttEl.textContent = `${s.rttMs} ms`;
      const fpsEl = this.root.querySelector("#pop-tel-fps");
      if (fpsEl) {
        fpsEl.textContent =
          this.maxFpsCap !== null
            ? `${s.fps.toFixed(0)} / ${this.maxFpsCap} fps · ${mbpsStr} Mbps`
            : `${s.fps.toFixed(0)} fps · ${mbpsStr} Mbps`;
      }
      const codecEl = this.root.querySelector("#pop-tel-codec");
      if (codecEl) codecEl.textContent = s.codecLabel;
      const pDot = this.root.querySelector("#pop-tel-dot");
      if (pDot) pDot.className = `status-dot ${severity}`;
    }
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
    const imeInput = this.root.querySelector<HTMLInputElement>("#ime-proxy");

    shell?.classList.toggle("annotating", enabled);
    this.annotationCanvas?.classList.toggle("active", enabled);
    this.annotationCanvas?.classList.toggle("eraser", enabled && this.annotationTool === "eraser");

    if (enabled) {
      if (this.activePopover !== "none") {
        this.activePopover = "none";
        this.renderSessionPopover(session);
      }
      if (this.activeModal !== "none") {
        this.activeModal = "none";
        this.renderSessionModal(session);
      }
      session.sendControl({ type: "release_all" });
      this.syncAnnotationOverlayGeometry();
      this.renderToolbar(session);
      this.renderAnnotationBar(session);
      this.showToast("已进入屏幕标注模式（支持持久标注、橡皮擦与一键清除，按 Esc 退出）");
    } else {
      this.finishActiveAnnotationStroke(session, null);
      this.lastEraserPoint = null;
      this.renderToolbar(session);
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
      if (!this.annotationMode || this.activeModal !== "none" || this.activePopover !== "none") return;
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
      if (e.key !== "Escape") return;
      if (this.activeModal !== "none") {
        e.preventDefault();
        e.stopPropagation();
        this.activeModal = "none";
        this.renderSessionModal(session);
      } else if (this.activePopover !== "none") {
        e.preventDefault();
        e.stopPropagation();
        this.closePopover(session);
      } else if (this.annotationMode) {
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
    host.innerHTML = `<div class="toast">${ICONS.checkCircle}<span>${escapeHtml(this.toastText)}</span></div>`;
    if (this.toastTimer) clearTimeout(this.toastTimer);
    this.toastTimer = window.setTimeout(() => {
      host.innerHTML = "";
    }, 3200);
  }

  private teardownSessionView(): void {
    this.activeSession = null;
    this.detachInput?.();
    this.detachInput = null;
    this.detachAnnotation?.();
    this.detachAnnotation = null;
    this.detachFullscreen?.();
    this.detachFullscreen = null;
    this.resizeObserver?.disconnect();
    this.resizeObserver = null;
    if (this.annotationRafId !== null) {
      cancelAnimationFrame(this.annotationRafId);
      this.annotationRafId = null;
    }
    this.activePopover = "none";
    this.activeModal = "none";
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

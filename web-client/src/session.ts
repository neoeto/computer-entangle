/**
 * End-to-end encrypted Web Client session controller.
 *
 * Flow:
 * 1. Connect to Cloudflare Worker `/ws?device_id=ENT-9XX-XXX-XXX&token=...`
 * 2. Send `{ type: "offer", mode: "web", session_id, target_device_id, candidates: [] }`
 * 3. Receive `{ type: "answer", relay_url, relay_token }` from Host via Durable Object
 * 4. Open `wss://.../relay/:session_id?role=controller&token=...`
 * 5. Complete ECDH P-256 + Ed25519 signature check + HKDF-SHA-256 + AES-256-GCM + PBKDF2 PIN auth
 * 6. Stream decoded WebCodecs video frames, forward input/clipboard, track RTT telemetry
 */

import type { AnnotationStroke } from "./annotation";
import {
  FRAME_CLIENT_HELLO,
  FRAME_ENCRYPTED,
  FRAME_SERVER_HELLO,
  INNER_CONTROL,
  INNER_VIDEO_CHUNK,
  WEB_PROTOCOL_VERSION,
  WebSessionCipher,
  computeTranscript,
  computeWebPinProof,
  concatBytes,
  fromBase64,
  generateEcdhKeyPair,
  randomBytes,
  toBase64,
  verifyHostEd25519Signature,
} from "./crypto";
import { detectBrowserOs } from "./input";
import { VideoChunkAssembler, WebCodecsVideoRenderer, type VideoTelemetry } from "./video";

export interface DisplayInfo {
  id: number;
  name: string;
  is_primary: boolean;
  origin_x: number;
  origin_y: number;
  width: number;
  height: number;
  scale_factor: number;
}

export type QualityPreset = "auto" | "ultra" | "balanced" | "low_latency";

export interface SessionConnectOptions {
  serverUrl: string;
  authToken: string;
  targetDeviceId: string;
  pinOrPassword: string;
  controllerName: string;
  canvas: HTMLCanvasElement;
}

export interface LanDirectInfo {
  mode: "lan_direct";
  device_id: string;
  device_name: string;
  os: string;
  host_enabled: boolean;
}

export interface LanDirectConnectOptions {
  expectedHostDeviceId: string;
  pinOrPassword: string;
  controllerName: string;
  canvas: HTMLCanvasElement;
  originUrl?: string;
}

export interface SessionEvents {
  onPhaseChange: (phase: string) => void;
  onConnected: (info: {
    hostDeviceId: string;
    hostName: string;
    hostOs: string;
    displays: DisplayInfo[];
    supportedCodecs: string[];
    signatureStatus: "verified" | "unsupported";
  }) => void;
  onDisplaysUpdated: (displays: DisplayInfo[]) => void;
  onCursorUpdate: (visible: boolean, cssCursor: string) => void;
  onRemoteClipboard: (text: string) => void;
  onTelemetry: (stats: VideoTelemetry & { rttMs: number }) => void;
  onDisconnected: (reason: string) => void;
}

export function normalizeWorkerHttpUrl(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) {
    return window.location.origin;
  }
  const withProto = /^https?:\/\//i.test(trimmed) || /^wss?:\/\//i.test(trimmed)
    ? trimmed
    : `https://${trimmed}`;
  const url = new URL(withProto);
  if (url.protocol === "ws:") url.protocol = "http:";
  if (url.protocol === "wss:") url.protocol = "https:";
  url.pathname = "";
  url.search = "";
  url.hash = "";
  return url.toString().replace(/\/$/, "");
}

export function buildSignalingWsUrl(serverUrl: string, deviceId: string, token: string): string {
  const httpBase = normalizeWorkerHttpUrl(serverUrl);
  const url = new URL(httpBase);
  url.protocol = url.protocol === "http:" ? "ws:" : "wss:";
  url.pathname = "/ws";
  url.searchParams.set("device_id", deviceId);
  if (token.trim()) {
    url.searchParams.set("token", token.trim());
  }
  return url.toString();
}

export function generateEphemeralWebDeviceId(): string {
  const cached = sessionStorage.getItem("entangle_web_device_id");
  if (cached && /^ENT-\d{3}-\d{3}-\d{3}$/.test(cached)) {
    return cached;
  }
  const nums = new Uint32Array(3);
  crypto.getRandomValues(nums);
  const g1 = 900 + (nums[0] % 100);
  const g2 = nums[1] % 1000;
  const g3 = nums[2] % 1000;
  const id = `ENT-${String(g1).padStart(3, "0")}-${String(g2).padStart(3, "0")}-${String(g3).padStart(3, "0")}`;
  sessionStorage.setItem("entangle_web_device_id", id);
  return id;
}

export function formatDeviceIdInput(raw: string): string {
  const digits = raw.replace(/\D/g, "").slice(0, 9);
  if (digits.length === 0) return "";
  const p1 = digits.slice(0, 3);
  const p2 = digits.slice(3, 6);
  const p3 = digits.slice(6, 9);
  if (digits.length <= 3) return `ENT-${p1}`;
  if (digits.length <= 6) return `ENT-${p1}-${p2}`;
  return `ENT-${p1}-${p2}-${p3}`;
}

export function isValidDeviceId(id: string): boolean {
  return /^ENT-\d{3}-\d{3}-\d{3}$/.test(id.trim().toUpperCase());
}

export function buildLanDirectWsUrl(originUrl?: string): string {
  const base = originUrl ?? window.location.origin;
  const url = new URL(base);
  url.protocol = url.protocol === "http:" ? "ws:" : "wss:";
  url.pathname = "/lan-ws";
  url.search = "";
  url.hash = "";
  return url.toString();
}

export async function fetchLanDirectInfo(originUrl?: string): Promise<LanDirectInfo | null> {
  const base = (originUrl ?? window.location.origin).replace(/\/$/, "");
  const controller = new AbortController();
  const timer = window.setTimeout(() => controller.abort(), 2_500);
  try {
    const resp = await fetch(`${base}/api/lan-info`, { signal: controller.signal });
    if (!resp.ok) return null;
    const data = (await resp.json()) as Partial<LanDirectInfo>;
    if (data.mode === "lan_direct" && typeof data.device_id === "string") {
      return {
        mode: "lan_direct",
        device_id: data.device_id,
        device_name: data.device_name ?? "局域网主机",
        os: data.os ?? "other",
        host_enabled: Boolean(data.host_enabled),
      };
    }
    return null;
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

export async function checkDeviceOnline(
  serverUrl: string,
  authToken: string,
  deviceId: string,
): Promise<{ online: boolean; error?: string }> {
  if (!isValidDeviceId(deviceId)) {
    return { online: false, error: "设备码格式应为 ENT-XXX-XXX-XXX" };
  }
  const base = normalizeWorkerHttpUrl(serverUrl);
  const headers: Record<string, string> = {};
  if (authToken.trim()) {
    headers.Authorization = `Bearer ${authToken.trim()}`;
  }
  const resp = await fetch(`${base}/api/status/${encodeURIComponent(deviceId.toUpperCase())}`, {
    headers,
  });
  if (resp.status === 401) {
    return { online: false, error: "信令令牌（SIGNALING_TOKEN）校验失败" };
  }
  if (!resp.ok) {
    return { online: false, error: `状态查询失败 (HTTP ${resp.status})` };
  }
  const data = (await resp.json()) as { online?: boolean };
  return { online: Boolean(data.online) };
}

interface ServerHelloPayload {
  host_device_id: string;
  host_name: string;
  host_os: string;
  host_ed25519_pub: string;
  host_ecdh_pub: string;
  salt: string;
  signature: string;
  require_manual_approval: boolean;
}

type HostControlMessage =
  | {
      type: "auth_result";
      accepted: boolean;
      reason: string | null;
      host_name: string;
      host_os: string;
      displays: DisplayInfo[];
      supported_codecs: string[];
    }
  | { type: "display_list"; displays: DisplayInfo[] }
  | { type: "cursor_update"; visible: boolean; shape: string }
  | { type: "clipboard_text"; text: string }
  | { type: "pong"; seq: number; sent_at_ms: number }
  | { type: "disconnect"; reason: string };

export class EntangleWebSession {
  private signalWs: WebSocket | null = null;
  private relayWs: WebSocket | null = null;
  private cipher: WebSessionCipher | null = null;
  private sendChain: Promise<void> = Promise.resolve();
  private rxChain: Promise<void> = Promise.resolve();
  private assembler = new VideoChunkAssembler();
  private renderer: WebCodecsVideoRenderer;
  private events: SessionEvents;

  private pingTimer: number | null = null;
  private statsTimer: number | null = null;
  private pingSeq = 0;
  private rttMs = 0;
  private closed = false;
  private authenticated = false;

  constructor(canvas: HTMLCanvasElement, events: SessionEvents) {
    this.events = events;
    this.renderer = new WebCodecsVideoRenderer(canvas, () => {
      this.sendControl({ type: "request_keyframe" });
    });
  }

  async connect(opts: SessionConnectOptions): Promise<void> {
    if (!WebCodecsVideoRenderer.isSupported()) {
      throw new Error("当前浏览器不支持 WebCodecs API，请使用最新版 Chrome、Edge 或 Safari 16.4+");
    }

    const targetId = opts.targetDeviceId.trim().toUpperCase();
    if (!isValidDeviceId(targetId)) {
      throw new Error("设备码格式无效（示例：ENT-482-917-305）");
    }
    if (!opts.pinOrPassword.trim()) {
      throw new Error("请输入 6 位动态连接码或固定访问密码");
    }

    this.events.onPhaseChange("正在连接公网信令服务器...");
    const myDeviceId = generateEphemeralWebDeviceId();
    const sessionId = crypto.randomUUID();
    const wsUrl = buildSignalingWsUrl(opts.serverUrl, myDeviceId, opts.authToken);

    const answer = await this.negotiateRelayViaSignaling(wsUrl, sessionId, targetId);
    if (this.closed) return;

    this.events.onPhaseChange("正在建立端到端加密通道...");
    await this.openEncryptedRelaySession(
      answer.relayUrl,
      answer.relayToken,
      opts.pinOrPassword,
      opts.controllerName,
      targetId,
    );
  }

  /**
   * Connect directly to a Host's built-in LAN HTTPS/WSS server (`/lan-ws`) with zero cloud relay.
   */
  async connectLanDirect(opts: LanDirectConnectOptions): Promise<void> {
    if (!WebCodecsVideoRenderer.isSupported()) {
      throw new Error("当前浏览器不支持 WebCodecs API，请使用最新版 Chrome、Edge 或 Safari 16.4+");
    }
    if (!opts.pinOrPassword.trim()) {
      throw new Error("请输入 6 位动态连接码或固定访问密码");
    }

    this.events.onPhaseChange("正在建立局域网端到端加密直连...");
    const wsUrl = buildLanDirectWsUrl(opts.originUrl);
    await this.openEncryptedRelaySession(
      wsUrl,
      null,
      opts.pinOrPassword,
      opts.controllerName,
      opts.expectedHostDeviceId,
    );
  }

  private negotiateRelayViaSignaling(
    wsUrl: string,
    sessionId: string,
    targetDeviceId: string,
  ): Promise<{ relayUrl: string; relayToken: string }> {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(wsUrl);
      this.signalWs = ws;
      let settled = false;

      const finishErr = (msg: string) => {
        if (settled) return;
        settled = true;
        clearTimeout(timeout);
        try {
          ws.close();
        } catch {
          // Ignore
        }
        reject(new Error(msg));
      };

      const timeout = window.setTimeout(() => {
        finishErr(`等待目标设备 ${targetDeviceId} 响应超时，请确认被控端已在线并启用公网模式`);
      }, 14_000);

      ws.onerror = () => finishErr("无法连接到 Cloudflare 信令服务器，请检查地址与网络");
      ws.onclose = (ev) => {
        if (!settled) {
          finishErr(ev.reason || "信令连接被关闭（请检查 SIGNALING_TOKEN 是否正确）");
        }
      };
      ws.onmessage = (ev) => {
        if (typeof ev.data !== "string" || ev.data === "pong") return;
        let msg: Record<string, unknown>;
        try {
          msg = JSON.parse(ev.data) as Record<string, unknown>;
        } catch {
          return;
        }
        if (msg.type === "registered") {
          this.events.onPhaseChange(`正在呼叫 ${targetDeviceId}...`);
          ws.send(
            JSON.stringify({
              type: "offer",
              session_id: sessionId,
              target_device_id: targetDeviceId,
              candidates: [],
              mode: "web",
            }),
          );
        } else if (msg.type === "answer" && msg.session_id === sessionId) {
          if (settled) return;
          settled = true;
          clearTimeout(timeout);
          const relayUrl = String(msg.relay_url ?? "");
          const relayToken = String(msg.relay_token ?? "");
          try {
            ws.close(1000, "signaling complete");
          } catch {
            // Ignore
          }
          this.signalWs = null;
          if (!relayUrl || !relayToken) {
            reject(new Error("信令未返回有效的中继房间地址"));
          } else {
            resolve({ relayUrl, relayToken });
          }
        } else if (msg.type === "error") {
          finishErr(String(msg.message ?? "信令协商失败"));
        }
      };
    });
  }

  private async openEncryptedRelaySession(
    relayUrl: string,
    relayToken: string | null,
    pinOrPassword: string,
    controllerName: string,
    expectedHostDeviceId: string,
  ): Promise<void> {
    const fullUrl = new URL(relayUrl);
    if (relayToken !== null) {
      fullUrl.searchParams.set("role", "controller");
      fullUrl.searchParams.set("token", relayToken);
    }

    const ecdh = await generateEcdhKeyPair();
    const clientNonce = randomBytes(32);

    return new Promise((resolve, reject) => {
      const ws = new WebSocket(fullUrl.toString());
      ws.binaryType = "arraybuffer";
      this.relayWs = ws;
      let handshakeResolved = false;
      let serverHelloReceived = false;
      let signatureStatus: "verified" | "unsupported" = "unsupported";
      let pendingHostDeviceId = expectedHostDeviceId;

      const failHandshake = (msg: string) => {
        if (!handshakeResolved) {
          handshakeResolved = true;
          clearTimeout(hsTimeout);
          this.cleanupSockets();
          reject(new Error(msg));
        }
      };

      const hsTimeout = window.setTimeout(() => {
        failHandshake("端到端加密握手或被控端授权超时");
      }, 35_000);

      ws.onopen = () => {
        const payload = new TextEncoder().encode(
          JSON.stringify({
            protocol: WEB_PROTOCOL_VERSION,
            client_ecdh_pub: toBase64(ecdh.publicKeyRaw),
            client_nonce: toBase64(clientNonce),
            device_name: controllerName || "Web 浏览器",
            os: detectBrowserOs(),
          }),
        );
        ws.send(concatBytes(new Uint8Array([FRAME_CLIENT_HELLO]), payload));
      };

      ws.onerror = () => failHandshake("加密中继 WebSocket 连接失败");

      ws.onclose = () => {
        if (!handshakeResolved) {
          failHandshake("中继连接已断开");
        } else if (!this.closed) {
          this.closed = true;
          this.stopLoops();
          this.renderer.reset();
          this.events.onDisconnected("与被控端的连接已断开");
        }
      };

      ws.onmessage = (ev) => {
        if (typeof ev.data === "string") {
          if (ev.data === "ping") {
            try {
              ws.send("pong");
            } catch {
              // Ignore
            }
          }
          return;
        }
        const bytes = new Uint8Array(ev.data as ArrayBuffer);
        if (bytes.byteLength === 0) return;

        // Serialize async crypto operations strictly in arrival order so AES-GCM sequence numbers stay monotonic
        this.rxChain = this.rxChain.then(async () => {
          if (this.closed) return;
          try {
            if (!serverHelloReceived) {
              if (bytes[0] !== FRAME_SERVER_HELLO) {
                throw new Error("未收到有效的服务端握手帧");
              }
              serverHelloReceived = true;
              const sh = JSON.parse(
                new TextDecoder().decode(bytes.subarray(1)),
              ) as ServerHelloPayload;
              pendingHostDeviceId = sh.host_device_id;
              if (sh.host_device_id !== expectedHostDeviceId) {
                throw new Error(
                  `目标设备身份不匹配（期望 ${expectedHostDeviceId}，实际 ${sh.host_device_id}）`,
                );
              }
              const hostEcdhPub = fromBase64(sh.host_ecdh_pub);
              const salt = fromBase64(sh.salt);
              const hostEd25519Pub = fromBase64(sh.host_ed25519_pub);
              const signature = fromBase64(sh.signature);

              const transcript = await computeTranscript(
                ecdh.publicKeyRaw,
                hostEcdhPub,
                clientNonce,
                salt,
              );
              const sigCheck = await verifyHostEd25519Signature(
                hostEd25519Pub,
                transcript,
                signature,
              );
              if (sigCheck === "invalid") {
                throw new Error("被控端 Ed25519 身份签名校验失败，已中止连接");
              }
              signatureStatus = sigCheck;

              this.cipher = await WebSessionCipher.derive(
                ecdh.privateKey,
                hostEcdhPub,
                salt,
                transcript,
                false,
              );

              this.events.onPhaseChange(
                sh.require_manual_approval
                  ? "正在校验连接码，请等待被控端确认..."
                  : "正在进行端到端身份校验...",
              );

              const proof = await computeWebPinProof(
                pinOrPassword.trim(),
                salt,
                this.cipher.authExporter,
              );
              this.sendControl({
                type: "auth_proof",
                pin_proof: toBase64(proof),
              });
              return;
            }

            if (!this.cipher || bytes[0] !== FRAME_ENCRYPTED) {
              return;
            }
            const plain = await this.cipher.openFrame(bytes);
            if (plain.byteLength === 0) return;

            if (plain[0] === INNER_VIDEO_CHUNK) {
              const frame = this.assembler.pushChunk(plain);
              if (frame) {
                this.renderer.pushFrame(frame);
              }
              return;
            }

            if (plain[0] === INNER_CONTROL) {
              const ctrl = JSON.parse(
                new TextDecoder().decode(plain.subarray(1)),
              ) as HostControlMessage;

              if (ctrl.type === "auth_result") {
                clearTimeout(hsTimeout);
                if (!ctrl.accepted) {
                  failHandshake(ctrl.reason || "连接被被控端拒绝");
                  return;
                }
                this.authenticated = true;
                handshakeResolved = true;
                this.startLoops();
                this.events.onConnected({
                  hostDeviceId: pendingHostDeviceId,
                  hostName: ctrl.host_name,
                  hostOs: ctrl.host_os,
                  displays: ctrl.displays,
                  supportedCodecs: ctrl.supported_codecs,
                  signatureStatus,
                });
                resolve();
              } else if (ctrl.type === "display_list") {
                this.events.onDisplaysUpdated(ctrl.displays);
              } else if (ctrl.type === "cursor_update") {
                this.events.onCursorUpdate(ctrl.visible, ctrl.shape);
              } else if (ctrl.type === "clipboard_text") {
                this.events.onRemoteClipboard(ctrl.text);
              } else if (ctrl.type === "pong") {
                const now = Date.now();
                if (ctrl.sent_at_ms > 0 && now >= ctrl.sent_at_ms) {
                  this.rttMs = now - ctrl.sent_at_ms;
                }
              } else if (ctrl.type === "disconnect") {
                this.closed = true;
                this.stopLoops();
                this.cleanupSockets();
                this.renderer.reset();
                this.events.onDisconnected(ctrl.reason || "被控端结束了会话");
              }
            }
          } catch (err) {
            const message = err instanceof Error ? err.message : String(err);
            if (!handshakeResolved) {
              failHandshake(message);
            } else {
              this.disconnect(message);
            }
          }
        });
      };
    });
  }

  sendControl(payload: Record<string, unknown>): void {
    if (this.closed || !this.cipher || !this.relayWs || this.relayWs.readyState !== WebSocket.OPEN) {
      return;
    }
    const cipher = this.cipher;
    const ws = this.relayWs;
    const jsonBytes = new TextEncoder().encode(JSON.stringify(payload));
    const plain = concatBytes(new Uint8Array([INNER_CONTROL]), jsonBytes);

    this.sendChain = this.sendChain
      .then(async () => {
        if (this.closed || ws.readyState !== WebSocket.OPEN) return;
        const encrypted = await cipher.sealFrame(plain);
        ws.send(encrypted);
      })
      .catch(() => {
        // Handled by socket close
      });
  }

  selectDisplay(
    displayId: number,
    quality: QualityPreset,
    codec: "h264" | "h265" = "h264",
    maxFps?: number | null,
  ): void {
    this.assembler.reset();
    this.renderer.reset();
    this.sendControl({
      type: "select_display",
      display_id: displayId,
      codec,
      quality,
      ...(typeof maxFps === "number" ? { max_fps: maxFps } : {}),
    });
  }

  setMaxFps(maxFps: number | null): void {
    this.sendControl({
      type: "set_max_fps",
      max_fps: maxFps,
    });
  }

  updateViewport(physicalWidth: number, physicalHeight: number, scaleFactor: number): void {
    this.sendControl({
      type: "viewport_update",
      physical_width: Math.round(physicalWidth),
      physical_height: Math.round(physicalHeight),
      scale_factor: scaleFactor,
    });
  }

  sendClipboardText(text: string): void {
    this.sendControl({ type: "clipboard_text", text });
  }

  sendAnnotationUpsert(stroke: AnnotationStroke): void {
    this.sendControl({
      type: "annotation_upsert",
      id: stroke.id,
      display_id: stroke.display_id,
      shape: stroke.shape,
      color_rgba: stroke.color_rgba,
      stroke_width: stroke.stroke_width,
      in_progress: stroke.in_progress,
      hold_ms: stroke.hold_ms,
      fade_ms: stroke.fade_ms,
    });
  }

  sendAnnotationErase(strokeIds: number[]): void {
    if (strokeIds.length === 0) return;
    this.sendControl({
      type: "annotation_erase",
      stroke_ids: strokeIds,
    });
  }

  sendAnnotationClear(displayId: number | null): void {
    this.sendControl({
      type: "annotation_clear",
      display_id: displayId,
    });
  }

  sendSpecialCombo(combo: "ctrl_alt_del" | "lock_screen" | "spotlight_or_start" | "task_switch"): void {
    this.sendControl({ type: "special_combo", combo });
  }

  captureScreenshotDataUrl(): string | null {
    return this.renderer.captureScreenshotDataUrl();
  }

  disconnect(reason = "用户主动断开"): void {
    if (this.closed) return;
    if (this.authenticated) {
      this.sendControl({ type: "disconnect", reason });
    }
    this.closed = true;
    this.stopLoops();
    window.setTimeout(() => this.cleanupSockets(), 60);
    this.renderer.reset();
    this.events.onDisconnected(reason);
  }

  private startLoops(): void {
    this.pingTimer = window.setInterval(() => {
      if (this.closed) return;
      this.pingSeq += 1;
      this.sendControl({ type: "ping", seq: this.pingSeq, sent_at_ms: Date.now() });
      try {
        if (this.relayWs?.readyState === WebSocket.OPEN) {
          this.relayWs.send("ping");
        }
      } catch {
        // Ignore
      }
    }, 2_000);

    this.statsTimer = window.setInterval(() => {
      if (this.closed) return;
      const v = this.renderer.getTelemetry();
      this.events.onTelemetry({ ...v, rttMs: this.rttMs });
    }, 500);
  }

  private stopLoops(): void {
    if (this.pingTimer !== null) {
      clearInterval(this.pingTimer);
      this.pingTimer = null;
    }
    if (this.statsTimer !== null) {
      clearInterval(this.statsTimer);
      this.statsTimer = null;
    }
  }

  private cleanupSockets(): void {
    for (const sock of [this.signalWs, this.relayWs]) {
      if (sock) {
        try {
          sock.close(1000, "closed");
        } catch {
          // Ignore
        }
      }
    }
    this.signalWs = null;
    this.relayWs = null;
  }
}

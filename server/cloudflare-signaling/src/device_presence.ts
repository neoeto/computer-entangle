import { DurableObject } from "cloudflare:workers";
import {
  buildRelayWsUrl,
  computeRelayToken,
  deriveRelayHmacSecret,
  isValidDeviceId,
  isValidSessionId,
  normalizeSessionMode,
  parseStunServers,
  type ClientSignalMessage,
  type Env,
  type ServerSignalMessage,
} from "./protocol";

interface DeviceWsAttachment {
  deviceId: string;
  originUrl: string;
}

/**
 * Per-device Durable Object managing one Entangle node's persistent hibernatable WebSocket.
 *
 * Sharded 1:1 by `DeviceId` (`env.DEVICE_PRESENCE.getByName(deviceId)`) so there is never a
 * single global bottleneck, and idle online computers incur zero DO duration charges thanks
 * to Cloudflare's WebSocket Hibernation API.
 */
export class DevicePresenceDO extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    // Automatically reply to heartbeat pings without waking the DO from hibernation.
    this.ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  override async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const deviceId = url.searchParams.get("device_id") ?? "";
    if (!isValidDeviceId(deviceId)) {
      return Response.json({ error: "invalid device_id" }, { status: 400 });
    }

    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return Response.json({ error: "expected websocket upgrade" }, { status: 426 });
    }

    // Close any stale socket for this device_id cleanly (latest connection wins).
    for (const existing of this.ctx.getWebSockets(deviceId)) {
      try {
        existing.close(1000, "superseded by newer connection");
      } catch {
        // Ignore already-closed sockets
      }
    }

    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);

    this.ctx.acceptWebSocket(server, [deviceId]);
    const attachment: DeviceWsAttachment = {
      deviceId,
      originUrl: url.origin,
    };
    server.serializeAttachment(attachment);

    const welcome: ServerSignalMessage = {
      type: "registered",
      device_id: deviceId,
      stun_servers: parseStunServers(this.env.STUN_SERVERS),
    };
    server.send(JSON.stringify(welcome));

    return new Response(null, { status: 101, webSocket: client });
  }

  /** RPC method: check whether this device currently has an active signaling WebSocket. */
  async isOnline(deviceId: string): Promise<boolean> {
    return this.ctx.getWebSockets(deviceId).length > 0;
  }

  /** RPC method: deliver a signaling message from another DevicePresenceDO to this device. */
  async deliverSignal(deviceId: string, msg: ServerSignalMessage): Promise<boolean> {
    const sockets = this.ctx.getWebSockets(deviceId);
    if (sockets.length === 0) {
      return false;
    }
    const payload = JSON.stringify(msg);
    let delivered = false;
    for (const ws of sockets) {
      try {
        ws.send(payload);
        delivered = true;
      } catch {
        // Skip broken sockets; webSocketClose will clean them up.
      }
    }
    return delivered;
  }

  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message !== "string") {
      return;
    }
    if (message === "ping") {
      ws.send("pong");
      return;
    }

    const meta = ws.deserializeAttachment() as DeviceWsAttachment | null;
    if (!meta) {
      ws.close(1011, "missing attachment");
      return;
    }

    let parsed: ClientSignalMessage;
    try {
      parsed = JSON.parse(message) as ClientSignalMessage;
    } catch {
      this.sendError(ws, "malformed JSON signaling payload");
      return;
    }

    if (!isValidDeviceId(parsed.target_device_id)) {
      this.sendError(ws, `invalid target_device_id: ${parsed.target_device_id}`);
      return;
    }

    const targetStub = this.env.DEVICE_PRESENCE.getByName(parsed.target_device_id);

    switch (parsed.type) {
      case "query_online": {
        const online = await targetStub.isOnline(parsed.target_device_id);
        const resp: ServerSignalMessage = {
          type: "online_status",
          target_device_id: parsed.target_device_id,
          online,
        };
        ws.send(JSON.stringify(resp));
        return;
      }

      case "offer": {
        if (!isValidSessionId(parsed.session_id)) {
          this.sendError(ws, "invalid session_id", parsed.session_id);
          return;
        }
        const relayToken = await computeRelayToken(
          parsed.session_id,
          deriveRelayHmacSecret(this.env),
        );
        const relayUrl = buildRelayWsUrl(meta.originUrl, parsed.session_id);

        const delivered = await targetStub.deliverSignal(parsed.target_device_id, {
          type: "offer",
          session_id: parsed.session_id,
          from_device_id: meta.deviceId,
          candidates: parsed.candidates,
          relay_url: relayUrl,
          relay_token: relayToken,
          mode: normalizeSessionMode(parsed.mode),
        });

        if (!delivered) {
          this.sendError(
            ws,
            `目标设备 ${parsed.target_device_id} 当前未连接到公网信令服务器`,
            parsed.session_id,
          );
        }
        return;
      }

      case "answer": {
        if (!isValidSessionId(parsed.session_id)) {
          this.sendError(ws, "invalid session_id", parsed.session_id);
          return;
        }
        const relayToken = await computeRelayToken(
          parsed.session_id,
          deriveRelayHmacSecret(this.env),
        );
        const relayUrl = buildRelayWsUrl(meta.originUrl, parsed.session_id);

        const delivered = await targetStub.deliverSignal(parsed.target_device_id, {
          type: "answer",
          session_id: parsed.session_id,
          from_device_id: meta.deviceId,
          candidates: parsed.candidates,
          relay_url: relayUrl,
          relay_token: relayToken,
          mode: normalizeSessionMode(parsed.mode),
        });

        if (!delivered) {
          this.sendError(
            ws,
            `发起端 ${parsed.target_device_id} 已离线`,
            parsed.session_id,
          );
        }
        return;
      }

      case "candidate": {
        if (!isValidSessionId(parsed.session_id)) {
          return;
        }
        await targetStub.deliverSignal(parsed.target_device_id, {
          type: "candidate",
          session_id: parsed.session_id,
          from_device_id: meta.deviceId,
          candidate: parsed.candidate,
        });
        return;
      }
    }
  }

  override async webSocketClose(
    ws: WebSocket,
    code: number,
    reason: string,
  ): Promise<void> {
    try {
      ws.close(code, reason);
    } catch {
      // Already closed
    }
  }

  override async webSocketError(ws: WebSocket): Promise<void> {
    try {
      ws.close(1011, "websocket error");
    } catch {
      // Ignore
    }
  }

  private sendError(ws: WebSocket, message: string, sessionId?: string): void {
    const err: ServerSignalMessage = {
      type: "error",
      session_id: sessionId,
      message,
    };
    ws.send(JSON.stringify(err));
  }
}

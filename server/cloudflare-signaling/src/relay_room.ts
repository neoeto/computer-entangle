import { DurableObject } from "cloudflare:workers";
import {
  computeRelayToken,
  deriveRelayHmacSecret,
  isValidSessionId,
  timingSafeStringEqual,
  type Env,
} from "./protocol";

type RelayRole = "controller" | "host";

interface RelayWsAttachment {
  role: RelayRole;
  sessionId: string;
}

/**
 * Maximum binary WebSocket frame forwarded per message (960 KiB, safely below Cloudflare Workers'
 * 1 MiB per-message limit while accommodating encrypted WebClient H.264/H.265 video chunks).
 */
const MAX_RELAY_DATAGRAM_BYTES = 960 * 1024;

/**
 * Per-session Durable Object acting as an opaque encrypted packet relay over WSS (port 443).
 *
 * Whenever direct UDP NAT hole-punching is blocked (symmetric NAT, strict corporate firewalls)
 * or still in progress, Controller and Host forward encrypted QUIC datagrams as binary WebSocket
 * frames through this room. TLS 1.3 mTLS terminates strictly between the two endpoints, so this
 * Durable Object can never decrypt screen, audio, keyboard, or file contents.
 */
export class RelayRoomDO extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  override async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const sessionId = decodeURIComponent(url.pathname.replace(/^\/relay\//, ""));
    const roleParam = url.searchParams.get("role");
    const token = url.searchParams.get("token") ?? "";

    if (!isValidSessionId(sessionId)) {
      return Response.json({ error: "invalid session_id" }, { status: 400 });
    }
    if (roleParam !== "controller" && roleParam !== "host") {
      return Response.json({ error: "role must be controller or host" }, { status: 400 });
    }

    const expectedToken = await computeRelayToken(sessionId, deriveRelayHmacSecret(this.env));
    if (!timingSafeStringEqual(token, expectedToken)) {
      return Response.json({ error: "unauthorized relay token" }, { status: 401 });
    }

    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return Response.json({ error: "expected websocket upgrade" }, { status: 426 });
    }

    const role: RelayRole = roleParam;
    // Replace any stale socket for the same role in this room.
    for (const existing of this.ctx.getWebSockets(role)) {
      try {
        existing.close(1000, "replaced");
      } catch {
        // Ignore
      }
    }

    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);

    this.ctx.acceptWebSocket(server, [role]);
    const attachment: RelayWsAttachment = { role, sessionId };
    server.serializeAttachment(attachment);

    return new Response(null, { status: 101, webSocket: client });
  }

  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message === "string") {
      if (message === "ping") {
        ws.send("pong");
      }
      return;
    }

    if (message.byteLength === 0 || message.byteLength > MAX_RELAY_DATAGRAM_BYTES) {
      return;
    }

    const meta = ws.deserializeAttachment() as RelayWsAttachment | null;
    if (!meta) {
      return;
    }

    const peerRole: RelayRole = meta.role === "controller" ? "host" : "controller";
    const peerSockets = this.ctx.getWebSockets(peerRole);
    for (const peer of peerSockets) {
      try {
        peer.send(message);
      } catch {
        // Ignore dead socket; webSocketClose will clean up.
      }
    }
  }

  override async webSocketClose(ws: WebSocket, code: number, reason: string): Promise<void> {
    try {
      ws.close(code, reason);
    } catch {
      // Ignore
    }
  }

  override async webSocketError(ws: WebSocket): Promise<void> {
    try {
      ws.close(1011, "relay websocket error");
    } catch {
      // Ignore
    }
  }
}

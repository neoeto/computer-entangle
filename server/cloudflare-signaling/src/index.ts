import { DevicePresenceDO } from "./device_presence";
import { RelayRoomDO } from "./relay_room";
import {
  CORS_HEADERS,
  isValidDeviceId,
  isValidSessionId,
  parseStunServers,
  timingSafeStringEqual,
  withCors,
  type Env,
} from "./protocol";

export { DevicePresenceDO, RelayRoomDO };

function checkAuthToken(request: Request, env: Env): boolean {
  const configured = env.SIGNALING_TOKEN;
  if (!configured || configured.length === 0) {
    return true;
  }
  const url = new URL(request.url);
  const queryToken = url.searchParams.get("token");
  const authHeader = request.headers.get("Authorization");
  const bearerToken = authHeader?.startsWith("Bearer ")
    ? authHeader.slice("Bearer ".length)
    : null;
  const candidate = bearerToken ?? queryToken ?? "";
  return timingSafeStringEqual(candidate, configured);
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    try {
      const url = new URL(request.url);

      if (request.method === "OPTIONS") {
        return new Response(null, { status: 204, headers: CORS_HEADERS });
      }

      if (url.pathname === "/health") {
        return withCors(
          Response.json({
            status: "ok",
            service: "computer-entangle-signaling",
            web_client_enabled: Boolean(env.ASSETS),
            stun_servers: parseStunServers(env.STUN_SERVERS),
          }),
        );
      }

      // Per-session encrypted QUIC/WebClient relay WebSocket (authorized by ephemeral HMAC room token)
      if (url.pathname.startsWith("/relay/")) {
        const sessionId = decodeURIComponent(url.pathname.slice("/relay/".length));
        if (!isValidSessionId(sessionId)) {
          return withCors(Response.json({ error: "invalid session_id" }, { status: 400 }));
        }
        const stub = env.RELAY_ROOM.getByName(sessionId);
        return stub.fetch(request);
      }

      // Signaling & status API routes respect optional `SIGNALING_TOKEN` secret.
      const isApiOrWs =
        url.pathname === "/ws" || url.pathname.startsWith("/api/");
      if (isApiOrWs) {
        if (!checkAuthToken(request, env)) {
          return withCors(Response.json({ error: "unauthorized" }, { status: 401 }));
        }

        // Persistent per-device signaling WebSocket
        if (url.pathname === "/ws") {
          const deviceId = url.searchParams.get("device_id") ?? "";
          if (!isValidDeviceId(deviceId)) {
            return withCors(Response.json({ error: "invalid device_id" }, { status: 400 }));
          }
          const stub = env.DEVICE_PRESENCE.getByName(deviceId);
          return stub.fetch(request);
        }

        // Batch online-presence check for address books (up to 100 devices per call)
        if (url.pathname === "/api/status/batch" && request.method === "POST") {
          let body: { device_ids?: unknown };
          try {
            body = (await request.json()) as { device_ids?: unknown };
          } catch {
            return withCors(Response.json({ error: "invalid JSON body" }, { status: 400 }));
          }
          if (!Array.isArray(body.device_ids)) {
            return withCors(Response.json({ error: "device_ids must be an array" }, { status: 400 }));
          }
          const uniqueIds = Array.from(
            new Set(
              body.device_ids
                .filter((id): id is string => typeof id === "string" && isValidDeviceId(id))
                .slice(0, 100),
            ),
          );
          const entries = await Promise.all(
            uniqueIds.map(async (deviceId) => {
              const stub = env.DEVICE_PRESENCE.getByName(deviceId);
              const online = await stub.isOnline(deviceId);
              return [deviceId, online] as const;
            }),
          );
          return withCors(
            Response.json({
              statuses: Object.fromEntries(entries),
              checked_at_ms: Date.now(),
            }),
          );
        }

        // Lightweight online-presence check
        if (url.pathname.startsWith("/api/status/")) {
          const deviceId = decodeURIComponent(url.pathname.slice("/api/status/".length));
          if (!isValidDeviceId(deviceId)) {
            return withCors(Response.json({ error: "invalid device_id" }, { status: 400 }));
          }
          const stub = env.DEVICE_PRESENCE.getByName(deviceId);
          const online = await stub.isOnline(deviceId);
          return withCors(Response.json({ device_id: deviceId, online }));
        }

        return withCors(Response.json({ error: "not found" }, { status: 404 }));
      }

      // Serve built Web Client SPA static assets when bound via `wrangler.jsonc` `assets`.
      if (env.ASSETS) {
        return env.ASSETS.fetch(request);
      }

      return withCors(Response.json({ error: "not found" }, { status: 404 }));
    } catch (err) {
      console.error(JSON.stringify({ event: "worker_error", error: String(err) }));
      return withCors(Response.json({ error: "internal server error" }, { status: 500 }));
    }
  },
} satisfies ExportedHandler<Env>;

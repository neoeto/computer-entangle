/**
 * Shared JSON signaling protocol between Rust `entangle-transport` clients
 * and the Cloudflare Workers + Durable Objects signaling/relay server.
 *
 * All media/control payloads remain end-to-end encrypted inside QUIC (TLS 1.3 mTLS);
 * this signaling protocol only coordinates candidate exchange and opaque relay rooms.
 */

export type CandidateKind = "host" | "srflx" | "prflx" | "relay";

export interface WireCandidate {
  addr: string;
  kind: CandidateKind;
  priority: number;
}

export type ClientSignalMessage =
  | {
      type: "offer";
      session_id: string;
      target_device_id: string;
      candidates: WireCandidate[];
    }
  | {
      type: "answer";
      session_id: string;
      target_device_id: string;
      candidates: WireCandidate[];
    }
  | {
      type: "candidate";
      session_id: string;
      target_device_id: string;
      candidate: WireCandidate;
    }
  | {
      type: "query_online";
      target_device_id: string;
    };

export type ServerSignalMessage =
  | {
      type: "registered";
      device_id: string;
      stun_servers: string[];
    }
  | {
      type: "offer";
      session_id: string;
      from_device_id: string;
      candidates: WireCandidate[];
      relay_url: string;
      relay_token: string;
    }
  | {
      type: "answer";
      session_id: string;
      from_device_id: string;
      candidates: WireCandidate[];
      relay_url: string;
      relay_token: string;
    }
  | {
      type: "candidate";
      session_id: string;
      from_device_id: string;
      candidate: WireCandidate;
    }
  | {
      type: "online_status";
      target_device_id: string;
      online: boolean;
    }
  | {
      type: "error";
      session_id?: string;
      message: string;
    };

export interface Env {
  DEVICE_PRESENCE: DurableObjectNamespace<import("./device_presence").DevicePresenceDO>;
  RELAY_ROOM: DurableObjectNamespace<import("./relay_room").RelayRoomDO>;
  /** Comma-separated STUN server URIs returned to connecting nodes. */
  STUN_SERVERS?: string;
  /** Optional shared secret (configure via `wrangler secret put SIGNALING_TOKEN`). */
  SIGNALING_TOKEN?: string;
  /** Optional HMAC signing key for ephemeral relay room tokens (`wrangler secret put RELAY_HMAC_SECRET`). */
  RELAY_HMAC_SECRET?: string;
}

export const DEVICE_ID_PATTERN = /^ENT-\d{3}-\d{3}-\d{3}$/;
export const SESSION_ID_PATTERN = /^[a-fA-F0-9-]{8,64}$/;

export function isValidDeviceId(id: string): boolean {
  return DEVICE_ID_PATTERN.test(id);
}

export function isValidSessionId(id: string): boolean {
  return SESSION_ID_PATTERN.test(id);
}

export function parseStunServers(raw: string | undefined): string[] {
  if (!raw) {
    return ["stun:stun.l.google.com:19302", "stun:stun.cloudflare.com:3478"];
  }
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
}

/**
 * Constant-time string comparison using Web Crypto `timingSafeEqual`
 * (or constant-time XOR fallback in non-workerd unit test runtimes).
 */
export function timingSafeStringEqual(a: string, b: string): boolean {
  const enc = new TextEncoder();
  const ab = enc.encode(a);
  const bb = enc.encode(b);
  if (ab.byteLength !== bb.byteLength) {
    return false;
  }
  const subtle = crypto.subtle as SubtleCrypto & {
    timingSafeEqual?: (x: ArrayBufferView, y: ArrayBufferView) => boolean;
  };
  if (typeof subtle.timingSafeEqual === "function") {
    return subtle.timingSafeEqual(ab, bb);
  }
  let diff = 0;
  for (let i = 0; i < ab.length; i++) {
    diff |= ab[i] ^ bb[i];
  }
  return diff === 0;
}

/**
 * Derive an ephemeral HMAC-SHA256 room token authorizing both peers to join `/relay/:sessionId`.
 */
export async function computeRelayToken(
  sessionId: string,
  secret: string,
): Promise<string> {
  const enc = new TextEncoder();
  const key = await crypto.subtle.importKey(
    "raw",
    enc.encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const sig = await crypto.subtle.sign("HMAC", key, enc.encode(`entangle-relay:${sessionId}`));
  return Array.from(new Uint8Array(sig))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

export function deriveRelayHmacSecret(env: Env): string {
  return env.RELAY_HMAC_SECRET || env.SIGNALING_TOKEN || "entangle-ephemeral-dev-relay-key";
}

export function buildRelayWsUrl(originUrl: string, sessionId: string): string {
  const url = new URL(originUrl);
  url.protocol = url.protocol === "http:" ? "ws:" : "wss:";
  url.pathname = `/relay/${encodeURIComponent(sessionId)}`;
  url.search = "";
  return url.toString();
}

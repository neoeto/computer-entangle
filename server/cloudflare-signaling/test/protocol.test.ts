import { describe, expect, it } from "vitest";
import {
  buildRelayWsUrl,
  computeRelayToken,
  isValidDeviceId,
  isValidSessionId,
  normalizeSessionMode,
  parseStunServers,
  timingSafeStringEqual,
  withCors,
} from "../src/protocol";

describe("cloudflare signaling protocol helpers", () => {
  it("validates device IDs and session IDs strictly", () => {
    expect(isValidDeviceId("ENT-123-456-789")).toBe(true);
    expect(isValidDeviceId("ENT-12-456-789")).toBe(false);
    expect(isValidDeviceId("../etc/passwd")).toBe(false);

    expect(isValidSessionId("550e8400-e29b-41d4-a716-446655440000")).toBe(true);
    expect(isValidSessionId("short")).toBe(false);
    expect(isValidSessionId("bad/session")).toBe(false);
  });

  it("derives deterministic HMAC relay tokens and builds wss relay URLs", async () => {
    const t1 = await computeRelayToken("550e8400-e29b-41d4-a716-446655440000", "secret-key");
    const t2 = await computeRelayToken("550e8400-e29b-41d4-a716-446655440000", "secret-key");
    const t3 = await computeRelayToken("550e8400-e29b-41d4-a716-446655440000", "other-key");

    expect(t1).toHaveLength(64);
    expect(timingSafeStringEqual(t1, t2)).toBe(true);
    expect(timingSafeStringEqual(t1, t3)).toBe(false);

    expect(
      buildRelayWsUrl("https://entangle.example.workers.dev/ws?device_id=ENT-111-222-333", "abcd-1234"),
    ).toBe("wss://entangle.example.workers.dev/relay/abcd-1234");
    expect(buildRelayWsUrl("http://127.0.0.1:8787/ws", "abcd-1234")).toBe(
      "ws://127.0.0.1:8787/relay/abcd-1234",
    );
  });

  it("parses STUN server lists with sensible defaults", () => {
    expect(parseStunServers(undefined)).toHaveLength(2);
    expect(parseStunServers("stun:a.example:3478, stun:b.example:3478")).toEqual([
      "stun:a.example:3478",
      "stun:b.example:3478",
    ]);
  });

  it("normalizes session modes and attaches CORS headers for Web Client", () => {
    expect(normalizeSessionMode("web")).toBe("web");
    expect(normalizeSessionMode("quic")).toBe("quic");
    expect(normalizeSessionMode(undefined)).toBe("quic");
    expect(normalizeSessionMode("unknown")).toBe("quic");

    const resp = withCors(Response.json({ ok: true }));
    expect(resp.headers.get("Access-Control-Allow-Origin")).toBe("*");
    expect(resp.headers.get("Access-Control-Allow-Headers")).toContain("Authorization");
  });
});

import { describe, expect, it } from "vitest";
import {
  ANNOTATION_COLOR_PRESETS,
  AnnotationStore,
  DEFAULT_ANNOTATION_FADE_MS,
  DEFAULT_ANNOTATION_HOLD_MS,
  DEFAULT_ANNOTATION_STROKE_WIDTH,
  DEFAULT_ERASER_RADIUS,
  MAX_ANNOTATION_POINTS,
  appendFreehandPoint,
  cloneAnnotationStroke,
  type AnnotationStroke,
} from "../src/annotation";
import {
  INNER_VIDEO_CHUNK,
  WebSessionCipher,
  computeTranscript,
  computeWebPinProof,
  generateEcdhKeyPair,
  randomBytes,
} from "../src/crypto";
import {
  classifyWheelEvent,
  computeTouchPinchDelta,
  isSupportedW3cKeyCode,
  mapClientCoordsToNormalized,
  mapMouseButton,
} from "../src/input";
import { buildLanDirectWsUrl } from "../src/session";
import { cycleWebThemeMode, isWebThemeMode, resolveWebTheme, themeModeLabel } from "../src/theme";
import { VideoChunkAssembler, parseH264CodecFromAnnexB } from "../src/video";

describe("web-client E2EE crypto (entangle-web-v1)", () => {
  it("performs ECDH P-256 + HKDF-SHA-256 + AES-256-GCM bidirectional framing with replay protection", async () => {
    const client = await generateEcdhKeyPair();
    const host = await generateEcdhKeyPair();
    const clientNonce = randomBytes(32);
    const salt = randomBytes(32);
    const transcript = await computeTranscript(
      client.publicKeyRaw,
      host.publicKeyRaw,
      clientNonce,
      salt,
    );

    const clientCipher = await WebSessionCipher.derive(
      client.privateKey,
      host.publicKeyRaw,
      salt,
      transcript,
      false,
    );
    const hostCipher = await WebSessionCipher.derive(
      host.privateKey,
      client.publicKeyRaw,
      salt,
      transcript,
      true,
    );

    expect(Array.from(clientCipher.authExporter)).toEqual(Array.from(hostCipher.authExporter));

    const proof1 = await computeWebPinProof("482910", salt, clientCipher.authExporter);
    const proof2 = await computeWebPinProof("482910", salt, hostCipher.authExporter);
    const proofWrong = await computeWebPinProof("000000", salt, hostCipher.authExporter);
    expect(Array.from(proof1)).toEqual(Array.from(proof2));
    expect(Array.from(proof1)).not.toEqual(Array.from(proofWrong));

    const msg = new TextEncoder().encode("hello encrypted remote desktop");
    const sealed = await clientCipher.sealFrame(msg);
    const opened = await hostCipher.openFrame(sealed);
    expect(new TextDecoder().decode(opened)).toBe("hello encrypted remote desktop");

    // Replayed sequence number must be rejected
    await expect(hostCipher.openFrame(sealed)).rejects.toThrow(/Replayed/);

    // Reverse direction Host -> Client
    const reply = new TextEncoder().encode("ack from host");
    const sealedReply = await hostCipher.sealFrame(reply);
    const openedReply = await clientCipher.openFrame(sealedReply);
    expect(new TextDecoder().decode(openedReply)).toBe("ack from host");
  });
});

describe("web-client WebCodecs video helpers", () => {
  it("parses H.264 SPS NAL into RFC 6381 avc1 codec string", () => {
    // 4-byte Annex-B start code + SPS NAL (0x67) + High Profile (0x64) + compat (0x00) + Level 4.0 (0x28)
    const sample = new Uint8Array([0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0xac, 0xd9]);
    expect(parseH264CodecFromAnnexB(sample)).toBe("avc1.640028");
  });

  it("reassembles multi-chunk binary video frames cleanly", () => {
    const assembler = new VideoChunkAssembler();

    const makeChunk = (idx: number, total: number, body: Uint8Array): Uint8Array => {
      const out = new Uint8Array(1 + 26 + body.length);
      out[0] = INNER_VIDEO_CHUNK;
      const dv = new DataView(out.buffer, 1, 26);
      dv.setUint32(0, 1, false); // displayId
      dv.setUint8(4, 1); // H264
      dv.setUint8(5, 1); // keyframe
      dv.setUint32(6, 42, false); // frameId
      dv.setBigUint64(10, 123456n, false); // ptsUs
      dv.setUint16(18, 1920, false);
      dv.setUint16(20, 1080, false);
      dv.setUint16(22, idx, false);
      dv.setUint16(24, total, false);
      out.set(body, 27);
      return out;
    };

    expect(assembler.pushChunk(makeChunk(0, 2, new Uint8Array([1, 2, 3])))).toBeNull();
    const frame = assembler.pushChunk(makeChunk(1, 2, new Uint8Array([4, 5])));
    expect(frame).not.toBeNull();
    expect(frame?.frameId).toBe(42);
    expect(frame?.isKeyframe).toBe(true);
    expect(frame?.width).toBe(1920);
    expect(frame?.height).toBe(1080);
    expect(Array.from(frame?.data ?? [])).toEqual([1, 2, 3, 4, 5]);
  });
});

describe("web-client input mapping", () => {
  it("normalizes pointer coordinates and clamps outside bounds", () => {
    const rect = { left: 100, top: 50, width: 800, height: 400 };
    expect(mapClientCoordsToNormalized(500, 250, rect)).toEqual({ nx: 0.5, ny: 0.5 });
    expect(mapClientCoordsToNormalized(0, 999, rect)).toEqual({ nx: 0, ny: 1 });
    expect(mapMouseButton(0)).toBe("left");
    expect(mapMouseButton(2)).toBe("right");
    expect(mapMouseButton(3)).toBe("back");
    expect(mapMouseButton(4)).toBe("forward");
    expect(isSupportedW3cKeyCode("KeyA")).toBe(true);
    expect(isSupportedW3cKeyCode("MetaLeft")).toBe(true);
    expect(isSupportedW3cKeyCode("UnknownKey")).toBe(false);
  });

  it("classifies pixel smooth scroll, line scroll, ctrl+wheel pinch, and touch pinch", () => {
    const smooth = classifyWheelEvent({ ctrlKey: false, deltaMode: 0, deltaX: 4.5, deltaY: -12.5 });
    expect(smooth).toEqual({ kind: "scroll", dx: 4.5, dy: 12.5, unit: "pixel", pinchDelta: 0 });

    const notched = classifyWheelEvent({ ctrlKey: false, deltaMode: 1, deltaX: 0, deltaY: 3 });
    expect(notched).toEqual({ kind: "scroll", dx: 0, dy: -3, unit: "line", pinchDelta: 0 });

    const pinchIn = classifyWheelEvent({ ctrlKey: true, deltaMode: 0, deltaX: 0, deltaY: -10 });
    expect(pinchIn.kind).toBe("pinch");
    expect(pinchIn.pinchDelta).toBeCloseTo(0.1, 5);

    expect(computeTouchPinchDelta(100, 120)).toBeCloseTo(0.2, 5);
    expect(computeTouchPinchDelta(100, 80)).toBeCloseTo(-0.2, 5);
    expect(computeTouchPinchDelta(0, 100)).toBe(0);
  });

  it("builds LAN direct WebSocket URLs matching page protocol", () => {
    expect(buildLanDirectWsUrl("https://192.168.1.25:29481")).toBe(
      "wss://192.168.1.25:29481/lan-ws",
    );
    expect(buildLanDirectWsUrl("http://127.0.0.1:29481")).toBe(
      "ws://127.0.0.1:29481/lan-ws",
    );
  });
});

describe("web-client theme switching", () => {
  it("resolves dark, light, and system preferences accurately", () => {
    expect(resolveWebTheme("dark", true)).toBe("dark");
    expect(resolveWebTheme("dark", false)).toBe("dark");
    expect(resolveWebTheme("light", true)).toBe("light");
    expect(resolveWebTheme("light", false)).toBe("light");
    expect(resolveWebTheme("system", true)).toBe("light");
    expect(resolveWebTheme("system", false)).toBe("dark");
  });

  it("cycles theme modes and validates persisted values", () => {
    expect(cycleWebThemeMode("dark")).toBe("light");
    expect(cycleWebThemeMode("light")).toBe("system");
    expect(cycleWebThemeMode("system")).toBe("dark");
    expect(isWebThemeMode("light")).toBe(true);
    expect(isWebThemeMode("invalid")).toBe(false);
    expect(themeModeLabel("light")).toBe("浅色");
  });
});

describe("web-client screen annotations", () => {
  const makeStroke = (
    id: number,
    displayId: number,
    inProgress: boolean,
  ): AnnotationStroke => ({
    id,
    display_id: displayId,
    shape: {
      kind: "ellipse",
      start: { x: 0.2, y: 0.2 },
      end: { x: 0.6, y: 0.6 },
    },
    color_rgba: [...ANNOTATION_COLOR_PRESETS[0].rgba],
    stroke_width: DEFAULT_ANNOTATION_STROKE_WIDTH,
    in_progress: inProgress,
    hold_ms: 3_000,
    fade_ms: 1_000,
  });

  it("tracks hold + quadratic ease-out fade lifecycle and display-scoped clearing", () => {
    const store = new AnnotationStore();
    store.upsert(makeStroke(1, 10, true), 1_000);
    // While dragging: stays full opacity during drag
    expect(store.activeForDisplay(10, 6_000)[0]?.opacity).toBe(1);
    // Stale in-progress stroke expires automatically after 15s + fade_ms
    expect(store.activeForDisplay(10, 18_000)).toHaveLength(0);

    // Complete stroke at t = 2_000
    store.upsert(makeStroke(1, 10, false), 2_000);
    expect(store.activeForDisplay(10, 4_900)[0]?.opacity).toBe(1);
    // Halfway through 1_000ms fade: remaining = 0.5, quadratic ease-out = 0.25
    expect(store.activeForDisplay(10, 5_500)[0]?.opacity).toBeCloseTo(0.25, 2);
    // Expired after hold + fade
    expect(store.pruneExpired(6_100)).toBe(false);
    expect(store.isEmpty()).toBe(true);

    // Clear respects display isolation
    store.upsert(makeStroke(2, 1, false), 10_000);
    store.upsert(makeStroke(3, 2, false), 10_000);
    store.clear(1);
    expect(store.activeForDisplay(1, 10_100)).toHaveLength(0);
    expect(store.activeForDisplay(2, 10_100)).toHaveLength(1);
  });

  it("keeps persistent strokes forever and supports eraser hit-testing and clearAll", () => {
    const store = new AnnotationStore();
    store.upsert(
      {
        id: 1,
        display_id: 1,
        shape: { kind: "ellipse", start: { x: 0.2, y: 0.2 }, end: { x: 0.6, y: 0.6 } },
        color_rgba: [...ANNOTATION_COLOR_PRESETS[0].rgba],
        stroke_width: DEFAULT_ANNOTATION_STROKE_WIDTH,
        in_progress: false,
        hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
        fade_ms: DEFAULT_ANNOTATION_FADE_MS,
      },
      1_000,
    );
    store.upsert(
      {
        id: 2,
        display_id: 1,
        shape: { kind: "arrow", start: { x: 0.1, y: 0.8 }, end: { x: 0.4, y: 0.8 } },
        color_rgba: [...ANNOTATION_COLOR_PRESETS[1].rgba],
        stroke_width: DEFAULT_ANNOTATION_STROKE_WIDTH,
        in_progress: false,
        hold_ms: 0,
        fade_ms: 0,
      },
      1_000,
    );
    store.upsert(
      {
        id: 3,
        display_id: 1,
        shape: {
          kind: "freehand",
          points: [
            { x: 0.75, y: 0.2 },
            { x: 0.85, y: 0.4 },
          ],
        },
        color_rgba: [...ANNOTATION_COLOR_PRESETS[2].rgba],
        stroke_width: DEFAULT_ANNOTATION_STROKE_WIDTH,
        in_progress: false,
        hold_ms: 0,
        fade_ms: 0,
      },
      1_000,
    );

    expect(DEFAULT_ANNOTATION_HOLD_MS).toBe(0);
    expect(store.hasExpiringStrokes()).toBe(false);
    // Still full opacity hours later
    const hoursLater = 1_000 + 3_600_000;
    expect(store.pruneExpired(hoursLater)).toBe(true);
    expect(store.activeForDisplay(1, hoursLater)).toHaveLength(3);
    expect(store.activeForDisplay(1, hoursLater)[0]?.opacity).toBe(1);

    // Center of large ellipse does not erase its perimeter
    expect(
      store.hitTestIds(1, { x: 0.4, y: 0.4 }, { x: 0.4, y: 0.4 }, 16 / 9, DEFAULT_ERASER_RADIUS),
    ).toEqual([]);
    // Dragging across ellipse top edge hits stroke 1
    expect(
      store.hitTestIds(1, { x: 0.4, y: 0.18 }, { x: 0.4, y: 0.22 }, 16 / 9, DEFAULT_ERASER_RADIUS),
    ).toEqual([1]);
    // Dragging across arrow hits stroke 2
    expect(
      store.hitTestIds(1, { x: 0.25, y: 0.78 }, { x: 0.25, y: 0.82 }, 16 / 9, DEFAULT_ERASER_RADIUS),
    ).toEqual([2]);
    // Clicking freehand stroke hits stroke 3
    expect(
      store.hitTestIds(1, { x: 0.8, y: 0.3 }, { x: 0.8, y: 0.3 }, 16 / 9, DEFAULT_ERASER_RADIUS),
    ).toEqual([3]);

    expect(store.erase([2])).toBe(true);
    expect(store.activeForDisplay(1, hoursLater).map((s) => s.stroke.id)).toEqual([1, 3]);

    store.clearAll();
    expect(store.isEmpty()).toBe(true);
  });

  it("filters close freehand points, clamps bounds, and respects MAX_ANNOTATION_POINTS", () => {
    const pts = [{ x: 0.5, y: 0.5 }];
    // Too close: ignored
    expect(appendFreehandPoint(pts, { x: 0.501, y: 0.501 })).toBe(false);
    expect(pts).toHaveLength(1);

    // Out-of-bounds point is clamped to [0, 1]
    expect(appendFreehandPoint(pts, { x: 1.5, y: -0.2 })).toBe(true);
    expect(pts[1]).toEqual({ x: 1, y: 0 });

    // Respects MAX_ANNOTATION_POINTS cap
    for (let i = 0; i < MAX_ANNOTATION_POINTS + 20; i++) {
      appendFreehandPoint(pts, { x: (i % 2 === 0 ? 0.1 : 0.9), y: (i % 10) / 10 });
    }
    expect(pts).toHaveLength(MAX_ANNOTATION_POINTS);

    // Deep clone isolates points array from later mutations
    const original: AnnotationStroke = {
      id: 7,
      display_id: 1,
      shape: { kind: "freehand", points: [{ x: 0.1, y: 0.2 }] },
      color_rgba: [...ANNOTATION_COLOR_PRESETS[2].rgba],
      stroke_width: DEFAULT_ANNOTATION_STROKE_WIDTH,
      in_progress: true,
      hold_ms: DEFAULT_ANNOTATION_HOLD_MS,
      fade_ms: DEFAULT_ANNOTATION_FADE_MS,
    };
    const cloned = cloneAnnotationStroke(original);
    if (original.shape.kind === "freehand") {
      original.shape.points.push({ x: 0.9, y: 0.9 });
    }
    expect(cloned.shape.kind === "freehand" && cloned.shape.points).toHaveLength(1);
  });
});

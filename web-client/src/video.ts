/**
 * WebCodecs Annex-B H.264/H.265 video chunk reassembler and zero-copy Canvas renderer.
 */

export interface ReassembledVideoFrame {
  displayId: number;
  codec: "h264" | "h265";
  isKeyframe: boolean;
  frameId: number;
  ptsUs: number;
  width: number;
  height: number;
  data: Uint8Array;
}

export interface VideoTelemetry {
  fps: number;
  kbps: number;
  width: number;
  height: number;
  codecLabel: string;
}

const VIDEO_CHUNK_HEADER_LEN = 26;

interface PendingFrame {
  displayId: number;
  codec: "h264" | "h265";
  isKeyframe: boolean;
  frameId: number;
  ptsUs: number;
  width: number;
  height: number;
  chunkCount: number;
  receivedCount: number;
  chunks: (Uint8Array | undefined)[];
}

/**
 * Parse an H.264 Annex-B byte stream for its SPS NAL (`nal_type === 7`) and produce an exact
 * RFC 6381 `avc1.PPCCLL` codec string for `WebCodecs VideoDecoder.configure()`.
 */
export function parseH264CodecFromAnnexB(data: Uint8Array): string {
  for (let i = 0; i + 7 < data.length; i++) {
    let nalStart = -1;
    if (
      data[i] === 0 &&
      data[i + 1] === 0 &&
      data[i + 2] === 0 &&
      data[i + 3] === 1
    ) {
      nalStart = i + 4;
    } else if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1) {
      nalStart = i + 3;
    }
    if (nalStart >= 0 && nalStart + 3 < data.length) {
      const nalType = data[nalStart] & 0x1f;
      if (nalType === 7) {
        const profile = data[nalStart + 1].toString(16).padStart(2, "0");
        const compat = data[nalStart + 2].toString(16).padStart(2, "0");
        const level = data[nalStart + 3].toString(16).padStart(2, "0");
        const hex = `${profile}${compat}${level}`.toUpperCase();
        return `avc1.${hex}`;
      }
      i = nalStart;
    }
  }
  // Safe Baseline/Main fallback
  return "avc1.42E028";
}

/**
 * Reassembles `[0x02][26B header][chunk]` packets into complete Annex-B video frames.
 */
export class VideoChunkAssembler {
  private pending = new Map<number, PendingFrame>();

  pushChunk(plain: Uint8Array): ReassembledVideoFrame | null {
    if (plain.byteLength < 1 + VIDEO_CHUNK_HEADER_LEN) {
      return null;
    }
    const view = new DataView(plain.buffer, plain.byteOffset + 1, VIDEO_CHUNK_HEADER_LEN);
    const displayId = view.getUint32(0, false);
    const codecByte = view.getUint8(4);
    const flags = view.getUint8(5);
    const frameId = view.getUint32(6, false);
    const ptsUs = Number(view.getBigUint64(10, false));
    const width = view.getUint16(18, false);
    const height = view.getUint16(20, false);
    const chunkIdx = view.getUint16(22, false);
    const chunkCount = view.getUint16(24, false);

    if (chunkCount === 0 || chunkIdx >= chunkCount) {
      return null;
    }
    const codec: "h264" | "h265" = codecByte === 2 ? "h265" : "h264";
    const isKeyframe = (flags & 0x01) !== 0;
    const payload = plain.slice(1 + VIDEO_CHUNK_HEADER_LEN);

    // Fast path: single-chunk frame (99% of frames)
    if (chunkCount === 1) {
      this.pruneOlderThan(frameId);
      return {
        displayId,
        codec,
        isKeyframe,
        frameId,
        ptsUs,
        width,
        height,
        data: payload,
      };
    }

    let entry = this.pending.get(frameId);
    if (!entry) {
      entry = {
        displayId,
        codec,
        isKeyframe,
        frameId,
        ptsUs,
        width,
        height,
        chunkCount,
        receivedCount: 0,
        chunks: new Array<Uint8Array | undefined>(chunkCount),
      };
      this.pending.set(frameId, entry);
      if (this.pending.size > 4) {
        this.pruneOlderThan(frameId - 2);
      }
    }

    if (!entry.chunks[chunkIdx]) {
      entry.chunks[chunkIdx] = payload;
      entry.receivedCount += 1;
    }

    if (entry.receivedCount < entry.chunkCount) {
      return null;
    }

    this.pending.delete(frameId);
    let totalLen = 0;
    for (const c of entry.chunks) {
      if (c) totalLen += c.byteLength;
    }
    const merged = new Uint8Array(totalLen);
    let offset = 0;
    for (const c of entry.chunks) {
      if (c) {
        merged.set(c, offset);
        offset += c.byteLength;
      }
    }
    return {
      displayId: entry.displayId,
      codec: entry.codec,
      isKeyframe: entry.isKeyframe,
      frameId: entry.frameId,
      ptsUs: entry.ptsUs,
      width: entry.width,
      height: entry.height,
      data: merged,
    };
  }

  reset(): void {
    this.pending.clear();
  }

  private pruneOlderThan(minFrameId: number): void {
    for (const key of this.pending.keys()) {
      if (key < minFrameId) {
        this.pending.delete(key);
      }
    }
  }
}

export class WebCodecsVideoRenderer {
  private canvas: HTMLCanvasElement;
  private ctx: CanvasRenderingContext2D;
  private decoder: VideoDecoder | null = null;
  private configuredCodec: string | null = null;
  private waitingForKeyframe = true;
  private frameWidth = 0;
  private frameHeight = 0;
  private codecLabel = "H.264";

  private framesInWindow = 0;
  private bytesInWindow = 0;
  private windowStart = performance.now();
  private lastFps = 0;
  private lastKbps = 0;
  private onNeedKeyframe: () => void;

  constructor(canvas: HTMLCanvasElement, onNeedKeyframe: () => void) {
    this.canvas = canvas;
    const ctx = canvas.getContext("2d", { alpha: false, desynchronized: true });
    if (!ctx) {
      throw new Error("Canvas 2D context unavailable");
    }
    this.ctx = ctx;
    this.onNeedKeyframe = onNeedKeyframe;
  }

  static isSupported(): boolean {
    return typeof VideoDecoder !== "undefined" && typeof EncodedVideoChunk !== "undefined";
  }

  pushFrame(frame: ReassembledVideoFrame): void {
    this.bytesInWindow += frame.data.byteLength;

    if (this.waitingForKeyframe && !frame.isKeyframe) {
      return;
    }

    const codecString =
      frame.codec === "h265"
        ? "hvc1.1.6.L120.90"
        : frame.isKeyframe
          ? parseH264CodecFromAnnexB(frame.data)
          : (this.configuredCodec ?? "avc1.42E028");

    if (
      !this.decoder ||
      this.decoder.state === "closed" ||
      (frame.isKeyframe &&
        (this.configuredCodec !== codecString ||
          this.frameWidth !== frame.width ||
          this.frameHeight !== frame.height))
    ) {
      this.reconfigure(codecString, frame.width, frame.height, frame.codec);
    }

    if (!this.decoder || this.decoder.state !== "configured") {
      return;
    }

    // Drop non-keyframes if decoder queue is congested to preserve low latency
    if (!frame.isKeyframe && this.decoder.decodeQueueSize > 3) {
      return;
    }

    try {
      const chunk = new EncodedVideoChunk({
        type: frame.isKeyframe ? "key" : "delta",
        timestamp: frame.ptsUs,
        data: frame.data,
      });
      this.decoder.decode(chunk);
      if (frame.isKeyframe) {
        this.waitingForKeyframe = false;
      }
    } catch {
      this.waitingForKeyframe = true;
      this.onNeedKeyframe();
    }
  }

  getTelemetry(): VideoTelemetry {
    const now = performance.now();
    const elapsedSec = (now - this.windowStart) / 1000;
    if (elapsedSec >= 1.0) {
      this.lastFps = this.framesInWindow / elapsedSec;
      this.lastKbps = (this.bytesInWindow * 8) / 1000 / elapsedSec;
      this.framesInWindow = 0;
      this.bytesInWindow = 0;
      this.windowStart = now;
    }
    return {
      fps: this.lastFps,
      kbps: this.lastKbps,
      width: this.frameWidth,
      height: this.frameHeight,
      codecLabel: this.codecLabel,
    };
  }

  getDimensions(): { width: number; height: number } {
    return { width: this.frameWidth, height: this.frameHeight };
  }

  captureScreenshotDataUrl(): string | null {
    if (this.canvas.width === 0 || this.canvas.height === 0) {
      return null;
    }
    return this.canvas.toDataURL("image/png");
  }

  reset(): void {
    this.waitingForKeyframe = true;
    if (this.decoder && this.decoder.state !== "closed") {
      try {
        this.decoder.close();
      } catch {
        // Ignore
      }
    }
    this.decoder = null;
    this.configuredCodec = null;
  }

  private reconfigure(
    codecString: string,
    width: number,
    height: number,
    kind: "h264" | "h265",
  ): void {
    this.reset();
    this.frameWidth = width;
    this.frameHeight = height;
    this.codecLabel = kind === "h265" ? "H.265 WebCodecs" : "H.264 WebCodecs";
    this.configuredCodec = codecString;

    this.decoder = new VideoDecoder({
      output: (videoFrame) => {
        try {
          const w = videoFrame.displayWidth || this.frameWidth;
          const h = videoFrame.displayHeight || this.frameHeight;
          if (w > 0 && h > 0 && (this.canvas.width !== w || this.canvas.height !== h)) {
            this.canvas.width = w;
            this.canvas.height = h;
          }
          this.ctx.drawImage(videoFrame, 0, 0, this.canvas.width, this.canvas.height);
          this.framesInWindow += 1;
        } finally {
          videoFrame.close();
        }
      },
      error: () => {
        this.waitingForKeyframe = true;
        this.onNeedKeyframe();
      },
    });

    this.decoder.configure({
      codec: codecString,
      codedWidth: width || undefined,
      codedHeight: height || undefined,
      optimizeForLatency: true,
      hardwareAcceleration: "prefer-hardware",
    });
  }
}

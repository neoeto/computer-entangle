/**
 * Browser-native Web Crypto implementation of `entangle-web-v1` end-to-end encryption.
 *
 * Matches `crates/entangle-core/src/web_bridge.rs` bit-for-bit:
 * - Ephemeral ECDH P-256 key exchange
 * - Transcript SHA-256("entangle-web-v1" || client_ecdh_pub || host_ecdh_pub || client_nonce || salt)
 * - Optional Ed25519 signature verification (when supported by browser SubtleCrypto)
 * - RFC 5869 HKDF-SHA-256 deriving directional AES-256-GCM keys, 4-byte IV prefixes, and 32-byte auth_exporter
 * - Channel-bound PIN/password proof: HMAC-SHA-256(PBKDF2-HMAC-SHA256(secret, salt, 100_000), auth_exporter)
 * - Encrypted frames `[0x10][seq: u64_be][ciphertext || 16B tag]` with 9-byte header AAD & replay check
 */

export const WEB_PROTOCOL_VERSION = 1;
export const WEB_PBKDF2_ITERATIONS = 100_000;
export const FRAME_CLIENT_HELLO = 0x01;
export const FRAME_SERVER_HELLO = 0x02;
export const FRAME_ENCRYPTED = 0x10;

export const INNER_CONTROL = 0x01;
export const INNER_VIDEO_CHUNK = 0x02;

export function toBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

export function fromBase64(b64: string): Uint8Array {
  const binary = atob(b64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}

function toBufferSource(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
  if (bytes.buffer instanceof ArrayBuffer) {
    return bytes as Uint8Array<ArrayBuffer>;
  }
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  return copy;
}

export function concatBytes(...parts: Uint8Array[]): Uint8Array<ArrayBuffer> {
  let total = 0;
  for (const p of parts) total += p.byteLength;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const p of parts) {
    out.set(p, offset);
    offset += p.byteLength;
  }
  return out;
}

export function randomBytes(len: number): Uint8Array<ArrayBuffer> {
  const buf = new Uint8Array(len);
  crypto.getRandomValues(buf);
  return buf;
}

export async function generateEcdhKeyPair(): Promise<{
  privateKey: CryptoKey;
  publicKeyRaw: Uint8Array<ArrayBuffer>;
}> {
  const pair = await crypto.subtle.generateKey(
    { name: "ECDH", namedCurve: "P-256" },
    true,
    ["deriveBits"],
  );
  const raw = new Uint8Array(await crypto.subtle.exportKey("raw", pair.publicKey));
  return { privateKey: pair.privateKey, publicKeyRaw: raw };
}

export async function computeTranscript(
  clientEcdhPub: Uint8Array,
  hostEcdhPub: Uint8Array,
  clientNonce: Uint8Array,
  salt: Uint8Array,
): Promise<Uint8Array<ArrayBuffer>> {
  const prefix = new TextEncoder().encode("entangle-web-v1");
  const input = concatBytes(prefix, clientEcdhPub, hostEcdhPub, clientNonce, salt);
  const digest = await crypto.subtle.digest("SHA-256", input);
  return new Uint8Array(digest);
}

/**
 * Verify the Host's Ed25519 signature over `transcript` when the browser supports Web Crypto Ed25519.
 * Returns `"verified"` if verified, `"unsupported"` if the browser lacks Ed25519 SubtleCrypto,
 * or `"invalid"` if verification fails.
 */
export async function verifyHostEd25519Signature(
  hostEd25519Pub: Uint8Array,
  transcript: Uint8Array,
  signature: Uint8Array,
): Promise<"verified" | "unsupported" | "invalid"> {
  try {
    const key = await crypto.subtle.importKey(
      "raw",
      toBufferSource(hostEd25519Pub),
      { name: "Ed25519" },
      false,
      ["verify"],
    );
    const ok = await crypto.subtle.verify(
      "Ed25519",
      key,
      toBufferSource(signature),
      toBufferSource(transcript),
    );
    return ok ? "verified" : "invalid";
  } catch {
    return "unsupported";
  }
}

export async function computeWebPinProof(
  secret: string,
  salt: Uint8Array,
  authExporter: Uint8Array,
): Promise<Uint8Array<ArrayBuffer>> {
  const passKey = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(secret),
    "PBKDF2",
    false,
    ["deriveBits"],
  );
  const derivedBits = await crypto.subtle.deriveBits(
    {
      name: "PBKDF2",
      salt: toBufferSource(salt),
      iterations: WEB_PBKDF2_ITERATIONS,
      hash: "SHA-256",
    },
    passKey,
    256,
  );
  const hmacKey = await crypto.subtle.importKey(
    "raw",
    derivedBits,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const sig = await crypto.subtle.sign("HMAC", hmacKey, toBufferSource(authExporter));
  return new Uint8Array(sig);
}

function makeGcmNonce(prefix: Uint8Array, seq: bigint): Uint8Array<ArrayBuffer> {
  const nonce = new Uint8Array(12);
  nonce.set(prefix.subarray(0, 4), 0);
  const view = new DataView(nonce.buffer);
  view.setBigUint64(4, seq, false);
  return nonce;
}

export class WebSessionCipher {
  private txKey: CryptoKey;
  private rxKey: CryptoKey;
  private txIvPrefix: Uint8Array;
  private rxIvPrefix: Uint8Array;
  private txSeq = 1n;
  private rxMinSeq = 1n;
  readonly authExporter: Uint8Array;

  private constructor(
    txKey: CryptoKey,
    rxKey: CryptoKey,
    txIvPrefix: Uint8Array,
    rxIvPrefix: Uint8Array,
    authExporter: Uint8Array,
  ) {
    this.txKey = txKey;
    this.rxKey = rxKey;
    this.txIvPrefix = txIvPrefix;
    this.rxIvPrefix = rxIvPrefix;
    this.authExporter = authExporter;
  }

  static async derive(
    localPrivKey: CryptoKey,
    peerEcdhPubRaw: Uint8Array,
    salt: Uint8Array,
    transcript: Uint8Array,
    isHost = false,
  ): Promise<WebSessionCipher> {
    const peerPub = await crypto.subtle.importKey(
      "raw",
      toBufferSource(peerEcdhPubRaw),
      { name: "ECDH", namedCurve: "P-256" },
      false,
      [],
    );
    const sharedBits = await crypto.subtle.deriveBits(
      { name: "ECDH", public: peerPub },
      localPrivKey,
      256,
    );
    const hkdfBase = await crypto.subtle.importKey("raw", sharedBits, "HKDF", false, [
      "deriveBits",
    ]);
    const material = new Uint8Array(
      await crypto.subtle.deriveBits(
        {
          name: "HKDF",
          hash: "SHA-256",
          salt: toBufferSource(salt),
          info: toBufferSource(transcript),
        },
        hkdfBase,
        104 * 8,
      ),
    );

    const c2hKeyRaw = material.slice(0, 32);
    const h2cKeyRaw = material.slice(32, 64);
    const c2hIv = material.slice(64, 68);
    const h2cIv = material.slice(68, 72);
    const authExporter = material.slice(72, 104);

    const txRaw = isHost ? h2cKeyRaw : c2hKeyRaw;
    const rxRaw = isHost ? c2hKeyRaw : h2cKeyRaw;
    const txIv = isHost ? h2cIv : c2hIv;
    const rxIv = isHost ? c2hIv : h2cIv;

    const txKey = await crypto.subtle.importKey(
      "raw",
      txRaw,
      { name: "AES-GCM" },
      false,
      ["encrypt"],
    );
    const rxKey = await crypto.subtle.importKey(
      "raw",
      rxRaw,
      { name: "AES-GCM" },
      false,
      ["decrypt"],
    );

    return new WebSessionCipher(txKey, rxKey, txIv, rxIv, authExporter);
  }

  async sealFrame(plaintext: Uint8Array): Promise<Uint8Array> {
    const seq = this.txSeq;
    this.txSeq += 1n;

    const header = new Uint8Array(9);
    header[0] = FRAME_ENCRYPTED;
    new DataView(header.buffer).setBigUint64(1, seq, false);

    const nonce = makeGcmNonce(this.txIvPrefix, seq);
    const ct = new Uint8Array(
      await crypto.subtle.encrypt(
        { name: "AES-GCM", iv: nonce, additionalData: header },
        this.txKey,
        toBufferSource(plaintext),
      ),
    );
    return concatBytes(header, ct);
  }

  async openFrame(frame: Uint8Array): Promise<Uint8Array<ArrayBuffer>> {
    if (frame.byteLength < 9 + 16 || frame[0] !== FRAME_ENCRYPTED) {
      throw new Error("Invalid encrypted frame");
    }
    const header = toBufferSource(frame.subarray(0, 9));
    const seq = new DataView(frame.buffer, frame.byteOffset, frame.byteLength).getBigUint64(
      1,
      false,
    );
    if (seq < this.rxMinSeq) {
      throw new Error("Replayed encrypted frame sequence number");
    }
    const nonce = makeGcmNonce(this.rxIvPrefix, seq);
    const plain = new Uint8Array(
      await crypto.subtle.decrypt(
        { name: "AES-GCM", iv: nonce, additionalData: header },
        this.rxKey,
        toBufferSource(frame.subarray(9)),
      ),
    );
    this.rxMinSeq = seq + 1n;
    return plain;
  }
}

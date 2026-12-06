function toBase64Url(bytes: Uint8Array): string {
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function fromBase64Url(str: string): Uint8Array {
  const padded = str.replace(/-/g, '+').replace(/_/g, '/') + '==='.slice((str.length + 3) % 4);
  const bin = atob(padded);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

export function generateRoomKeyBase64Url(): string {
  const raw = new Uint8Array(16);
  crypto.getRandomValues(raw);
  return toBase64Url(raw);
}

async function deriveAesKey(secretB64: string): Promise<CryptoKey> {
  const secretBytes = fromBase64Url(secretB64);
  const baseKey = await crypto.subtle.importKey(
    'raw',
    secretBytes as BufferSource,
    'HKDF',
    false,
    ['deriveKey'],
  );
  return crypto.subtle.deriveKey(
    {
      name: 'HKDF',
      hash: 'SHA-256',
      salt: new TextEncoder().encode('whoosh-web-signal-v1'),
      info: new TextEncoder().encode('aes-gcm'),
    },
    baseKey,
    { name: 'AES-GCM', length: 256 },
    false,
    ['encrypt', 'decrypt'],
  );
}

export async function sealSignalJson(secretB64: string, payload: unknown): Promise<string> {
  const key = await deriveAesKey(secretB64);
  const iv = new Uint8Array(12);
  crypto.getRandomValues(iv);
  const encoded = new TextEncoder().encode(JSON.stringify(payload));
  const ct = new Uint8Array(await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, key, encoded));
  const combined = new Uint8Array(iv.length + ct.length);
  combined.set(iv, 0);
  combined.set(ct, iv.length);
  return toBase64Url(combined);
}

export async function openSignalJson<T>(secretB64: string, sealed: string): Promise<T> {
  const key = await deriveAesKey(secretB64);
  const combined = fromBase64Url(sealed);
  const iv = combined.slice(0, 12);
  const ct = combined.slice(12);
  const pt = await crypto.subtle.decrypt({ name: 'AES-GCM', iv }, key, ct);
  return JSON.parse(new TextDecoder().decode(pt)) as T;
}

export interface DecodedQrEndpointBundle {
  v: number;
  p: string;
  n: string;
  fp: string;
  dt: string;
  t: number;
  h: number;
  w: number;
  ips: string[];
}

const POLY1305_PRIME = (1n << 130n) - 5n;
const MASK_128 = (1n << 128n) - 1n;

function rotl32(v: number, n: number): number {
  return ((v << n) | (v >>> (32 - n))) >>> 0;
}

function quarterRound(s: Uint32Array, a: number, b: number, c: number, d: number): void {
  s[a] = (s[a] + s[b]) >>> 0;
  s[d] = rotl32(s[d] ^ s[a], 16);
  s[c] = (s[c] + s[d]) >>> 0;
  s[b] = rotl32(s[b] ^ s[c], 12);
  s[a] = (s[a] + s[b]) >>> 0;
  s[d] = rotl32(s[d] ^ s[a], 8);
  s[c] = (s[c] + s[d]) >>> 0;
  s[b] = rotl32(s[b] ^ s[c], 7);
}

function chacha20Block(key: Uint8Array, counter: number, nonce: Uint8Array): Uint8Array {
  const kView = new DataView(key.buffer, key.byteOffset, key.byteLength);
  const nView = new DataView(nonce.buffer, nonce.byteOffset, nonce.byteLength);
  const init = new Uint32Array(16);
  init[0] = 0x61707865;
  init[1] = 0x3320646e;
  init[2] = 0x79622d32;
  init[3] = 0x6b206574;
  for (let i = 0; i < 8; i++) init[4 + i] = kView.getUint32(i * 4, true);
  init[12] = counter >>> 0;
  for (let i = 0; i < 3; i++) init[13 + i] = nView.getUint32(i * 4, true);

  const w = new Uint32Array(init);
  for (let i = 0; i < 10; i++) {
    quarterRound(w, 0, 4, 8, 12);
    quarterRound(w, 1, 5, 9, 13);
    quarterRound(w, 2, 6, 10, 14);
    quarterRound(w, 3, 7, 11, 15);
    quarterRound(w, 0, 5, 10, 15);
    quarterRound(w, 1, 6, 11, 12);
    quarterRound(w, 2, 7, 8, 13);
    quarterRound(w, 3, 4, 9, 14);
  }
  const out = new Uint8Array(64);
  const outView = new DataView(out.buffer);
  for (let i = 0; i < 16; i++) {
    outView.setUint32(i * 4, (w[i] + init[i]) >>> 0, true);
  }
  return out;
}

function chacha20Xor(
  key: Uint8Array,
  initialCounter: number,
  nonce: Uint8Array,
  input: Uint8Array,
): Uint8Array {
  const out = new Uint8Array(input.length);
  let counter = initialCounter;
  for (let offset = 0; offset < input.length; offset += 64) {
    const block = chacha20Block(key, counter++, nonce);
    const end = Math.min(offset + 64, input.length);
    for (let i = offset; i < end; i++) {
      out[i] = input[i] ^ block[i - offset];
    }
  }
  return out;
}

function leBytesToBigInt(bytes: Uint8Array, start: number, len: number): bigint {
  let r = 0n;
  for (let i = len - 1; i >= 0; i--) {
    r = (r << 8n) | BigInt(bytes[start + i]);
  }
  return r;
}

function poly1305Mac(otk32: Uint8Array, macData: Uint8Array): Uint8Array {
  const rBytes = new Uint8Array(otk32.subarray(0, 16));
  rBytes[3] &= 15;
  rBytes[7] &= 15;
  rBytes[11] &= 15;
  rBytes[15] &= 15;
  rBytes[4] &= 252;
  rBytes[8] &= 252;
  rBytes[12] &= 252;
  const r = leBytesToBigInt(rBytes, 0, 16);
  const s = leBytesToBigInt(otk32, 16, 16);
  let acc = 0n;
  for (let off = 0; off < macData.length; off += 16) {
    const blockLen = Math.min(16, macData.length - off);
    const n = leBytesToBigInt(macData, off, blockLen) + (1n << BigInt(8 * blockLen));
    acc = ((acc + n) * r) % POLY1305_PRIME;
  }
  let v = (acc + s) & MASK_128;
  const tag = new Uint8Array(16);
  for (let i = 0; i < 16; i++) {
    tag[i] = Number(v & 0xffn);
    v >>= 8n;
  }
  return tag;
}

function openChaCha20Poly1305(key: Uint8Array, nonce: Uint8Array, ctWithTag: Uint8Array): Uint8Array {
  if (ctWithTag.length < 16) throw new Error('Ciphertext truncated');
  const ctLen = ctWithTag.length - 16;
  const ct = ctWithTag.subarray(0, ctLen);
  const recvTag = ctWithTag.subarray(ctLen);
  const otk = chacha20Block(key, 0, nonce).subarray(0, 32);

  const ctPad = (16 - (ctLen % 16)) % 16;
  const macData = new Uint8Array(ctLen + ctPad + 16);
  macData.set(ct, 0);
  const macView = new DataView(macData.buffer);
  macView.setBigUint64(ctLen + ctPad, 0n, true);
  macView.setBigUint64(ctLen + ctPad + 8, BigInt(ctLen), true);

  const expectedTag = poly1305Mac(otk, macData);
  let diff = 0;
  for (let i = 0; i < 16; i++) diff |= recvTag[i] ^ expectedTag[i];
  if (diff !== 0) throw new Error('ChaCha20-Poly1305 auth failed');

  return chacha20Xor(key, 1, nonce, ct);
}

function sealChaCha20Poly1305(key: Uint8Array, nonce: Uint8Array, plaintext: Uint8Array): Uint8Array {
  const otk = chacha20Block(key, 0, nonce).subarray(0, 32);
  const ct = chacha20Xor(key, 1, nonce, plaintext);
  const ctLen = ct.length;
  const ctPad = (16 - (ctLen % 16)) % 16;
  const macData = new Uint8Array(ctLen + ctPad + 16);
  macData.set(ct, 0);
  const macView = new DataView(macData.buffer);
  macView.setBigUint64(ctLen + ctPad, 0n, true);
  macView.setBigUint64(ctLen + ctPad + 8, BigInt(ctLen), true);
  const tag = poly1305Mac(otk, macData);
  const out = new Uint8Array(ctLen + 16);
  out.set(ct, 0);
  out.set(tag, ctLen);
  return out;
}

async function deriveQrAeadKey(secretB64: string): Promise<Uint8Array> {
  const secretBytes = fromBase64Url(secretB64.trim());
  const baseKey = await crypto.subtle.importKey(
    'raw',
    secretBytes as BufferSource,
    'HKDF',
    false,
    ['deriveBits'],
  );
  const keyBits = await crypto.subtle.deriveBits(
    {
      name: 'HKDF',
      hash: 'SHA-256',
      salt: new TextEncoder().encode('whoosh-signaling-v1'),
      info: new TextEncoder().encode('aead-relay'),
    },
    baseKey,
    256,
  );
  return new Uint8Array(keyBits);
}

/** Seal a compact multi-IP endpoint bundle into ChaCha20-Poly1305 `ep=` base64url string. */
export async function encryptQrEndpointBundle(
  secretB64: string,
  bundle: {
    p: string;
    n: string;
    dt: string;
    w: number;
    ips: string[];
  },
): Promise<string> {
  const key = await deriveQrAeadKey(secretB64);
  const nonce = new Uint8Array(12);
  crypto.getRandomValues(nonce);
  const encoded = new TextEncoder().encode(
    JSON.stringify({
      v: 1,
      p: bundle.p,
      n: bundle.n,
      dt: bundle.dt,
      t: 0,
      h: 0,
      w: bundle.w,
      ips: bundle.ips,
    }),
  );
  const sealed = sealChaCha20Poly1305(key, nonce, encoded);
  const combined = new Uint8Array(12 + sealed.length);
  combined.set(nonce, 0);
  combined.set(sealed, 12);
  return toBase64Url(combined);
}

/** Decrypt ChaCha20-Poly1305 `ep=` endpoint bundle produced by Desktop or Mobile QR encoder. */
export async function decryptQrEndpointBundle(
  secretB64: string,
  epB64: string,
): Promise<DecodedQrEndpointBundle | null> {
  try {
    const key = await deriveQrAeadKey(secretB64);
    const combined = fromBase64Url(epB64.trim());
    if (combined.length < 12 + 16) return null;
    const pt = openChaCha20Poly1305(
      key,
      combined.subarray(0, 12),
      combined.subarray(12),
    );
    const json = JSON.parse(new TextDecoder().decode(pt)) as Record<string, unknown>;
    const ips = Array.isArray(json.ips)
      ? json.ips.map((e) => String(e).trim()).filter(Boolean)
      : [];
    return {
      v: Number(json.v ?? 1),
      p: String(json.p ?? json.peer_id ?? ''),
      n: String(json.n ?? json.name ?? 'Whoosh 设备'),
      fp: String(json.fp ?? 'sha256:direct'),
      dt: String(json.dt ?? 'mobile'),
      t: Number(json.t ?? json.tcp ?? 0),
      h: Number(json.h ?? json.http ?? 0),
      w: Number(json.w ?? json.web ?? 0),
      ips,
    };
  } catch {
    return null;
  }
}

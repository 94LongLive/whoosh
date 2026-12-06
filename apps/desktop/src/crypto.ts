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

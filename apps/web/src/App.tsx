import { useEffect, useMemo, useRef, useState } from 'react';
import QRCode from 'qrcode';
import {
  decryptQrEndpointBundle,
  encryptQrEndpointBundle,
  generateRoomKeyBase64Url,
  openSignalJson,
  sealSignalJson,
} from './crypto';

const MANUAL_PUBLIC_IP_WEB_KEY = 'whoosh.web.manual_public_ip.v1';

const CHUNK_SIZE = 256 * 1024;
const HIGH_WATERMARK = 4 * 1024 * 1024;
const LOW_WATERMARK = 1024 * 1024;
const OFFLINE_BC_NAME = 'whoosh-offline-p2p-v1';

const VIEW_MODE_STORAGE_KEY = 'whoosh.web.peer_view_mode';
const TRUSTED_WEB_STORAGE_KEY = 'whoosh.web.trusted_peers.v1';
const REMARKS_WEB_STORAGE_KEY = 'whoosh.web.peer_remarks.v1';
const RECORDS_WEB_STORAGE_KEY = 'whoosh.web.records.v1';

interface Peer {
  peer_id: string;
  display_name: string;
  device_type: string;
  fingerprint?: string;
  network_hint: string;
  trust_level: string;
  remark?: string;
  online: boolean;
  rtc_connected?: boolean;
  transport_source?: 'rtc_ws' | 'bc' | 'ws_direct';
}

type PeerTransport =
  | { kind: 'rtc'; channel: RTCDataChannel }
  | { kind: 'ws_direct'; socket: WebSocket }
  | { kind: 'ws_room'; socket: WebSocket };

interface DirectIpProbeHit {
  host: string;
  port: number;
  peerId: string;
  displayName: string;
  deviceType: string;
  fingerprint: string;
  wsPort: number;
  scheme: 'ws' | 'wss';
}

interface AddressCandidate {
  ip: string;
  kind: 'lan' | 'public';
  label: string;
}

interface StagedFile {
  id: string;
  file: File;
}

interface PendingRtcOffer {
  offerId: string;
  senderName: string;
  files: { name: string; size: number }[];
  totalBytes: number;
}

interface ActiveTransferState {
  id: string;
  direction: 'send' | 'receive';
  peerName: string;
  fileSummary: string;
  progressPct: number;
  receivedBytes: number;
  totalBytes: number;
  speedLabel: string;
  status: 'waiting_accept' | 'receiving' | 'sending' | 'completed' | 'failed';
}

interface TransferRecordItem {
  id: string;
  name: string;
  size: number;
  direction: 'send' | 'receive';
  peerName: string;
  progress: number;
  speedMbps: number;
  status: 'transferring' | 'completed' | 'failed';
  downloadUrl?: string;
  createdAtMs: number;
}

interface ToastState {
  text: string;
  kind: 'info' | 'success' | 'error';
}

interface RtcPinModal {
  peerId: string;
  peerName: string;
  deviceType: string;
  fingerprint: string;
  pinDigits: string[];
  localConfirmed: boolean;
  remoteConfirmed: boolean;
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function getPeerImageSrc(deviceType: string, displayName?: string): string {
  if (deviceType === 'mobile') return '/assets/glass/dev_phone.png';
  const name = (displayName || '').toLowerCase();
  if (/studio|mac mini|imac|pc|desktop|台式|win/.test(name)) {
    return '/assets/glass/dev_pc.png';
  }
  return '/assets/glass/dev_laptop.png';
}

function deriveClientTofuPin(nonce: string, fpA: string, fpB: string): string[] {
  const [minFp, maxFp] = fpA <= fpB ? [fpA, fpB] : [fpB, fpA];
  const combined = `${nonce}|${minFp}|${maxFp}`;
  const bytes = new TextEncoder().encode(combined);
  let acc = 0;
  for (const b of bytes) {
    acc = (acc * 131 + b) % 10000;
  }
  return String(acc).padStart(4, '0').split('');
}

function parsePairingLink(
  raw: string,
): { roomId: string; secretKey: string; ep?: string; wsUrl?: string } | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    const roomId = parsed.searchParams.get('r') || '';
    const ep = parsed.searchParams.get('ep') || undefined;
    const keyMatch = parsed.hash.match(/key=([^&]+)/);
    const secretKey = keyMatch ? keyMatch[1] : '';
    if (!roomId || !secretKey) return null;
    let wsUrl: string | undefined;
    const proto = parsed.protocol.toLowerCase();
    if (proto === 'http:' || proto === 'https:' || proto === 'ws:' || proto === 'wss:') {
      if (typeof window === 'undefined' || parsed.host !== window.location.host) {
        const wsScheme =
          (proto === 'https:' || proto === 'wss:') && !isPrivateOrLocalAddress(parsed.hostname)
            ? 'wss'
            : 'ws';
        wsUrl = `${wsScheme}://${parsed.host}/v1/ws`;
      }
    }
    return { roomId, secretKey, ep, wsUrl };
  } catch {
    const rMatch = trimmed.match(/[?&]r=([A-Za-z0-9_-]+)/);
    const epMatch = trimmed.match(/[?&]ep=([A-Za-z0-9_-]+)/);
    const kMatch = trimmed.match(/key=([^&\s]+)/);
    if (!rMatch || !kMatch) return null;
    return { roomId: rMatch[1], secretKey: kMatch[1], ep: epMatch?.[1] };
  }
}

function stripIpBrackets(raw: string): string {
  const trimmed = raw.trim();
  if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
    return trimmed.slice(1, -1).trim();
  }
  return trimmed;
}

function formatHostForUrl(host: string): string {
  const clean = stripIpBrackets(host);
  return clean.includes(':') ? `[${clean}]` : clean;
}

function isValidHostOrIp(host: string): boolean {
  const clean = stripIpBrackets(host).toLowerCase();
  if (!clean) return false;
  if (clean === 'localhost' || clean.endsWith('.local')) return true;
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(clean)) {
    return clean.split('.').every((seg) => Number(seg) >= 0 && Number(seg) <= 255);
  }
  return /^[0-9a-f:]+$/i.test(clean) && clean.includes(':');
}

function parseBareIpOrHostPort(
  raw: string,
): { host: string; port?: number; explicitSecure?: boolean } | null {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.includes('r=') || trimmed.includes('key=')) return null;
  let candidate = trimmed;
  const schemeMatch = candidate.match(/^(https?|wss?):\/\//i);
  if (schemeMatch) {
    try {
      const u = new URL(candidate);
      const port = u.port ? Number(u.port) : undefined;
      const proto = schemeMatch[1].toLowerCase();
      return isValidHostOrIp(u.hostname)
        ? {
            host: stripIpBrackets(u.hostname),
            port,
            explicitSecure: proto === 'https' || proto === 'wss',
          }
        : null;
    } catch {
      return null;
    }
  }
  candidate = candidate.split('/')[0];
  if (candidate.startsWith('[')) {
    const end = candidate.indexOf(']');
    if (end <= 1) return null;
    const inside = candidate.slice(1, end);
    const rest = candidate.slice(end + 1);
    const portMatch = rest.match(/^:(\d+)$/);
    const port = portMatch ? Number(portMatch[1]) : undefined;
    if (rest && !port) return null;
    if (port && (port < 1 || port > 65535)) return null;
    return isValidHostOrIp(inside) ? { host: inside, port } : null;
  }
  const colonCount = (candidate.match(/:/g) || []).length;
  if (colonCount === 1) {
    const idx = candidate.lastIndexOf(':');
    const hostPart = candidate.slice(0, idx);
    const portNum = Number(candidate.slice(idx + 1));
    if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) return null;
    return isValidHostOrIp(hostPart) ? { host: hostPart, port: portNum } : null;
  }
  return isValidHostOrIp(candidate) ? { host: candidate } : null;
}

function hexFingerprintToB64Url(hexColon: string): string | null {
  const clean = hexColon.replace(/:/g, '').trim();
  if (clean.length !== 64 || !/^[0-9a-fA-F]+$/.test(clean)) return null;
  const bytes = new Uint8Array(32);
  for (let i = 0; i < 32; i++) {
    bytes[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
  }
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function b64UrlToHexFingerprint(b64Url: string): string | null {
  try {
    const padded = b64Url.replace(/-/g, '+').replace(/_/g, '/') + '==='.slice((b64Url.length + 3) % 4);
    const bin = atob(padded);
    if (bin.length !== 32) return null;
    const parts: string[] = [];
    for (let i = 0; i < 32; i++) {
      parts.push(bin.charCodeAt(i).toString(16).padStart(2, '0').toUpperCase());
    }
    return parts.join(':');
  } catch {
    return null;
  }
}

function encodeCompactSdp(desc: RTCSessionDescriptionInit, manualPublicIp?: string): string {
  const sdp = desc.sdp || '';
  const t = desc.type === 'answer' ? 'a' : 'o';
  const ufrag = sdp.match(/^a=ice-ufrag:(\S+)/m)?.[1];
  const pwd = sdp.match(/^a=ice-pwd:(\S+)/m)?.[1];
  const fpHex = sdp.match(/^a=fingerprint:sha-256 ([0-9A-Fa-f:]+)/m)?.[1];
  const fpB64 = fpHex ? hexFingerprintToB64Url(fpHex) : null;
  if (!ufrag || !pwd || !fpB64) {
    return btoa(unescape(encodeURIComponent(JSON.stringify(desc))));
  }

  const mid = sdp.match(/^a=mid:(\S+)/m)?.[1] || '0';
  const mPort = sdp.match(/^m=application (\d+) /m)?.[1] || '9';
  const setupRaw = sdp.match(/^a=setup:(\S+)/m)?.[1] || (t === 'o' ? 'actpass' : 'active');
  const setupCode = setupRaw === 'active' ? 'a' : setupRaw === 'passive' ? 'p' : 'x';
  const sctp = sdp.match(/^a=sctp-port:(\d+)/m)?.[1] || '5000';

  type Cand = { addr: string; port: string; typ: 'h' | 's'; rank: number };
  const cands: Cand[] = [];
  const seenCand = new Set<string>();
  for (const line of sdp.split(/\r?\n/)) {
    if (!line.startsWith('a=candidate:')) continue;
    const m = line.match(
      /^a=candidate:\S+ \d+ udp \d+ (\S+) (\d+) typ (host|srflx)\b/i,
    );
    if (!m) continue;
    const addr = m[1];
    const port = m[2];
    const typ: 'h' | 's' = m[3].toLowerCase() === 'srflx' ? 's' : 'h';
    const key = `${addr}~${port}~${typ}`;
    if (seenCand.has(key)) continue;
    seenCand.add(key);
    const isIpv4 = /^\d{1,3}(\.\d{1,3}){3}$/.test(addr);
    const isMdns = addr.toLowerCase().endsWith('.local');
    const rank =
      typ === 'h' && isIpv4 ? 0 : typ === 's' && isIpv4 ? 1 : typ === 'h' && !isMdns ? 2 : typ === 'h' && isMdns ? 3 : 4;
    cands.push({ addr, port, typ, rank });
  }
  cands.sort((a, b) => a.rank - b.rank);
  const pickedList = cands.slice(0, 6);
  const cleanManual = manualPublicIp ? stripIpBrackets(manualPublicIp) : '';
  if (
    cleanManual &&
    pickedList.length > 0 &&
    !pickedList.some((c) => stripIpBrackets(c.addr) === cleanManual)
  ) {
    const fallbackPort = pickedList.find((c) => c.typ === 's')?.port || pickedList[0].port;
    pickedList.push({ addr: cleanManual, port: fallbackPort, typ: 's', rank: 5 });
  }
  const picked = pickedList.slice(0, 6).map((c) => `${c.addr}~${c.port}~${c.typ}`);
  const portField = mPort !== '9' ? `${sctp}:${mPort}` : sctp;
  return `w1|${t}|${mid}|${setupCode}|${portField}|${ufrag}|${pwd}|${fpB64}|${picked.join(',')}`;
}

function decodeCompactSdp(raw: string): RTCSessionDescriptionInit | null {
  let target = raw.trim();
  if (!target) return null;
  if (/^https?:\/\//i.test(target) || target.includes('?o=') || target.includes('&o=')) {
    const m = target.match(/[?&]o=([^&#]+)/);
    if (m) {
      try {
        target = decodeURIComponent(m[1]);
      } catch {
        // keep target
      }
    }
  }
  if (!target.startsWith('w1|')) return null;
  const parts = target.split('|');
  if (parts.length < 9) return null;
  const [, tCode, mid, setupCode, portField, ufrag, pwd, fpB64, candStr] = parts;
  const type: RTCSdpType | null = tCode === 'o' ? 'offer' : tCode === 'a' ? 'answer' : null;
  const fpColons = b64UrlToHexFingerprint(fpB64);
  if (!type || !mid || !ufrag || !pwd || !fpColons) return null;
  const setup = setupCode === 'a' ? 'active' : setupCode === 'p' ? 'passive' : 'actpass';
  const [sctpStr, mPortStr] = portField.split(':');
  const sctp = sctpStr || '5000';
  const mPort = mPortStr || '9';

  const candLines: string[] = [];
  if (candStr) {
    candStr.split(',').forEach((entry, idx) => {
      const [addr, port, kind] = entry.split('~');
      if (!addr || !port) return;
      const typ = kind === 's' ? 'srflx' : 'host';
      const prio = typ === 'host' ? 2122260223 - idx : 1686052607 - idx;
      const raddr = typ === 'srflx' ? ' raddr 0.0.0.0 rport 0' : '';
      candLines.push(`a=candidate:${idx + 1} 1 udp ${prio} ${addr} ${port} typ ${typ}${raddr}`);
    });
  }

  const lines = [
    'v=0',
    'o=- 4611731400430051336 2 IN IP4 127.0.0.1',
    's=-',
    't=0 0',
    `a=group:BUNDLE ${mid}`,
    'a=msid-semantic: WMS',
    `m=application ${mPort} UDP/DTLS/SCTP webrtc-datachannel`,
    'c=IN IP4 0.0.0.0',
    `a=ice-ufrag:${ufrag}`,
    `a=ice-pwd:${pwd}`,
    `a=fingerprint:sha-256 ${fpColons}`,
    `a=setup:${setup}`,
    `a=mid:${mid}`,
    `a=sctp-port:${sctp}`,
    'a=max-message-size:262144',
    ...candLines,
  ];
  return { type, sdp: `${lines.join('\r\n')}\r\n` };
}

function tryParseOfflineSdpCode(raw: string): RTCSessionDescriptionInit | null {
  const compact = decodeCompactSdp(raw);
  if (compact) return compact;
  try {
    const parsed = JSON.parse(decodeURIComponent(escape(atob(raw.trim())))) as Partial<RTCSessionDescriptionInit>;
    if ((parsed.type === 'offer' || parsed.type === 'answer') && typeof parsed.sdp === 'string') {
      return { type: parsed.type, sdp: parsed.sdp };
    }
  } catch {
    // not an offline SDP code
  }
  return null;
}

function isTransportOpen(t: PeerTransport | null): boolean {
  if (!t) return false;
  return t.kind === 'rtc'
    ? t.channel.readyState === 'open'
    : t.socket.readyState === WebSocket.OPEN;
}

function sendTransport(t: PeerTransport, data: string | ArrayBuffer | ArrayBufferView): void {
  if (t.kind === 'rtc') {
    if (typeof data === 'string') t.channel.send(data);
    else if (data instanceof ArrayBuffer) t.channel.send(data);
    else t.channel.send(data as ArrayBufferView<ArrayBuffer>);
  } else {
    if (typeof data === 'string') t.socket.send(data);
    else if (data instanceof ArrayBuffer) t.socket.send(data);
    else t.socket.send(data as ArrayBufferView<ArrayBuffer>);
  }
}

function closeTransport(t: PeerTransport | null): void {
  if (!t) return;
  try {
    if (t.kind === 'rtc') {
      t.channel.close();
    } else if (t.kind === 'ws_direct') {
      t.socket.onopen = null;
      t.socket.onmessage = null;
      t.socket.onclose = null;
      t.socket.onerror = null;
      t.socket.close();
    }
    // Note: for 'ws_room', t.socket is the shared wsRef signaling socket; keep it open.
  } catch {
    // ignore
  }
}

function isPrivateOrLocalAddress(rawHost: string): boolean {
  const host = stripIpBrackets(rawHost).toLowerCase();
  if (!host || host === 'localhost' || host === '127.0.0.1' || host === '::1') return true;
  if (host.startsWith('127.') || host.startsWith('192.168.') || host.startsWith('10.') || host.startsWith('169.254.')) {
    return true;
  }
  if (host.endsWith('.local')) return true;
  if (host.startsWith('fc') || host.startsWith('fd') || host.startsWith('fe80:')) return true;
  const m = host.match(/^172\.(\d+)\./);
  return Boolean(m && Number(m[1]) >= 16 && Number(m[1]) <= 31);
}

function safeRandomHex(byteLen = 8): string {
  try {
    const bytes = new Uint8Array(byteLen);
    crypto.getRandomValues(bytes);
    return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
  } catch {
    return `${Date.now().toString(16)}${Math.floor(Math.random() * 1e9).toString(16)}`;
  }
}

function isOfflineOrLanHost(): boolean {
  if (typeof window === 'undefined') return true;
  if (typeof navigator !== 'undefined' && navigator.onLine === false) return true;
  return isPrivateOrLocalAddress(window.location.hostname);
}

function getWebRtcConfig(): RTCConfiguration {
  // Use public STUN servers whenever browser is online so LAN-hosted pages can also gather public srflx IPs.
  if (typeof navigator !== 'undefined' && navigator.onLine === false) {
    return { iceServers: [] };
  }
  return {
    iceServers: [
      { urls: ['stun:stun.cloudflare.com:3478', 'stun:stun.l.google.com:19302'] },
    ],
  };
}

function isValidPublicOrLanIp(raw: string): boolean {
  const clean = stripIpBrackets(raw);
  if (!clean) return false;
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(clean)) {
    const parts = clean.split('.').map(Number);
    return parts.every((n) => n >= 0 && n <= 255) && clean !== '0.0.0.0';
  }
  return clean.includes(':') && /^[0-9a-fA-F:]+$/.test(clean) && !clean.includes(':::');
}

function buildOfflineWsUrl(): string {
  if (typeof window === 'undefined') return 'ws://127.0.0.1:5133/v1/ws';
  const proto = window.location.protocol === 'https:' ? 'wss' : 'ws';
  return `${proto}://${window.location.host}/v1/ws`;
}

function getOrCreateWebIdentity() {
  try {
    const existing = sessionStorage.getItem('whoosh.web.session_identity.v1');
    if (existing) {
      return JSON.parse(existing) as {
        peer_id: string;
        fingerprint: string;
        display_name: string;
        device_type: string;
      };
    }
    const rnd = safeRandomHex(6);
    const isGuest = typeof window !== 'undefined' && window.location.search.includes('r=');
    const ua = typeof navigator !== 'undefined' ? navigator.userAgent : '';
    const isMobile = /iPhone|iPad|Android|Mobile/i.test(ua);
    const label = /iPhone|iPad/i.test(ua)
      ? 'iPhone 浏览器'
      : /Android/i.test(ua)
        ? 'Android 浏览器'
        : '电脑浏览器';
    const id = {
      peer_id: `web_${rnd}`,
      fingerprint: `sha256:web_${rnd}`,
      display_name: isGuest ? `${label} (访客)` : `${label} (${rnd.slice(0, 4).toUpperCase()})`,
      device_type: isMobile ? 'mobile' : 'laptop',
    };
    sessionStorage.setItem('whoosh.web.session_identity.v1', JSON.stringify(id));
    return id;
  } catch {
    return {
      peer_id: 'web_local_1',
      fingerprint: 'sha256:weblocal1',
      display_name: 'Whoosh 浏览器',
      device_type: 'laptop',
    };
  }
}

async function waitForTransportDrain(t: PeerTransport, timeoutMs = 15000): Promise<void> {
  if (!isTransportOpen(t)) {
    throw new Error('P2P 数据通道已断开');
  }
  if (t.kind === 'ws_direct' || t.kind === 'ws_room') {
    const deadline = Date.now() + timeoutMs;
    while (t.socket.bufferedAmount > LOW_WATERMARK) {
      if (t.socket.readyState !== WebSocket.OPEN) {
        throw new Error('直连通道已断开');
      }
      if (Date.now() > deadline) {
        throw new Error('发送缓冲区超时，连接可能已中断');
      }
      await new Promise((r) => window.setTimeout(r, 12));
    }
    return;
  }
  const dc = t.channel;
  await new Promise<void>((resolve, reject) => {
    const timer = window.setTimeout(() => {
      cleanup();
      reject(new Error('发送缓冲区超时，连接可能已中断'));
    }, timeoutMs);
    const cleanup = () => {
      window.clearTimeout(timer);
      dc.removeEventListener('bufferedamountlow', onLow);
      dc.removeEventListener('close', onErr);
      dc.removeEventListener('error', onErr);
    };
    const onLow = () => {
      cleanup();
      resolve();
    };
    const onErr = () => {
      cleanup();
      reject(new Error('P2P 数据通道已中断'));
    };
    dc.addEventListener('bufferedamountlow', onLow);
    dc.addEventListener('close', onErr);
    dc.addEventListener('error', onErr);
  });
}

function getPeerStateMeta(peer: Peer) {
  if (!peer.online) {
    return {
      stateClass: 'peer-state-offline is-offline',
      badgeBg: '#e2e8f0',
      badgeColor: '#64748b',
      label: '离线',
    };
  }
  if (peer.rtc_connected) {
    return {
      stateClass: 'peer-state-online',
      badgeBg: '#dcfce7',
      badgeColor: '#15803d',
      label: peer.trust_level === 'trusted_permanent' ? '已连接 · 已信任' : 'P2P 已直连',
    };
  }
  return {
    stateClass: 'peer-state-pending',
    badgeBg: '#dbeafe',
    badgeColor: '#1d4ed8',
    label: '局域网在线 · 点击配对',
  };
}

export default function App() {
  const selfIdentity = useMemo(() => getOrCreateWebIdentity(), []);
  const wsUrl = useMemo(() => buildOfflineWsUrl(), []);

  const [peerViewMode, setPeerViewMode] = useState<'grid' | 'list'>(() => {
    try {
      return localStorage.getItem(VIEW_MODE_STORAGE_KEY) === 'list' ? 'list' : 'grid';
    } catch {
      return 'grid';
    }
  });
  const [webRemarks, setWebRemarks] = useState<Record<string, string>>(() => {
    try {
      return JSON.parse(localStorage.getItem(REMARKS_WEB_STORAGE_KEY) || '{}') as Record<string, string>;
    } catch {
      return {};
    }
  });
  const [trustedWebPeers, setTrustedWebPeers] = useState<Record<string, Peer>>(() => {
    try {
      return JSON.parse(localStorage.getItem(TRUSTED_WEB_STORAGE_KEY) || '{}') as Record<string, Peer>;
    } catch {
      return {};
    }
  });
  const trustedWebRef = useRef<Record<string, Peer>>(trustedWebPeers);
  useEffect(() => {
    trustedWebRef.current = trustedWebPeers;
  }, [trustedWebPeers]);

  // Signaling, QR & WebRTC state
  const [wsConnected, setWsConnected] = useState<boolean>(false);
  const [staticFallbackMode, setStaticFallbackMode] = useState<boolean>(false);
  const [manualOfferInput, setManualOfferInput] = useState<string>('');
  const [manualCodeOut, setManualCodeOut] = useState<string>('');
  const [offlineCodeQrUrl, setOfflineCodeQrUrl] = useState<string>('');
  const [roomId, setRoomId] = useState<string>('');
  const roomIdRef = useRef<string>('');
  const [roomKey, setRoomKey] = useState<string>('');
  const roomKeyRef = useRef<string>('');
  const [qrDataUrl, setQrDataUrl] = useState<string>('');
  const [qrZoomUrl, setQrZoomUrl] = useState<string>('');
  const [addresses, setAddresses] = useState<AddressCandidate[]>([]);
  const [selectedOriginIp, setSelectedOriginIp] = useState<string>('');
  const [autoPublicIp, setAutoPublicIp] = useState<string>('');
  const [publicIpSource, setPublicIpSource] = useState<string>('');
  const [publicIpAutoFailed, setPublicIpAutoFailed] = useState<boolean>(false);
  const [manualPublicIp, setManualPublicIp] = useState<string>(() => {
    try {
      return localStorage.getItem(MANUAL_PUBLIC_IP_WEB_KEY) || '';
    } catch {
      return '';
    }
  });
  const [showManualPublicIpModal, setShowManualPublicIpModal] = useState<boolean>(false);
  const [manualPublicIpInput, setManualPublicIpInput] = useState<string>('');
  const [pairingUrl, setPairingUrl] = useState<string>('');
  const [showWebQrScannerModal, setShowWebQrScannerModal] = useState<boolean>(false);
  const [webScannerError, setWebScannerError] = useState<string>('');
  const webScannerVideoRef = useRef<HTMLVideoElement | null>(null);
  const [ttlSecs, setTtlSecs] = useState<number>(300);
  const [peerLocked, setPeerLocked] = useState<boolean>(false);
  const [rtcConnected, setRtcConnected] = useState<boolean>(false);
  const [discoveredPeers, setDiscoveredPeers] = useState<Peer[]>([]);
  const [bcPeers, setBcPeers] = useState<Record<string, Peer>>({});
  const [directIpConfirmModal, setDirectIpConfirmModal] = useState<DirectIpProbeHit | null>(null);
  const [lanPermissionGuideModal, setLanPermissionGuideModal] = useState<{
    host: string;
    explicitPort?: number;
    explicitSecure?: boolean;
    ports: number[];
    isHttpsPage: boolean;
    isNonSecurePublicHttp: boolean;
    explicitBlockedError: boolean;
  } | null>(null);
  const [probingIp, setProbingIp] = useState<boolean>(false);
  const [rtcPeer, setRtcPeer] = useState<Peer | null>(null);
  const [rtcPeerVerified, setRtcPeerVerified] = useState<boolean>(false);
  const [rtcPinModal, setRtcPinModal] = useState<RtcPinModal | null>(null);
  const rtcPinModalRef = useRef<RtcPinModal | null>(null);
  useEffect(() => {
    rtcPinModalRef.current = rtcPinModal;
  }, [rtcPinModal]);

  const [selectedPeerId, setSelectedPeerId] = useState<string>('');
  const [managePeerModal, setManagePeerModal] = useState<Peer | null>(null);
  const [remarkInput, setRemarkInput] = useState<string>('');
  const [externalUrl, setExternalUrl] = useState<string>('');

  const [stagedFiles, setStagedFiles] = useState<StagedFile[]>([]);
  const [sendingBusy, setSendingBusy] = useState<boolean>(false);
  const [pendingRtcOffer, setPendingRtcOffer] = useState<PendingRtcOffer | null>(null);
  const [activeTransfer, setActiveTransfer] = useState<ActiveTransferState | null>(null);
  const [queue, setQueue] = useState<TransferRecordItem[]>(() => {
    try {
      const saved = localStorage.getItem(RECORDS_WEB_STORAGE_KEY);
      if (saved) return JSON.parse(saved) as TransferRecordItem[];
    } catch {
      // ignore
    }
    return [];
  });
  const [dragOverlayActive, setDragOverlayActive] = useState<boolean>(false);
  const [toast, setToast] = useState<ToastState | null>(null);

  const wsRef = useRef<WebSocket | null>(null);
  const roomBridgeEnqueueRef = useRef<((data: string | ArrayBuffer | Blob) => void) | null>(null);
  const bcRef = useRef<BroadcastChannel | null>(null);
  const bcLastSeenRef = useRef<Map<string, number>>(new Map());
  const pendingAutoPairRef = useRef<boolean>(false);
  const autoTrustOnHelloRef = useRef<boolean>(false);
  const pcRef = useRef<RTCPeerConnection | null>(null);
  const transportRef = useRef<PeerTransport | null>(null);
  const isCreatorRef = useRef<boolean>(true);
  const pendingCandidatesRef = useRef<RTCIceCandidateInit[]>([]);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const rtcAcceptWaitersRef = useRef<Map<string, (accepted: boolean) => void>>(new Map());
  const abortTxRef = useRef<boolean>(false);
  const longPressTimerRef = useRef<number | null>(null);
  const rxBatchRef = useRef<{
    offerId: string;
    peerName: string;
    totalBytes: number;
    receivedTotal: number;
    expectedFiles: number;
    completedFiles: number;
    startedAt: number;
  } | null>(null);
  const rxStateRef = useRef<{
    name: string;
    size: number;
    received: number;
    startedAt: number;
    writer?: FileSystemWritableFileStream;
    chunks: Uint8Array[];
    streamId?: string;
  } | null>(null);

  const showToast = (text: string, kind: ToastState['kind'] = 'info') => {
    setToast({ text, kind });
  };

  useEffect(() => {
    if (!toast) return;
    const t = window.setTimeout(() => setToast(null), 3200);
    return () => window.clearTimeout(t);
  }, [toast]);

  // Persist completed/failed metadata cleanly without stale blob URLs
  useEffect(() => {
    try {
      const serializable = queue
        .filter((q) => q.status !== 'transferring')
        .slice(0, 50)
        .map(({ downloadUrl: _omit, ...rest }) => rest);
      localStorage.setItem(RECORDS_WEB_STORAGE_KEY, JSON.stringify(serializable));
    } catch {
      // ignore storage errors
    }
  }, [queue]);

  const getPeerDisplayTitle = (p: Peer): string => {
    const localRemark = webRemarks[p.peer_id]?.trim();
    return localRemark || p.remark?.trim() || p.display_name;
  };

  const allPeers = useMemo(() => {
    const merged: Peer[] = [];
    if (rtcPeer) {
      merged.push({
        ...rtcPeer,
        online: rtcConnected,
        rtc_connected: rtcConnected,
        trust_level: rtcPeerVerified ? 'trusted_permanent' : 'verified_session',
        network_hint: rtcConnected
          ? rtcPeer.transport_source === 'ws_direct'
            ? rtcPeer.network_hint || 'IP 局域网已直连'
            : '离线局域网 WebRTC 已直连'
          : 'P2P 已断开',
        remark: webRemarks[rtcPeer.peer_id] || rtcPeer.remark,
      });
    }
    for (const bp of Object.values(bcPeers)) {
      if (merged.some((m) => m.peer_id === bp.peer_id)) continue;
      merged.push({
        ...bp,
        rtc_connected: false,
        trust_level: trustedWebPeers[bp.peer_id] ? 'trusted_permanent' : 'unverified',
        network_hint: '离线同机/同浏览器直连 · 点击发送',
        transport_source: 'bc',
        remark: webRemarks[bp.peer_id] || bp.remark,
      });
    }
    for (const dp of discoveredPeers) {
      if (merged.some((m) => m.peer_id === dp.peer_id)) continue;
      merged.push({
        ...dp,
        rtc_connected: false,
        trust_level: trustedWebPeers[dp.peer_id] ? 'trusted_permanent' : 'unverified',
        network_hint: '同局域网在线 · 点击直接配对',
        transport_source: 'rtc_ws',
        remark: webRemarks[dp.peer_id] || dp.remark,
      });
    }
    return merged;
  }, [rtcPeer, rtcConnected, rtcPeerVerified, bcPeers, discoveredPeers, webRemarks, trustedWebPeers]);

  const activePeer = useMemo(
    () => allPeers.find((p) => p.peer_id === selectedPeerId) || allPeers.find((p) => p.online) || null,
    [allPeers, selectedPeerId],
  );

  // Fetch local LAN + Public IPv4/IPv6 addresses (from Vite plugin + browser STUN/API fallback)
  useEffect(() => {
    let cancelled = false;
    const collectAllNetworkAddresses = async () => {
      const merged: AddressCandidate[] = [];
      const seen = new Set<string>();
      const pushUnique = (ip: string, kind: 'lan' | 'public', label: string) => {
        const clean = stripIpBrackets(ip);
        if (!clean || clean === 'localhost' || clean.startsWith('127.') || clean === '::1') return;
        if (seen.has(clean)) return;
        seen.add(clean);
        merged.push({ ip: clean, kind, label });
      };

      try {
        const res = await fetch('/v1/lan-info').then((r) => r.json());
        if (res?.success && Array.isArray(res.lanIps)) {
          for (const item of res.lanIps as AddressCandidate[]) {
            pushUnique(item.ip, item.kind === 'public' ? 'public' : 'lan', item.label || item.ip);
          }
          const curHost = stripIpBrackets(window.location.hostname);
          const prefer =
            (curHost && curHost !== 'localhost' && curHost !== '127.0.0.1' ? curHost : '') ||
            String(res.defaultLanIp || '') ||
            String(res.lanIps[0]?.ip || '');
          if (!cancelled && prefer) setSelectedOriginIp(prefer);
        }
      } catch {
        // Pure static mode without Vite/Node plugin
      }

      const curHost = stripIpBrackets(window.location.hostname);
      if (curHost && curHost !== 'localhost' && !curHost.startsWith('127.') && curHost !== '::1') {
        pushUnique(
          curHost,
          isPrivateOrLocalAddress(curHost) ? 'lan' : 'public',
          curHost,
        );
      }

      let foundPublic = '';
      let foundSource = '';

      try {
        const pubRes = await fetch('/v1/public-ip').then((r) => r.json());
        if (pubRes?.success && pubRes.publicIp) {
          foundPublic = stripIpBrackets(String(pubRes.publicIp));
          foundSource = String(pubRes.source || 'STUN');
        }
      } catch {
        // Ignore when static
      }

      // Also gather ICE candidates in browser (discovers browser LAN host + STUN public srflx even in pure static mode)
      if (typeof RTCPeerConnection !== 'undefined') {
        await new Promise<void>((resolve) => {
          let done = false;
          let pc: RTCPeerConnection | null = null;
          const finish = () => {
            if (done) return;
            done = true;
            window.clearTimeout(timer);
            try {
              pc?.close();
            } catch {
              // ignore
            }
            resolve();
          };
          const timer = window.setTimeout(finish, 1800);
          try {
            pc = new RTCPeerConnection(getWebRtcConfig());
            pc.createDataChannel('probe');
            pc.onicecandidate = (ev) => {
              if (!ev.candidate) {
                finish();
                return;
              }
              const cand = ev.candidate.candidate || '';
              const m = cand.match(/^candidate:\S+ \d+ udp \d+ (\S+) (\d+) typ (host|srflx)\b/i);
              if (!m) return;
              const ip = stripIpBrackets(m[1]);
              if (!ip || ip.endsWith('.local')) return;
              if (m[3].toLowerCase() === 'srflx' && !isPrivateOrLocalAddress(ip)) {
                if (!foundPublic) {
                  foundPublic = ip;
                  foundSource = 'WebRTC STUN';
                }
              } else if (m[3].toLowerCase() === 'host') {
                pushUnique(ip, isPrivateOrLocalAddress(ip) ? 'lan' : 'public', `WebRTC (${ip})`);
              }
            };
            void pc
              .createOffer()
              .then((offer) => pc!.setLocalDescription(offer))
              .catch(() => finish());
          } catch {
            finish();
          }
        });
      }

      if (!foundPublic && (typeof navigator === 'undefined' || navigator.onLine !== false)) {
        try {
          const ctrl = new AbortController();
          const t = window.setTimeout(() => ctrl.abort(), 1800);
          const apiRes = await fetch('https://api64.ipify.org?format=json', { signal: ctrl.signal });
          window.clearTimeout(t);
          if (apiRes.ok) {
            const json = (await apiRes.json()) as { ip?: string };
            const ip = stripIpBrackets(String(json?.ip || ''));
            if (ip && !isPrivateOrLocalAddress(ip)) {
              foundPublic = ip;
              foundSource = 'HTTPS API';
            }
          }
        } catch {
          // Offline or blocked
        }
      }

      if (foundPublic) {
        pushUnique(foundPublic, 'public', `公网 (${foundPublic})`);
      }

      if (cancelled) return;
      setAutoPublicIp(foundPublic);
      setPublicIpSource(foundSource);
      setPublicIpAutoFailed(!foundPublic);
      setAddresses(merged);
      if (!selectedOriginIp && merged.length > 0) {
        setSelectedOriginIp(merged[0].ip);
      }
    };
    void collectAllNetworkAddresses();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    const timer = window.setInterval(() => {
      setTtlSecs((s) => (s > 0 ? s - 1 : 0));
    }, 1000);
    return () => window.clearInterval(timer);
  }, []);

  const allCandidateIps = useMemo(() => {
    const out: string[] = [];
    const seen = new Set<string>();
    const addIp = (raw: string) => {
      const clean = stripIpBrackets(raw);
      if (!clean || clean === 'localhost' || clean.startsWith('127.') || clean === '::1') return;
      if (seen.add(clean)) out.push(clean);
    };
    if (selectedOriginIp) addIp(selectedOriginIp);
    for (const a of addresses) addIp(a.ip);
    if (typeof window !== 'undefined') addIp(window.location.hostname);
    if (manualPublicIp) addIp(manualPublicIp);
    if (autoPublicIp) addIp(autoPublicIp);
    if (out.length === 0 && typeof window !== 'undefined' && window.location.hostname) {
      out.push(stripIpBrackets(window.location.hostname));
    }
    return out.slice(0, 8);
  }, [selectedOriginIp, addresses, manualPublicIp, autoPublicIp]);

  const effectivePublicIp = manualPublicIp || autoPublicIp;

  useEffect(() => {
    let cancelled = false;
    if (typeof window === 'undefined' || !roomId || !roomKey) {
      setPairingUrl('');
      return;
    }
    const portPart = window.location.port ? `:${window.location.port}` : '';
    const primaryHost = selectedOriginIp || window.location.hostname;
    const formattedHost = formatHostForUrl(primaryHost);
    const wsPortNum = window.location.port
      ? Number(window.location.port)
      : window.location.protocol === 'https:'
        ? 443
        : 80;
    const baseUrl = `${window.location.protocol}//${formattedHost}${portPart}/?r=${roomId}#key=${roomKey}`;
    setPairingUrl(baseUrl);

    void encryptQrEndpointBundle(roomKey, {
      p: selfIdentity.peer_id.slice(0, 14),
      n: selfIdentity.display_name.slice(0, 20),
      dt: 'web',
      w: wsPortNum,
      ips: allCandidateIps,
    })
      .then((ep) => {
        if (cancelled) return;
        setPairingUrl(
          `${window.location.protocol}//${formattedHost}${portPart}/?r=${roomId}&ep=${ep}#key=${roomKey}`,
        );
      })
      .catch(() => {
        // Keep baseUrl fallback
      });

    return () => {
      cancelled = true;
    };
  }, [selectedOriginIp, roomId, roomKey, allCandidateIps, selfIdentity]);

  useEffect(() => {
    if (!pairingUrl) return;
    void QRCode.toDataURL(pairingUrl, {
      width: 520,
      margin: 2,
      errorCorrectionLevel: 'L',
      color: { dark: '#000000', light: '#ffffff' },
    }).then(setQrDataUrl);
  }, [pairingUrl]);

  // Camera QR Scanner Modal effect (for scanning Phone Answer QR or Pairing QR)
  useEffect(() => {
    if (!showWebQrScannerModal) return;
    let cancelled = false;
    let stream: MediaStream | null = null;
    let rafId = 0;

    const startScanner = async () => {
      setWebScannerError('');
      if (!navigator.mediaDevices?.getUserMedia) {
        setWebScannerError('当前浏览器不支持摄像头访问（需在 HTTPS 或 localhost 下），请直接复制粘贴对端应答码。');
        return;
      }
      try {
        stream = await navigator.mediaDevices.getUserMedia({
          video: { facingMode: 'environment' },
        });
        if (cancelled) {
          stream.getTracks().forEach((t) => t.stop());
          return;
        }
        if (webScannerVideoRef.current) {
          webScannerVideoRef.current.srcObject = stream;
          await webScannerVideoRef.current.play();
        }
        const BD = (
          window as unknown as {
            BarcodeDetector?: new (opts?: { formats: string[] }) => {
              detect: (source: ImageBitmapSource) => Promise<{ rawValue?: string }[]>;
            };
          }
        ).BarcodeDetector;
        if (!BD) {
          setWebScannerError('当前浏览器内核暂不支持实时二维码解析（Chrome/Edge/Android 完整支持），请直接使用粘贴应答码。');
          return;
        }
        const detector = new BD({ formats: ['qr_code'] });
        const tick = async () => {
          if (cancelled) return;
          const video = webScannerVideoRef.current;
          if (video && video.readyState >= 2) {
            try {
              const codes = await detector.detect(video);
              const val = codes[0]?.rawValue?.trim();
              if (val) {
                setShowWebQrScannerModal(false);
                if (tryParseOfflineSdpCode(val)) {
                  await applyOfflineSdpCode(val);
                } else {
                  setExternalUrl(val);
                  const pl = parsePairingLink(val);
                  if (pl?.ep) {
                    void connectEncryptedEpLink(pl.secretKey, pl.ep);
                  } else if (pl) {
                    connectSession(pl.roomId, pl.secretKey, pl.wsUrl);
                  }
                }
                return;
              }
            } catch {
              // ignore transient frame detect errors
            }
          }
          rafId = window.requestAnimationFrame(() => void tick());
        };
        rafId = window.requestAnimationFrame(() => void tick());
      } catch {
        setWebScannerError('无法打开摄像头（请授予摄像头权限，或直接复制粘贴对端链接 / 应答码）。');
      }
    };

    void startScanner();
    return () => {
      cancelled = true;
      if (rafId) window.cancelAnimationFrame(rafId);
      stream?.getTracks().forEach((t) => t.stop());
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [showWebQrScannerModal]);

  useEffect(() => {
    if (!manualCodeOut) {
      setOfflineCodeQrUrl('');
      return;
    }
    const qrPayload =
      manualCodeOut.startsWith('w1|o|') && typeof window !== 'undefined'
        ? `${window.location.origin}${window.location.pathname}?o=${encodeURIComponent(manualCodeOut)}`
        : manualCodeOut;
    void QRCode.toDataURL(qrPayload, {
      width: 520,
      margin: 2,
      errorCorrectionLevel: 'L',
      color: { dark: '#000000', light: '#ffffff' },
    })
      .then(setOfflineCodeQrUrl)
      .catch(() => setOfflineCodeQrUrl(''));
  }, [manualCodeOut]);

  const cleanupPeer = () => {
    closeTransport(transportRef.current);
    pcRef.current?.close();
    transportRef.current = null;
    roomBridgeEnqueueRef.current = null;
    pcRef.current = null;
    pendingCandidatesRef.current = [];
    autoTrustOnHelloRef.current = false;
    setRtcConnected(false);
    setRtcPinModal(null);
  };

  const failWebRtcTransfer = (reasonText: string) => {
    rxBatchRef.current = null;
    rxStateRef.current = null;
    setSendingBusy(false);
    for (const [offerId, waiter] of Array.from(rtcAcceptWaitersRef.current.entries())) {
      rtcAcceptWaitersRef.current.delete(offerId);
      waiter(false);
    }
    setActiveTransfer((prev) =>
      prev && (prev.status === 'receiving' || prev.status === 'sending' || prev.status === 'waiting_accept')
        ? { ...prev, status: 'failed', speedLabel: reasonText }
        : prev,
    );
  };

  const createInboundProtocolHandler = (
    transport: PeerTransport,
    networkLabel: string,
    sourceKind: 'rtc_ws' | 'ws_direct',
  ) => {
    let msgQueue = Promise.resolve();
    let remoteConfirmedEarly = false;
    const handleMessage = async (rawData: string | ArrayBuffer | Blob) => {
      if (typeof rawData === 'string') {
        const msg = JSON.parse(rawData) as {
          type: string;
          peerId?: string;
          displayName?: string;
          deviceType?: string;
          fingerprint?: string;
          offerId?: string;
          accepted?: boolean;
          senderName?: string;
          files?: { name: string; size: number }[];
          name?: string;
          size?: number;
        };

        if (msg.type === 'peer_hello' || msg.type === 'web_hello') {
          if (msg.type === 'web_hello') {
            setRtcConnected(true);
            try {
              sendTransport(
                transport,
                JSON.stringify({
                  type: 'peer_hello',
                  peerId: selfIdentity.peer_id,
                  displayName: selfIdentity.display_name,
                  deviceType: selfIdentity.device_type,
                  fingerprint: selfIdentity.fingerprint,
                }),
              );
            } catch {
              // ignore
            }
          }
          const pid = msg.peerId?.trim() || 'webrtc_peer';
          const pname = msg.displayName?.trim() || '对端设备';
          const dtype = msg.deviceType || 'laptop';
          const fp = msg.fingerprint?.trim() || '';
          const shouldAutoTrust =
            sourceKind === 'ws_direct' || autoTrustOnHelloRef.current || Boolean(trustedWebRef.current[pid]);
          const nextPeer: Peer = {
            peer_id: pid,
            display_name: pname,
            device_type: dtype,
            fingerprint: fp,
            network_hint: networkLabel,
            trust_level: shouldAutoTrust ? 'trusted_permanent' : 'unverified',
            online: true,
            rtc_connected: true,
            transport_source: sourceKind,
          };
          setRtcPeer(nextPeer);
          setSelectedPeerId(pid);

          if (shouldAutoTrust) {
            try {
              sendTransport(transport, JSON.stringify({ type: 'rtc_pair_decision', accepted: true }));
            } catch {
              // ignore
            }
            const nextTrusted = { ...trustedWebRef.current, [pid]: nextPeer };
            setTrustedWebPeers(nextTrusted);
            localStorage.setItem(TRUSTED_WEB_STORAGE_KEY, JSON.stringify(nextTrusted));
            setRtcPeerVerified(true);
            setRtcPinModal(null);
          } else {
            setRtcPeerVerified(false);
            const pinDigits = deriveClientTofuPin(
              roomIdRef.current || 'offline_webrtc',
              selfIdentity.fingerprint,
              fp,
            );
            setRtcPinModal({
              peerId: pid,
              peerName: pname,
              deviceType: dtype,
              fingerprint: fp || 'sha256:webrtc',
              pinDigits,
              localConfirmed: false,
              remoteConfirmed: remoteConfirmedEarly,
            });
          }
        } else if (msg.type === 'rtc_pair_decision') {
          if (!msg.accepted) {
            setRtcPinModal(null);
            setRtcPeerVerified(false);
            showToast('对端拒绝了安全核对，已断开连接', 'error');
            cleanupPeer();
            return;
          }
          remoteConfirmedEarly = true;
          const cur = rtcPinModalRef.current;
          if (cur) {
            if (cur.localConfirmed) {
              const savedPeer: Peer = {
                peer_id: cur.peerId,
                display_name: cur.peerName,
                device_type: cur.deviceType,
                fingerprint: cur.fingerprint,
                network_hint: 'P2P · 已信任',
                trust_level: 'trusted_permanent',
                online: true,
                rtc_connected: true,
                transport_source: sourceKind,
              };
              const nextTrusted = { ...trustedWebRef.current, [cur.peerId]: savedPeer };
              setTrustedWebPeers(nextTrusted);
              localStorage.setItem(TRUSTED_WEB_STORAGE_KEY, JSON.stringify(nextTrusted));
              setRtcPeerVerified(true);
              setRtcPinModal(null);
              showToast(`已完成与 ${cur.peerName} 的安全核对`, 'success');
            } else {
              setRtcPinModal((prev) => (prev ? { ...prev, remoteConfirmed: true } : null));
            }
          }
        } else if (msg.type === 'file_offer' && msg.offerId && msg.files) {
          const totalBytes = msg.files.reduce((sum, f) => sum + (f.size || 0), 0);
          setPendingRtcOffer({
            offerId: msg.offerId,
            senderName: msg.senderName || '对端设备',
            files: msg.files,
            totalBytes,
          });
        } else if (msg.type === 'file_accept' && msg.offerId) {
          const resolver = rtcAcceptWaitersRef.current.get(msg.offerId);
          if (resolver) {
            rtcAcceptWaitersRef.current.delete(msg.offerId);
            resolver(Boolean(msg.accepted));
          }
        } else if (msg.type === 'file_cancel') {
          failWebRtcTransfer('对端已取消传输');
          showToast('对端已取消文件传输', 'error');
        } else if (msg.type === 'file_meta' && msg.name) {
          let writer: FileSystemWritableFileStream | undefined;
          let streamId: string | undefined;
          if (!rxBatchRef.current && 'showSaveFilePicker' in window) {
            try {
              const picker = (window as unknown as {
                showSaveFilePicker: (opts: { suggestedName: string }) => Promise<FileSystemFileHandle>;
              }).showSaveFilePicker;
              const handle = await picker({ suggestedName: msg.name });
              writer = await handle.createWritable();
            } catch {
              writer = undefined;
            }
          }
          if (!writer && navigator.serviceWorker?.controller) {
            streamId = safeRandomHex(8);
            navigator.serviceWorker.controller.postMessage({
              type: 'OPEN_STREAM',
              streamId,
              fileName: msg.name,
            });
            const a = document.createElement('a');
            a.href = `/__whoosh_stream/download/${streamId}`;
            a.download = msg.name;
            a.click();
          }
          rxStateRef.current = {
            name: msg.name,
            size: msg.size ?? 0,
            received: 0,
            startedAt: performance.now(),
            writer,
            chunks: [],
            streamId,
          };
          if (!rxBatchRef.current) {
            rxBatchRef.current = {
              offerId: `rtc_${Date.now()}`,
              peerName: rtcPeer?.display_name || '对端设备',
              totalBytes: msg.size ?? 0,
              receivedTotal: 0,
              expectedFiles: 1,
              completedFiles: 0,
              startedAt: performance.now(),
            };
          }
          setActiveTransfer((prev) => ({
            id: prev?.id || rxBatchRef.current!.offerId,
            direction: 'receive',
            peerName: prev?.peerName || '对端设备',
            fileSummary: msg.name!,
            progressPct: prev?.progressPct ?? 0,
            receivedBytes: prev?.receivedBytes ?? 0,
            totalBytes: prev?.totalBytes || msg.size || 0,
            speedLabel: prev?.speedLabel || '0.0 MB/s',
            status: 'receiving',
          }));
          setQueue((q) => [
            {
              id: `${msg.name!}_${Date.now()}`,
              name: msg.name!,
              size: msg.size ?? 0,
              direction: 'receive',
              peerName: rtcPeer?.display_name || '对端设备',
              progress: 0,
              speedMbps: 0,
              status: 'transferring',
              createdAtMs: Date.now(),
            },
            ...q,
          ]);
        } else if (msg.type === 'file_eof' && rxStateRef.current) {
          const rx = rxStateRef.current;
          rxStateRef.current = null;
          let downloadUrl: string | undefined;
          if (rx.writer) {
            await rx.writer.close();
          } else if (rx.streamId && navigator.serviceWorker?.controller) {
            navigator.serviceWorker.controller.postMessage({
              type: 'PUSH_CHUNK',
              streamId: rx.streamId,
              done: true,
            });
          } else if (rx.chunks.length > 0) {
            const blob = new Blob(rx.chunks as BlobPart[]);
            downloadUrl = URL.createObjectURL(blob);
            const a = document.createElement('a');
            a.href = downloadUrl;
            a.download = rx.name;
            a.click();
          }
          setQueue((q) =>
            q.map((it) =>
              it.name === rx.name && it.status === 'transferring'
                ? { ...it, progress: 100, status: 'completed', downloadUrl }
                : it,
            ),
          );
          if (rxBatchRef.current) {
            rxBatchRef.current.completedFiles += 1;
          }
          const batchDone =
            !rxBatchRef.current ||
            rxBatchRef.current.completedFiles >= rxBatchRef.current.expectedFiles ||
            rxBatchRef.current.receivedTotal >= rxBatchRef.current.totalBytes;
          if (batchDone) {
            rxBatchRef.current = null;
          }
          setActiveTransfer((prev) =>
            prev
              ? {
                  ...prev,
                  progressPct: batchDone ? 100 : prev.progressPct,
                  receivedBytes: batchDone
                    ? Math.max(prev.receivedBytes, prev.totalBytes)
                    : prev.receivedBytes,
                  status: batchDone ? 'completed' : 'receiving',
                }
              : null,
          );
          showToast(`已接收 ${rx.name}`, 'success');
        }
      } else if (rxStateRef.current) {
        const buf = rawData instanceof ArrayBuffer ? rawData : await rawData.arrayBuffer();
        const rx = rxStateRef.current;
        const chunk = new Uint8Array(buf);
        rx.received += chunk.byteLength;
        if (rx.writer) {
          await rx.writer.write(chunk);
        } else if (rx.streamId && navigator.serviceWorker?.controller) {
          navigator.serviceWorker.controller.postMessage(
            { type: 'PUSH_CHUNK', streamId: rx.streamId, chunk: buf, done: false },
            [buf],
          );
        } else {
          rx.chunks.push(chunk);
        }
        const secs = Math.max((performance.now() - rx.startedAt) / 1000, 0.001);
        const speed = rx.received / (1024 * 1024) / secs;
        const pct = rx.size > 0 ? Math.min(100, Math.round((rx.received * 100) / rx.size)) : 100;
        setQueue((q) =>
          q.map((it) =>
            it.name === rx.name && it.status === 'transferring'
              ? { ...it, progress: pct, speedMbps: speed }
              : it,
          ),
        );
        if (rxBatchRef.current) {
          rxBatchRef.current.receivedTotal += chunk.byteLength;
          const b = rxBatchRef.current;
          const bSecs = Math.max((performance.now() - b.startedAt) / 1000, 0.001);
          const bSpeed = b.receivedTotal / (1024 * 1024) / bSecs;
          const bPct = b.totalBytes > 0 ? Math.min(100, Math.round((b.receivedTotal * 100) / b.totalBytes)) : 100;
          setActiveTransfer((prev) =>
            prev
              ? {
                  ...prev,
                  fileSummary: rx.name,
                  receivedBytes: b.receivedTotal,
                  totalBytes: b.totalBytes || prev.totalBytes,
                  progressPct: bPct,
                  speedLabel: `${bSpeed.toFixed(1)} MB/s`,
                  status: 'receiving',
                }
              : null,
          );
        }
      }
    };
    return (data: string | ArrayBuffer | Blob) => {
      msgQueue = msgQueue.then(() => handleMessage(data)).catch(() => {});
    };
  };

  const setupDataChannel = (dc: RTCDataChannel) => {
    dc.binaryType = 'arraybuffer';
    dc.bufferedAmountLowThreshold = LOW_WATERMARK;
    const transport: PeerTransport = { kind: 'rtc', channel: dc };
    transportRef.current = transport;
    const enqueueMessage = createInboundProtocolHandler(
      transport,
      '离线局域网 WebRTC 已直连',
      'rtc_ws',
    );

    dc.onopen = () => {
      setRtcConnected(true);
      showToast('P2P 直连通道已建立（可离线高速传输）', 'success');
      try {
        dc.send(
          JSON.stringify({
            type: 'peer_hello',
            peerId: selfIdentity.peer_id,
            displayName: selfIdentity.display_name,
            deviceType: selfIdentity.device_type,
            fingerprint: selfIdentity.fingerprint,
          }),
        );
      } catch {
        // ignore
      }
    };

    dc.onclose = () => {
      failWebRtcTransfer('P2P 连接已断开');
      setRtcConnected(false);
    };
    dc.onerror = () => {
      failWebRtcTransfer('P2P 连接异常中断');
    };
    dc.onmessage = (evt) => {
      enqueueMessage(evt.data as string | ArrayBuffer | Blob);
    };
  };

  const connectDirectIpWebSocket = (hit: DirectIpProbeHit) => {
    if (hit.deviceType === 'web_hub') {
      const targetWsUrl = `${hit.scheme}://${formatHostForUrl(hit.host)}:${hit.wsPort}/v1/ws`;
      pendingAutoPairRef.current = true;
      connectSession(undefined, undefined, targetWsUrl);
      showToast(`正在连接到 ${hit.host}:${hit.wsPort} 局域网节点…`, 'info');
      return;
    }

    cleanupPeer();
    const targetWsUrl = `${hit.scheme}://${formatHostForUrl(hit.host)}:${hit.wsPort}/v1/web/ws`;
    const ws = new WebSocket(targetWsUrl);
    ws.binaryType = 'arraybuffer';
    const transport: PeerTransport = { kind: 'ws_direct', socket: ws };
    transportRef.current = transport;
    autoTrustOnHelloRef.current = true;
    const enqueueMessage = createInboundProtocolHandler(
      transport,
      `IP 直连 · ${hit.host}:${hit.wsPort}`,
      'ws_direct',
    );

    ws.onopen = () => {
      if (transportRef.current !== transport) return;
      setRtcConnected(true);
      setRtcPeer({
        peer_id: hit.peerId,
        display_name: hit.displayName,
        device_type: hit.deviceType || 'desktop',
        fingerprint: hit.fingerprint,
        network_hint: `IP 直连 · ${hit.host}:${hit.wsPort}`,
        trust_level: 'trusted_permanent',
        online: true,
        rtc_connected: true,
        transport_source: 'ws_direct',
      });
      setSelectedPeerId(hit.peerId);
      setRtcPeerVerified(true);
      ws.send(
        JSON.stringify({
          type: 'web_hello',
          peerId: selfIdentity.peer_id,
          displayName: selfIdentity.display_name,
          deviceType: selfIdentity.device_type,
          fingerprint: selfIdentity.fingerprint,
        }),
      );
      showToast(`已通过 IP 直连到 ${hit.displayName}`, 'success');
    };

    ws.onmessage = (evt) => {
      if (transportRef.current !== transport) return;
      enqueueMessage(evt.data as string | ArrayBuffer | Blob);
    };

    ws.onerror = () => {
      if (transportRef.current !== transport) return;
      failWebRtcTransfer('IP 直连通道异常中断');
      setRtcConnected(false);
    };

    ws.onclose = () => {
      if (transportRef.current !== transport) return;
      failWebRtcTransfer('IP 直连已断开');
      setRtcConnected(false);
    };
  };

  const createPeerConnection = (activeRoomId: string, secretKey: string, isInitiator: boolean) => {
    cleanupPeer();
    const pc = new RTCPeerConnection(getWebRtcConfig());
    pcRef.current = pc;

    pc.onconnectionstatechange = () => {
      if (
        pc.connectionState === 'disconnected' ||
        pc.connectionState === 'failed' ||
        pc.connectionState === 'closed'
      ) {
        failWebRtcTransfer('P2P 连接已断开');
      }
    };

    pc.onicecandidate = async (ev) => {
      if (!ev.candidate || !wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) return;
      const sealed = await sealSignalJson(secretKey, { kind: 'candidate', candidate: ev.candidate });
      wsRef.current.send(JSON.stringify({ type: 'signal_relay', room_id: activeRoomId, payload: { sealed } }));
    };

    pc.ondatachannel = (ev) => setupDataChannel(ev.channel);

    if (isInitiator) {
      const dc = pc.createDataChannel('whoosh-data');
      setupDataChannel(dc);
      void pc.createOffer().then(async (offer) => {
        await pc.setLocalDescription(offer);
        const sealed = await sealSignalJson(secretKey, { kind: 'sdp', sdp: offer });
        wsRef.current?.send(JSON.stringify({ type: 'signal_relay', room_id: activeRoomId, payload: { sealed } }));
      });
    }
  };

  const closeActiveWs = () => {
    const prev = wsRef.current;
    wsRef.current = null;
    if (prev) {
      prev.onopen = null;
      prev.onmessage = null;
      prev.onerror = null;
      prev.onclose = null;
      try {
        prev.close();
      } catch {
        // ignore
      }
    }
  };

  const connectSession = (existingRoom?: string, existingKey?: string, overrideWsUrl?: string) => {
    closeActiveWs();
    cleanupPeer();
    setPeerLocked(false);

    isCreatorRef.current = !existingRoom;
    const key = existingKey || generateRoomKeyBase64Url();
    roomKeyRef.current = key;
    setRoomKey(key);

    let ws: WebSocket;
    try {
      ws = new WebSocket(overrideWsUrl || wsUrl);
    } catch {
      setWsConnected(false);
      setStaticFallbackMode(true);
      return;
    }
    ws.binaryType = 'arraybuffer';
    wsRef.current = ws;

    ws.onopen = () => {
      if (wsRef.current !== ws) return;
      setWsConnected(true);
      setStaticFallbackMode(false);
      ws.send(
        JSON.stringify({
          type: 'announce_peer',
          peer_id: selfIdentity.peer_id,
          display_name: selfIdentity.display_name,
          device_type: selfIdentity.device_type,
          fingerprint: selfIdentity.fingerprint,
        }),
      );
      if (existingRoom) {
        ws.send(JSON.stringify({ type: 'join_room', room_id: existingRoom, peer_role: 'guest' }));
      } else {
        ws.send(JSON.stringify({ type: 'create_room' }));
      }
    };

    ws.onmessage = async (evt) => {
      if (wsRef.current !== ws) return;
      if (typeof evt.data !== 'string') {
        roomBridgeEnqueueRef.current?.(evt.data as ArrayBuffer | Blob);
        return;
      }
      const pkt = JSON.parse(evt.data) as {
        type: string;
        room_id?: string;
        secret_key?: string;
        ttl_secs?: number;
        locked?: boolean;
        peer_role?: string;
        peers?: { peer_id: string; display_name: string; device_type: string; fingerprint: string; online: boolean }[];
        from_peer?: { peer_id: string; display_name: string };
        payload?: { sealed?: string };
        message?: string;
      };

      if (
        pkt.type === 'web_hello' ||
        pkt.type === 'peer_hello' ||
        pkt.type === 'rtc_pair_decision' ||
        pkt.type === 'file_offer' ||
        pkt.type === 'file_accept' ||
        pkt.type === 'file_meta' ||
        pkt.type === 'file_eof' ||
        pkt.type === 'file_cancel'
      ) {
        if (!roomBridgeEnqueueRef.current || transportRef.current?.kind !== 'ws_room') {
          const rt: PeerTransport = { kind: 'ws_room', socket: ws };
          transportRef.current = rt;
          autoTrustOnHelloRef.current = true;
          roomBridgeEnqueueRef.current = createInboundProtocolHandler(
            rt,
            '扫码局域网直连',
            'ws_direct',
          );
        }
        roomBridgeEnqueueRef.current(evt.data);
        return;
      }

      if (pkt.type === 'peers_snapshot' && Array.isArray(pkt.peers)) {
        const mapped: Peer[] = pkt.peers.map((p) => ({
          peer_id: p.peer_id,
          display_name: p.display_name,
          device_type: p.device_type || 'laptop',
          fingerprint: p.fingerprint,
          network_hint: '同局域网在线 · 点击配对',
          trust_level: trustedWebRef.current[p.peer_id] ? 'trusted_permanent' : 'unverified',
          online: true,
          transport_source: 'rtc_ws',
        }));
        setDiscoveredPeers(mapped);
        if (pendingAutoPairRef.current && mapped.length > 0) {
          pendingAutoPairRef.current = false;
          const secret = generateRoomKeyBase64Url();
          ws.send(
            JSON.stringify({
              type: 'direct_pair_invite',
              target_peer_id: mapped[0].peer_id,
              secret_key: secret,
            }),
          );
          showToast(`已发现 ${mapped[0].display_name}，正在建立 P2P 连接…`, 'info');
        }
      } else if (pkt.type === 'room_created' && pkt.room_id) {
        roomIdRef.current = pkt.room_id;
        setRoomId(pkt.room_id);
        setTtlSecs(pkt.ttl_secs ?? 300);
      } else if (pkt.type === 'direct_pair_ready' && pkt.room_id && pkt.secret_key) {
        isCreatorRef.current = true;
        roomIdRef.current = pkt.room_id;
        roomKeyRef.current = pkt.secret_key;
        setRoomId(pkt.room_id);
        setRoomKey(pkt.secret_key);
      } else if (pkt.type === 'direct_pair_invite' && pkt.room_id && pkt.secret_key) {
        isCreatorRef.current = false;
        roomIdRef.current = pkt.room_id;
        roomKeyRef.current = pkt.secret_key;
        setRoomId(pkt.room_id);
        setRoomKey(pkt.secret_key);
        ws.send(JSON.stringify({ type: 'join_room', room_id: pkt.room_id, peer_role: 'guest' }));
        showToast(`${pkt.from_peer?.display_name || '局域网设备'} 发起 P2P 连接`, 'info');
      } else if (pkt.type === 'peer_joined' && pkt.room_id) {
        roomIdRef.current = pkt.room_id;
        setRoomId(pkt.room_id);
        setPeerLocked(Boolean(pkt.locked));
        if (pkt.peer_role !== 'mobile_ws' && !pcRef.current) {
          createPeerConnection(pkt.room_id, roomKeyRef.current, isCreatorRef.current);
        }
      } else if (pkt.type === 'signal_relay' && pkt.payload?.sealed && pcRef.current) {
        try {
          const inner = await openSignalJson<{
            kind: string;
            sdp?: RTCSessionDescriptionInit;
            candidate?: RTCIceCandidateInit;
          }>(roomKeyRef.current, pkt.payload.sealed);
          if (inner.kind === 'sdp' && inner.sdp) {
            await pcRef.current.setRemoteDescription(new RTCSessionDescription(inner.sdp));
            for (const c of pendingCandidatesRef.current) {
              try {
                await pcRef.current.addIceCandidate(new RTCIceCandidate(c));
              } catch {
                // ignore stale candidate
              }
            }
            pendingCandidatesRef.current = [];
            if (inner.sdp.type === 'offer') {
              const ans = await pcRef.current.createAnswer();
              await pcRef.current.setLocalDescription(ans);
              const sealed = await sealSignalJson(roomKeyRef.current, { kind: 'sdp', sdp: ans });
              ws.send(JSON.stringify({ type: 'signal_relay', room_id: pkt.room_id, payload: { sealed } }));
            }
          } else if (inner.kind === 'candidate' && inner.candidate) {
            if (pcRef.current.remoteDescription) {
              await pcRef.current.addIceCandidate(new RTCIceCandidate(inner.candidate));
            } else {
              pendingCandidatesRef.current.push(inner.candidate);
            }
          }
        } catch {
          // ignore invalid frames
        }
      } else if (pkt.type === 'error' && pkt.message) {
        showToast(pkt.message, 'error');
      }
    };

    ws.onerror = () => {
      if (wsRef.current !== ws) return;
      setWsConnected(false);
      setStaticFallbackMode(true);
    };

    ws.onclose = () => {
      if (wsRef.current !== ws) return;
      setWsConnected(false);
    };
  };

  // Zero-backend offline same-browser discovery & WebRTC signaling via BroadcastChannel
  useEffect(() => {
    if (typeof BroadcastChannel === 'undefined') return;
    const bc = new BroadcastChannel(OFFLINE_BC_NAME);
    bcRef.current = bc;

    const upsertBcPeer = (rawPeer?: {
      peer_id?: string;
      display_name?: string;
      device_type?: string;
      fingerprint?: string;
    }) => {
      const pid = rawPeer?.peer_id?.trim();
      if (!pid || pid === selfIdentity.peer_id) return;
      bcLastSeenRef.current.set(pid, Date.now());
      setBcPeers((prev) => ({
        ...prev,
        [pid]: {
          peer_id: pid,
          display_name: rawPeer?.display_name || '浏览器标签页',
          device_type: rawPeer?.device_type || 'laptop',
          fingerprint: rawPeer?.fingerprint || '',
          network_hint: '离线同机直连 · 点击发送',
          trust_level: trustedWebRef.current[pid] ? 'trusted_permanent' : 'unverified',
          online: true,
          transport_source: 'bc',
        },
      }));
    };

    bc.onmessage = async (ev) => {
      const msg = (ev.data || {}) as {
        type?: string;
        to?: string;
        from?: { peer_id: string; display_name: string; device_type: string; fingerprint: string };
        peer?: { peer_id: string; display_name: string; device_type: string; fingerprint: string };
        peerId?: string;
        sdp?: RTCSessionDescriptionInit;
        candidate?: RTCIceCandidateInit;
      };
      if (msg.type === 'bc_hello' && msg.peer && msg.peer.peer_id !== selfIdentity.peer_id) {
        upsertBcPeer(msg.peer);
        bc.postMessage({ type: 'bc_here', to: msg.peer.peer_id, peer: selfIdentity });
      } else if (msg.type === 'bc_here' && msg.to === selfIdentity.peer_id && msg.peer) {
        upsertBcPeer(msg.peer);
      } else if (msg.type === 'bc_bye' && msg.peerId) {
        const goneId = msg.peerId;
        bcLastSeenRef.current.delete(goneId);
        setBcPeers((prev) => {
          if (!prev[goneId]) return prev;
          const next = { ...prev };
          delete next[goneId];
          return next;
        });
      } else if (msg.type === 'bc_signal' && msg.to === selfIdentity.peer_id && msg.from) {
        upsertBcPeer(msg.from);
        if (msg.sdp?.type === 'offer') {
          cleanupPeer();
          const pc = new RTCPeerConnection({ iceServers: [] });
          pcRef.current = pc;
          const targetId = msg.from.peer_id;
          pc.ondatachannel = (e) => setupDataChannel(e.channel);
          pc.onicecandidate = (e) => {
            if (e.candidate) {
              bc.postMessage({
                type: 'bc_signal',
                from: selfIdentity,
                to: targetId,
                candidate: e.candidate.toJSON(),
              });
            }
          };
          await pc.setRemoteDescription(new RTCSessionDescription(msg.sdp));
          for (const c of pendingCandidatesRef.current) {
            try {
              await pc.addIceCandidate(new RTCIceCandidate(c));
            } catch {
              // ignore
            }
          }
          pendingCandidatesRef.current = [];
          const ans = await pc.createAnswer();
          await pc.setLocalDescription(ans);
          bc.postMessage({ type: 'bc_signal', from: selfIdentity, to: targetId, sdp: ans });
          showToast(`${msg.from.display_name} 发起离线同机 P2P 连接`, 'info');
        } else if (msg.sdp?.type === 'answer' && pcRef.current) {
          await pcRef.current.setRemoteDescription(new RTCSessionDescription(msg.sdp));
          for (const c of pendingCandidatesRef.current) {
            try {
              await pcRef.current.addIceCandidate(new RTCIceCandidate(c));
            } catch {
              // ignore
            }
          }
          pendingCandidatesRef.current = [];
        } else if (msg.candidate && pcRef.current) {
          if (pcRef.current.remoteDescription) {
            try {
              await pcRef.current.addIceCandidate(new RTCIceCandidate(msg.candidate));
            } catch {
              // ignore
            }
          } else {
            pendingCandidatesRef.current.push(msg.candidate);
          }
        }
      }
    };

    const announceBc = () => bc.postMessage({ type: 'bc_hello', peer: selfIdentity });
    announceBc();
    const hb = window.setInterval(() => {
      announceBc();
      const now = Date.now();
      for (const [pid, ts] of bcLastSeenRef.current.entries()) {
        if (now - ts > 10000) {
          bcLastSeenRef.current.delete(pid);
          setBcPeers((prev) => {
            if (!prev[pid]) return prev;
            const next = { ...prev };
            delete next[pid];
            return next;
          });
        }
      }
    }, 3500);
    const onUnload = () => bc.postMessage({ type: 'bc_bye', peerId: selfIdentity.peer_id });
    window.addEventListener('beforeunload', onUnload);
    return () => {
      window.clearInterval(hb);
      window.removeEventListener('beforeunload', onUnload);
      onUnload();
      bc.close();
      bcRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selfIdentity]);

  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    const o = params.get('o');
    if (o) {
      setStaticFallbackMode(true);
      void applyOfflineSdpCode(o);
      return () => {
        closeActiveWs();
        cleanupPeer();
      };
    }
    const r = params.get('r') || undefined;
    const hashMatch = window.location.hash.match(/key=([^&]+)/);
    const k = hashMatch ? hashMatch[1] : undefined;
    connectSession(r, k);

    return () => {
      closeActiveWs();
      cleanupPeer();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Drag & Drop staging
  useEffect(() => {
    let depth = 0;
    const onDragEnter = (e: DragEvent) => {
      if (e.dataTransfer?.types.includes('Files')) {
        depth++;
        setDragOverlayActive(true);
      }
    };
    const onDragOver = (e: DragEvent) => {
      if (e.dataTransfer?.types.includes('Files')) e.preventDefault();
    };
    const onDragLeave = () => {
      depth = Math.max(0, depth - 1);
      if (depth === 0) setDragOverlayActive(false);
    };
    const onDrop = (e: DragEvent) => {
      e.preventDefault();
      depth = 0;
      setDragOverlayActive(false);
      if (e.dataTransfer?.files && e.dataTransfer.files.length > 0) {
        stagePickedFiles(e.dataTransfer.files);
      }
    };
    window.addEventListener('dragenter', onDragEnter);
    window.addEventListener('dragover', onDragOver);
    window.addEventListener('dragleave', onDragLeave);
    window.addEventListener('drop', onDrop);
    return () => {
      window.removeEventListener('dragenter', onDragEnter);
      window.removeEventListener('dragover', onDragOver);
      window.removeEventListener('dragleave', onDragLeave);
      window.removeEventListener('drop', onDrop);
    };
  }, []);

  const stagePickedFiles = (files: FileList | null) => {
    if (!files || files.length === 0) return;
    const additions: StagedFile[] = Array.from(files).map((file, idx) => ({
      id: `${Date.now()}_${idx}_${file.name}`,
      file,
    }));
    setStagedFiles((prev) => [...prev, ...additions]);
  };

  const pairWithDiscoveredPeer = async (peer: Peer) => {
    if (peer.transport_source === 'bc' && bcRef.current) {
      cleanupPeer();
      const bc = bcRef.current;
      const pc = new RTCPeerConnection({ iceServers: [] });
      pcRef.current = pc;
      const dc = pc.createDataChannel('whoosh-data');
      setupDataChannel(dc);
      pc.onicecandidate = (e) => {
        if (e.candidate) {
          bc.postMessage({
            type: 'bc_signal',
            from: selfIdentity,
            to: peer.peer_id,
            candidate: e.candidate.toJSON(),
          });
        }
      };
      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      bc.postMessage({
        type: 'bc_signal',
        from: selfIdentity,
        to: peer.peer_id,
        sdp: offer,
      });
      showToast(`正在通过离线本地通道连接 ${getPeerDisplayTitle(peer)}…`, 'info');
      return;
    }

    if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) {
      showToast('本地信令尚未就绪，请尝试直接输入 IP 或使用离线连接码', 'info');
      return;
    }
    const secret = generateRoomKeyBase64Url();
    wsRef.current.send(
      JSON.stringify({
        type: 'direct_pair_invite',
        target_peer_id: peer.peer_id,
        secret_key: secret,
      }),
    );
    showToast(`正在与 ${getPeerDisplayTitle(peer)} 建立离线直连…`, 'info');
  };

  const confirmSendStaged = async () => {
    if (stagedFiles.length === 0 || sendingBusy) return;
    const transport = transportRef.current;
    if (!transport || !isTransportOpen(transport)) {
      showToast('请先点击设备配对，或通过 IP / 扫码 / 连接码建立 P2P 连接后再发送', 'error');
      return;
    }
    const files = stagedFiles.map((s) => s.file);
    abortTxRef.current = false;
    setSendingBusy(true);
    const offerId = `web_tx_${Date.now()}`;
    const totalAllBytes = files.reduce((s, f) => s + f.size, 0);
    const summary = files.length === 1 ? files[0].name : `${files[0].name} 等 ${files.length} 项文件`;
    const peerLabel = rtcPeer ? getPeerDisplayTitle(rtcPeer) : '对端设备';
    setActiveTransfer({
      id: offerId,
      direction: 'send',
      peerName: peerLabel,
      fileSummary: summary,
      progressPct: 0,
      receivedBytes: 0,
      totalBytes: totalAllBytes,
      speedLabel: '等待对端确认…',
      status: 'waiting_accept',
    });

    const filesMeta = files.map((f) => ({ name: f.name, size: f.size }));
    const accepted = await new Promise<boolean>((resolve) => {
      const timer = window.setTimeout(() => {
        rtcAcceptWaitersRef.current.delete(offerId);
        resolve(false);
      }, 60000);
      rtcAcceptWaitersRef.current.set(offerId, (ok) => {
        window.clearTimeout(timer);
        resolve(ok);
      });
      sendTransport(
        transport,
        JSON.stringify({
          type: 'file_offer',
          offerId,
          senderName: selfIdentity.display_name,
          files: filesMeta,
        }),
      );
      showToast('已发送传输请求，等待对端确认…', 'info');
    });

    if (!accepted) {
      setSendingBusy(false);
      setActiveTransfer((prev) =>
        prev?.id === offerId ? { ...prev, status: 'failed', speedLabel: '对端拒收或超时' } : prev,
      );
      showToast('对端拒收或确认超时', 'error');
      return;
    }

    const started = Date.now();
    let sentTotal = 0;
    try {
      for (const file of files) {
        sendTransport(transport, JSON.stringify({ type: 'file_meta', name: file.name, size: file.size }));
        setQueue((q) => [
          {
            id: `${offerId}_${file.name}`,
            name: file.name,
            size: file.size,
            direction: 'send',
            peerName: peerLabel,
            progress: 0,
            speedMbps: 0,
            status: 'transferring',
            createdAtMs: Date.now(),
          },
          ...q,
        ]);
        let offset = 0;
        while (offset < file.size) {
          if (abortTxRef.current) {
            sendTransport(transport, JSON.stringify({ type: 'file_cancel', offerId }));
            throw new Error('已取消发送');
          }
          const buffered =
            transport.kind === 'rtc' ? transport.channel.bufferedAmount : transport.socket.bufferedAmount;
          if (buffered > HIGH_WATERMARK) {
            await waitForTransportDrain(transport, 15000);
          }
          const slice = file.slice(offset, offset + CHUNK_SIZE);
          const buf = await slice.arrayBuffer();
          sendTransport(transport, buf);
          offset += buf.byteLength;
          sentTotal += buf.byteLength;
          const secs = Math.max((Date.now() - started) / 1000, 0.001);
          const mbps = sentTotal / (1024 * 1024) / secs;
          const pct = totalAllBytes > 0 ? Math.min(100, Math.round((sentTotal * 100) / totalAllBytes)) : 100;
          setActiveTransfer((prev) =>
            prev
              ? {
                  ...prev,
                  fileSummary: file.name,
                  progressPct: pct,
                  receivedBytes: sentTotal,
                  totalBytes: totalAllBytes,
                  speedLabel: `${mbps.toFixed(1)} MB/s`,
                  status: 'sending',
                }
              : prev,
          );
          setQueue((q) =>
            q.map((it) =>
              it.id === `${offerId}_${file.name}`
                ? { ...it, progress: file.size > 0 ? Math.round((offset * 100) / file.size) : 100, speedMbps: mbps }
                : it,
            ),
          );
          if (file.size > CHUNK_SIZE * 2) {
            await new Promise((r) => setTimeout(r, 10));
          }
        }
        sendTransport(transport, JSON.stringify({ type: 'file_eof', name: file.name }));
        setQueue((q) =>
          q.map((it) =>
            it.id === `${offerId}_${file.name}` ? { ...it, progress: 100, status: 'completed' } : it,
          ),
        );
      }
      setActiveTransfer((prev) =>
        prev ? { ...prev, progressPct: 100, receivedBytes: totalAllBytes, status: 'completed' } : prev,
      );
      setStagedFiles([]);
      showToast(`已成功发送 ${files.length} 个文件`, 'success');
    } catch (err) {
      setActiveTransfer((prev) =>
        prev ? { ...prev, status: 'failed', speedLabel: '发送中断' } : prev,
      );
      showToast(`发送失败：${err instanceof Error ? err.message : String(err)}`, 'error');
    } finally {
      setSendingBusy(false);
    }
  };

  const respondRtcOffer = (accept: boolean) => {
    if (!pendingRtcOffer) return;
    const offer = pendingRtcOffer;
    setPendingRtcOffer(null);
    if (isTransportOpen(transportRef.current) && transportRef.current) {
      sendTransport(
        transportRef.current,
        JSON.stringify({ type: 'file_accept', offerId: offer.offerId, accepted: accept }),
      );
    }
    if (accept) {
      const summary =
        offer.files.length === 1
          ? offer.files[0].name
          : `${offer.files[0]?.name || '文件'} 等 ${offer.files.length} 项`;
      rxBatchRef.current = {
        offerId: offer.offerId,
        peerName: offer.senderName,
        totalBytes: offer.totalBytes,
        receivedTotal: 0,
        expectedFiles: Math.max(offer.files.length, 1),
        completedFiles: 0,
        startedAt: performance.now(),
      };
      setActiveTransfer({
        id: offer.offerId,
        direction: 'receive',
        peerName: offer.senderName,
        fileSummary: summary,
        progressPct: 0,
        receivedBytes: 0,
        totalBytes: offer.totalBytes,
        speedLabel: '0.0 MB/s',
        status: 'receiving',
      });
    } else {
      showToast('已拒收文件请求', 'info');
    }
  };

  const probeAndPromptDirectIp = async (
    host: string,
    explicitPort?: number,
    explicitSecure?: boolean,
  ) => {
    if (probingIp) return;
    setProbingIp(true);
    setLanPermissionGuideModal(null);
    const targetIsLan = isPrivateOrLocalAddress(host);
    // LAN targets on 8080/45890/5133 use plaintext HTTP/WS unless user explicitly typed https:// / wss://.
    const useSecure =
      explicitSecure !== undefined
        ? explicitSecure
        : !targetIsLan &&
          typeof window !== 'undefined' &&
          window.location.protocol === 'https:';
    const httpProto = useSecure ? 'https' : 'http';
    const wsScheme: 'ws' | 'wss' = useSecure ? 'wss' : 'ws';
    const ports = explicitPort ? [explicitPort] : [8080, 45890, 5133];
    const formattedHost = formatHostForUrl(host);
    let browserSecurityBlocked = false;

    const probeViaWebSocket = (port: number): Promise<DirectIpProbeHit | null> =>
      new Promise((resolve) => {
        if (port === 5133 && !explicitPort) {
          resolve(null);
          return;
        }
        let settled = false;
        let probeWs: WebSocket | null = null;
        const finish = (hit: DirectIpProbeHit | null) => {
          if (settled) return;
          settled = true;
          window.clearTimeout(timer);
          try {
            probeWs?.close();
          } catch {
            // ignore
          }
          resolve(hit);
        };
        const timer = window.setTimeout(() => finish(null), 1800);
        try {
          probeWs = new WebSocket(`${wsScheme}://${formattedHost}:${port}/v1/web/ws`);
          probeWs.onopen = () => {
            probeWs?.send(
              JSON.stringify({
                type: 'web_hello',
                peerId: `${selfIdentity.peer_id}_probe`,
                displayName: selfIdentity.display_name,
                deviceType: selfIdentity.device_type,
                fingerprint: selfIdentity.fingerprint,
              }),
            );
          };
          probeWs.onmessage = (ev) => {
            if (typeof ev.data !== 'string') return;
            try {
              const pkt = JSON.parse(ev.data) as {
                type?: string;
                peerId?: string;
                displayName?: string;
                deviceType?: string;
                fingerprint?: string;
              };
              if (pkt.type === 'peer_hello' && pkt.peerId) {
                finish({
                  host,
                  port,
                  peerId: pkt.peerId,
                  displayName: pkt.displayName || `Whoosh 设备 (${host})`,
                  deviceType: pkt.deviceType || (port === 45890 ? 'mobile' : 'desktop'),
                  fingerprint: pkt.fingerprint || '',
                  wsPort: port,
                  scheme: wsScheme,
                });
              }
            } catch {
              // ignore non-json frame
            }
          };
          probeWs.onerror = () => finish(null);
          probeWs.onclose = () => finish(null);
        } catch {
          // Mixed-content / PNA SecurityError when HTTPS page constructs ws:// to private IP without permission
          browserSecurityBlocked = true;
          finish(null);
        }
      });

    const probes = ports.map(async (port): Promise<DirectIpProbeHit | null> => {
      const ctrl = new AbortController();
      const timer = window.setTimeout(() => ctrl.abort(), 2500);
      try {
        const res = await fetch(`${httpProto}://${formattedHost}:${port}/v1/web/hello`, {
          signal: ctrl.signal,
        });
        if (res.ok) {
          const json = (await res.json()) as {
            success?: boolean;
            peer_id?: string;
            display_name?: string;
            device_type?: string;
            fingerprint?: string;
            ws_port?: number;
          };
          if (json?.success && json.peer_id) {
            return {
              host,
              port,
              peerId: json.peer_id,
              displayName: json.display_name || `Whoosh 设备 (${host})`,
              deviceType: json.device_type || 'desktop',
              fingerprint: json.fingerprint || '',
              wsPort: json.ws_port && json.ws_port > 0 ? json.ws_port : port,
              scheme: wsScheme,
            };
          }
        }
      } catch {
        // Fallback to direct WebSocket probe when fetch/PNA preflight is blocked
      } finally {
        window.clearTimeout(timer);
      }
      return probeViaWebSocket(port);
    });

    try {
      const results = await Promise.all(probes);
      const hits = results.filter((r): r is DirectIpProbeHit => r !== null);
      if (hits.length === 0) {
        const pageIsRemote =
          typeof window !== 'undefined' &&
          !isPrivateOrLocalAddress(window.location.hostname);
        if (targetIsLan && (browserSecurityBlocked || pageIsRemote)) {
          const isHttpsPage =
            typeof window !== 'undefined' && window.location.protocol === 'https:';
          setLanPermissionGuideModal({
            host,
            explicitPort,
            explicitSecure,
            ports,
            isHttpsPage,
            isNonSecurePublicHttp: !isHttpsPage && pageIsRemote,
            explicitBlockedError: browserSecurityBlocked,
          });
          showToast(
            isHttpsPage
              ? '当前公网 HTTPS 页面拦截了局域网明文连接，请按弹窗提示放行「不安全内容」后重试'
              : '浏览器安全策略限制了公网页面访问局域网 IP，请按弹窗提示处理',
            'error',
          );
          return;
        }
        showToast(
          `未在 ${host} 发现 Whoosh 设备（已尝试端口 ${ports.join(' / ')}）`,
          'error',
        );
        return;
      }
      const preferred =
        hits.find((h) => h.deviceType !== 'web_hub') || hits[0];
      setExternalUrl('');
      setDirectIpConfirmModal(preferred);
    } finally {
      setProbingIp(false);
    }
  };

  const applyOfflineSdpCode = async (rawCode: string) => {
    const sdp = tryParseOfflineSdpCode(rawCode);
    if (!sdp) {
      showToast('无效的离线连接码', 'error');
      return;
    }
    try {
      if (sdp.type === 'offer') {
        cleanupPeer();
        const pc = new RTCPeerConnection(getWebRtcConfig());
        pcRef.current = pc;
        pc.ondatachannel = (ev) => setupDataChannel(ev.channel);
        await pc.setRemoteDescription(new RTCSessionDescription(sdp));
        const ans = await pc.createAnswer();
        await pc.setLocalDescription(ans);
        await new Promise<void>((resolve) => {
          const t = window.setTimeout(resolve, 1200);
          pc.onicegatheringstatechange = () => {
            if (pc.iceGatheringState === 'complete') {
              window.clearTimeout(t);
              resolve();
            }
          };
        });
        const code = encodeCompactSdp(pc.localDescription || ans, manualPublicIp);
        setManualCodeOut(code);
        setManualOfferInput('');
        setExternalUrl('');
        showToast('已生成精简离线应答码，可扫码或复制发回发起方', 'success');
      } else if (sdp.type === 'answer' && pcRef.current) {
        await pcRef.current.setRemoteDescription(new RTCSessionDescription(sdp));
        setManualOfferInput('');
        setExternalUrl('');
        showToast('应答码已导入，正在建立离线直连…', 'info');
      }
    } catch {
      showToast('导入离线连接码失败', 'error');
    }
  };

  const connectEncryptedEpLink = async (
    secretKey: string,
    ep: string,
    roomIdFromUrl = '',
  ): Promise<boolean> => {
    setProbingIp(true);
    try {
      const bundle = await decryptQrEndpointBundle(secretKey, ep);
      if (!bundle || bundle.ips.length === 0) {
        showToast('解密配对链接失败，请确认二维码完整有效', 'error');
        return false;
      }
      if (bundle.dt === 'web' && bundle.w > 0) {
        for (const rawIp of bundle.ips) {
          const host = stripIpBrackets(rawIp);
          if (!host) continue;
          const fHost = formatHostForUrl(host);
          const wsScheme: 'ws' | 'wss' =
            !isPrivateOrLocalAddress(host) &&
            typeof window !== 'undefined' &&
            window.location.protocol === 'https:'
              ? 'wss'
              : 'ws';
          const httpProto = wsScheme === 'wss' ? 'https' : 'http';
          const ctrl = new AbortController();
          const timer = window.setTimeout(() => ctrl.abort(), 1400);
          try {
            const res = await fetch(`${httpProto}://${fHost}:${bundle.w}/v1/health`, {
              signal: ctrl.signal,
            });
            if (res.ok) {
              connectSession(
                roomIdFromUrl || undefined,
                secretKey,
                `${wsScheme}://${fHost}:${bundle.w}/v1/ws`,
              );
              showToast(`已解密并接入 ${host}:${bundle.w} 网页节点`, 'success');
              return true;
            }
          } catch {
            // Try next candidate IP
          } finally {
            window.clearTimeout(timer);
          }
        }
      }
      const ports = Array.from(
        new Set(
          [bundle.w, bundle.h, bundle.dt === 'mobile' ? 45890 : 8080, 45890, 8080].filter(
            (p) => Number.isInteger(p) && p > 0,
          ),
        ),
      );
      for (const rawIp of bundle.ips) {
        const host = stripIpBrackets(rawIp);
        if (!host) continue;
        const fHost = formatHostForUrl(host);
        const wsScheme: 'ws' | 'wss' =
          !isPrivateOrLocalAddress(host) &&
          typeof window !== 'undefined' &&
          window.location.protocol === 'https:'
            ? 'wss'
            : 'ws';
        const httpProto = wsScheme === 'wss' ? 'https' : 'http';
        for (const port of ports) {
          const ctrl = new AbortController();
          const timer = window.setTimeout(() => ctrl.abort(), 1400);
          try {
            const res = await fetch(`${httpProto}://${fHost}:${port}/v1/web/hello`, {
              signal: ctrl.signal,
            });
            if (res.ok) {
              const json = (await res.json()) as {
                success?: boolean;
                peer_id?: string;
                display_name?: string;
                device_type?: string;
                fingerprint?: string;
                ws_port?: number;
              };
              if (json?.success && json.peer_id) {
                connectDirectIpWebSocket({
                  host,
                  port,
                  peerId: json.peer_id,
                  displayName: json.display_name || bundle.n,
                  deviceType: json.device_type || bundle.dt,
                  fingerprint: json.fingerprint || bundle.fp,
                  wsPort: json.ws_port && json.ws_port > 0 ? json.ws_port : port,
                  scheme: wsScheme,
                });
                return true;
              }
            }
          } catch {
            // Try next port/IP
          } finally {
            window.clearTimeout(timer);
          }
        }
      }
      showToast(
        `已解密 ${bundle.n} 的 ${bundle.ips.length} 条地址，但均无法直连（请确认在同一局域网或设备在线）`,
        'error',
      );
      return false;
    } finally {
      setProbingIp(false);
    }
  };

  const joinExternalInput = () => {
    const trimmed = externalUrl.trim();
    if (!trimmed) {
      showToast('请输入设备 IP（如 192.168.1.25）或粘贴配对链接', 'info');
      return;
    }
    const parsedLink = parsePairingLink(trimmed);
    if (parsedLink?.ep) {
      setExternalUrl('');
      void connectEncryptedEpLink(parsedLink.secretKey, parsedLink.ep, parsedLink.roomId);
      showToast('正在解密配对链接并逐个探测通道…', 'info');
      return;
    }
    if (parsedLink) {
      setExternalUrl('');
      connectSession(parsedLink.roomId, parsedLink.secretKey, parsedLink.wsUrl);
      showToast('正在加入局域网直连房间…', 'info');
      return;
    }
    if (tryParseOfflineSdpCode(trimmed)) {
      void applyOfflineSdpCode(trimmed);
      return;
    }
    const bareIp = parseBareIpOrHostPort(trimmed);
    if (bareIp) {
      void probeAndPromptDirectIp(bareIp.host, bareIp.port, bareIp.explicitSecure);
      return;
    }
    showToast('无法识别的地址格式：请输入局域网 IP（如 192.168.1.25）或完整配对链接', 'error');
  };

  // Pure static serverless manual WebRTC Offer/Answer exchange when opened without Vite/Node
  const createManualOfflineOffer = async (overrideManualPub?: string) => {
    cleanupPeer();
    const pc = new RTCPeerConnection(getWebRtcConfig());
    pcRef.current = pc;
    const dc = pc.createDataChannel('whoosh-data');
    setupDataChannel(dc);
    const offer = await pc.createOffer();
    await pc.setLocalDescription(offer);
    await new Promise<void>((resolve) => {
      const t = window.setTimeout(resolve, 1400);
      pc.onicegatheringstatechange = () => {
        if (pc.iceGatheringState === 'complete') {
          window.clearTimeout(t);
          resolve();
        }
      };
    });
    const code = encodeCompactSdp(
      pc.localDescription || offer,
      overrideManualPub !== undefined ? overrideManualPub : manualPublicIp,
    );
    setManualCodeOut(code);
  };

  useEffect(() => {
    if (staticFallbackMode && !rtcConnected && !manualCodeOut) {
      void createManualOfflineOffer();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [staticFallbackMode, rtcConnected]);

  const saveWebManualPublicIp = (clearOnly = false) => {
    const cleaned = clearOnly ? '' : stripIpBrackets(manualPublicIpInput.trim());
    if (!clearOnly && !isValidPublicOrLanIp(cleaned)) {
      showToast('请输入有效的 IPv4 或 IPv6 公网地址（如 203.0.113.10 或 2408:8207::1）', 'error');
      return;
    }
    setManualPublicIp(cleaned);
    try {
      if (cleaned) localStorage.setItem(MANUAL_PUBLIC_IP_WEB_KEY, cleaned);
      else localStorage.removeItem(MANUAL_PUBLIC_IP_WEB_KEY);
    } catch {
      // ignore storage errors
    }
    setShowManualPublicIpModal(false);
    if (staticFallbackMode && !rtcConnected) {
      void createManualOfflineOffer(cleaned);
    }
    showToast(
      clearOnly ? '已清除手动公网 IP 并更新二维码' : `已设置公网 IP (${cleaned}) 并写入二维码`,
      'success',
    );
  };

  const acceptManualOfflineCode = async () => {
    const raw = manualOfferInput.trim();
    if (!raw) return;
    await applyOfflineSdpCode(raw);
  };

  const savePeerRemark = (peer: Peer, remark: string) => {
    const clean = remark.trim();
    const next = { ...webRemarks };
    if (clean) next[peer.peer_id] = clean;
    else delete next[peer.peer_id];
    setWebRemarks(next);
    localStorage.setItem(REMARKS_WEB_STORAGE_KEY, JSON.stringify(next));
    showToast(clean ? `已修改设备名称：${clean}` : '已恢复默认名称', 'success');
  };

  const deletePeer = (peer: Peer) => {
    const nextTrusted = { ...trustedWebPeers };
    delete nextTrusted[peer.peer_id];
    setTrustedWebPeers(nextTrusted);
    localStorage.setItem(TRUSTED_WEB_STORAGE_KEY, JSON.stringify(nextTrusted));
    if (rtcPeer?.peer_id === peer.peer_id) {
      setRtcPeer(null);
      cleanupPeer();
    }
    setManagePeerModal(null);
    showToast('已删除设备记录', 'info');
  };

  return (
    <main className="web-shell">
      {toast && (
        <div className={`floating-toast ${toast.kind}`}>
          <span>{toast.text}</span>
          <button
            type="button"
            style={{ border: 'none', background: 'transparent', cursor: 'pointer', fontWeight: 800, color: 'inherit' }}
            onClick={() => setToast(null)}
          >
            ✕
          </button>
        </div>
      )}

      {dragOverlayActive && (
        <div className="file-drop-overlay">
          <div className="file-drop-sheet">
            <h2 style={{ margin: '0 0 8px' }}>松开鼠标即可添加文件</h2>
            <p style={{ margin: 0, color: 'var(--muted)' }}>
              将自动加入待发送清单，零外网纯局域网高速直传
            </p>
          </div>
        </div>
      )}

      <input
        ref={fileInputRef}
        type="file"
        multiple
        data-testid="web-file-input"
        style={{ display: 'none' }}
        onChange={(e) => {
          stagePickedFiles(e.target.files);
          e.target.value = '';
        }}
      />

      <header className="web-navbar">
        <div className="web-brand-row">
          <img className="web-brand-logo" src="/app-icon.png" alt="whoosh!" />
          <div>
            <h1 className="brand-shimmer-title">whoosh! Web</h1>
            <div style={{ fontSize: 12, color: 'var(--muted)', fontWeight: 600 }}>
              离线局域网点对点快传 · 设备 / 扫码 / 记录一页直达
            </div>
          </div>
        </div>
        <span className={`status-chip ${rtcConnected ? 'connected' : 'connecting'}`} data-testid="rtc-status">
          {rtcConnected
            ? '● P2P 已直连（离线可用）'
            : wsConnected
              ? `⏳ 本地信令就绪 · 房间 ${ttlSecs}s${peerLocked ? ' · 已锁定' : ''}`
              : '⚡ 纯静态离线连接模式'}
        </span>
      </header>

      {pendingRtcOffer && (
        <div className="pastel-panel" style={{ padding: 16 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', flexWrap: 'wrap', gap: 10 }}>
            <div>
              <strong>
                收到来自 {pendingRtcOffer.senderName} 的文件（{pendingRtcOffer.files.length} 项 · {formatBytes(pendingRtcOffer.totalBytes)}）
              </strong>
              <div style={{ fontSize: 12.5, color: 'var(--muted)', marginTop: 4 }}>
                {pendingRtcOffer.files.map((f) => f.name).join('、')}
              </div>
            </div>
            <div style={{ display: 'flex', gap: 10 }}>
              <button type="button" className="pill-btn primary" data-testid="web-accept-receive-btn" onClick={() => respondRtcOffer(true)}>
                接收文件
              </button>
              <button type="button" className="pill-btn" onClick={() => respondRtcOffer(false)}>
                拒收
              </button>
            </div>
          </div>
        </div>
      )}

      <section className="single-page-top-grid">
        {/* 1. 设备列表 */}
        <div className="soft-card" data-testid="web-device-list">
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, flexWrap: 'wrap', marginBottom: 14 }}>
            <div>
              <h2 style={{ margin: 0, fontSize: 18 }}>设备列表 ({allPeers.length})</h2>
              <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>
                同局域网打开本网页的设备会自动出现在此；点击直连并发送文件
              </div>
            </div>
            <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
              <div className="view-seg">
                <button
                  type="button"
                  className={`view-seg-btn ${peerViewMode === 'grid' ? 'active' : ''}`}
                  onClick={() => {
                    setPeerViewMode('grid');
                    localStorage.setItem(VIEW_MODE_STORAGE_KEY, 'grid');
                  }}
                >
                  宫格
                </button>
                <button
                  type="button"
                  className={`view-seg-btn ${peerViewMode === 'list' ? 'active' : ''}`}
                  onClick={() => {
                    setPeerViewMode('list');
                    localStorage.setItem(VIEW_MODE_STORAGE_KEY, 'list');
                  }}
                >
                  列表
                </button>
              </div>
              <button type="button" className="pill-btn primary" onClick={() => fileInputRef.current?.click()}>
                + 选择文件
              </button>
            </div>
          </div>

          {allPeers.length === 0 ? (
            <div style={{ textAlign: 'center', padding: '28px 12px', flex: 1, display: 'flex', flexDirection: 'column', alignItems: 'center', justifyContent: 'center' }}>
              <img
                src="/assets/glass/empty_radar.png"
                alt="radar"
                style={{ width: 88, height: 88, objectFit: 'contain', marginBottom: 10 }}
              />
              <div style={{ fontWeight: 700, fontSize: 15, marginBottom: 4 }}>等待局域网设备上线</div>
              <div style={{ fontSize: 12.5, color: 'var(--muted)' }}>
                同一 Wi-Fi 下用手机或另一台电脑扫右侧二维码（或直接访问当前局域网地址）即可自动发现
              </div>
            </div>
          ) : (
            <div className={peerViewMode === 'grid' ? 'peer-grid' : 'peer-list'}>
              {allPeers.map((p) => {
                const meta = getPeerStateMeta(p);
                const isSelected = activePeer?.peer_id === p.peer_id;
                return (
                  <div
                    key={p.peer_id}
                    className={`${peerViewMode === 'grid' ? 'peer-card-clay' : 'peer-list-row'} ${meta.stateClass} ${isSelected ? 'selected' : ''}`}
                    onClick={() => {
                      setSelectedPeerId(p.peer_id);
                      if (!p.rtc_connected) {
                        void pairWithDiscoveredPeer(p);
                      } else if (stagedFiles.length === 0) {
                        fileInputRef.current?.click();
                      }
                    }}
                    onContextMenu={(e) => {
                      e.preventDefault();
                      setRemarkInput(webRemarks[p.peer_id] ?? p.remark ?? '');
                      setManagePeerModal(p);
                    }}
                    onTouchStart={() => {
                      longPressTimerRef.current = window.setTimeout(() => {
                        setRemarkInput(webRemarks[p.peer_id] ?? p.remark ?? '');
                        setManagePeerModal(p);
                      }, 520);
                    }}
                    onTouchEnd={() => {
                      if (longPressTimerRef.current !== null) {
                        window.clearTimeout(longPressTimerRef.current);
                        longPressTimerRef.current = null;
                      }
                    }}
                  >
                    <div style={{ display: 'flex', alignItems: 'center', gap: 11, minWidth: 0, flex: 1 }}>
                      <span className="peer-3d-box">
                        <img className="peer-3d-thumb" src={getPeerImageSrc(p.device_type, p.display_name)} alt={p.display_name} />
                        <span className="peer-dot" />
                      </span>
                      <div style={{ minWidth: 0, flex: 1 }}>
                        <div className="peer-title" style={{ fontWeight: 800, fontSize: 14, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                          {getPeerDisplayTitle(p)}
                        </div>
                        <div style={{ fontSize: 11.5, color: 'var(--muted)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', marginTop: 2 }}>
                          {p.network_hint}
                        </div>
                      </div>
                    </div>
                    <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, marginTop: peerViewMode === 'grid' ? 10 : 0 }}>
                      <span
                        style={{
                          padding: '3px 8px',
                          borderRadius: 9999,
                          fontSize: 11,
                          fontWeight: 700,
                          background: meta.badgeBg,
                          color: meta.badgeColor,
                        }}
                      >
                        {meta.label}
                      </span>
                      <button
                        type="button"
                        className="pill-btn"
                        style={{ padding: '4px 9px', fontSize: 11 }}
                        onClick={(e) => {
                          e.stopPropagation();
                          setRemarkInput(webRemarks[p.peer_id] ?? p.remark ?? '');
                          setManagePeerModal(p);
                        }}
                      >
                        管理
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}

          {stagedFiles.length > 0 && (
            <div className="staged-strip" data-testid="web-staged-list">
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', flexWrap: 'wrap', gap: 8, marginBottom: 8 }}>
                <strong style={{ fontSize: 13.5 }}>
                  待发送文件（{stagedFiles.length} 项 · {formatBytes(stagedFiles.reduce((s, f) => s + f.file.size, 0))}）
                </strong>
                <div style={{ display: 'flex', gap: 8 }}>
                  <button type="button" className="pill-btn" onClick={() => setStagedFiles([])}>
                    清空
                  </button>
                  <button
                    type="button"
                    className="pill-btn primary"
                    data-testid="web-confirm-send-btn"
                    disabled={sendingBusy}
                    onClick={() => void confirmSendStaged()}
                  >
                    {sendingBusy ? '发送中…' : `发送给 ${rtcPeer ? getPeerDisplayTitle(rtcPeer) : '对端'}`}
                  </button>
                </div>
              </div>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                {stagedFiles.map((item, idx) => (
                  <div
                    key={item.id}
                    data-testid="web-staged-item"
                    style={{
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      background: '#fff',
                      padding: '8px 12px',
                      borderRadius: 12,
                      fontSize: 13,
                    }}
                  >
                    <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                      {item.file.name} ({formatBytes(item.file.size)})
                    </span>
                    <button
                      type="button"
                      className="pill-btn"
                      data-testid={`web-remove-staged-${idx}`}
                      style={{ padding: '3px 9px', fontSize: 11.5 }}
                      onClick={() => setStagedFiles((prev) => prev.filter((x) => x.id !== item.id))}
                    >
                      移除
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>

        {/* 2. 扫描页面（离线局域网二维码 + 配对链接接入） */}
        <div className="pastel-panel" data-testid="web-scan-section">
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, marginBottom: 10 }}>
            <h2 style={{ margin: 0, fontSize: 18 }}>扫码连接</h2>
            {staticFallbackMode && (
              <button type="button" className="pill-btn" onClick={() => connectSession()}>
                重连信令
              </button>
            )}
          </div>

          {!staticFallbackMode ? (
            <>
              {addresses.length > 0 && (
                <div className="origin-chip-grid" style={{ marginBottom: 10 }}>
                  {addresses.map((a) => (
                    <button
                      key={a.ip}
                      type="button"
                      className={`origin-chip ${selectedOriginIp === a.ip ? 'active' : ''}`}
                      onClick={() => setSelectedOriginIp(a.ip)}
                    >
                      <span className={`origin-tag ${a.kind === 'public' ? 'public' : 'lan'}`}>
                        {a.kind === 'public' ? '公网' : 'LAN'}
                      </span>
                      <span>{a.ip}</span>
                    </button>
                  ))}
                  {manualPublicIp && !addresses.some((a) => a.ip === manualPublicIp) && (
                    <span className="origin-chip active">
                      <span className="origin-tag public">公网</span>
                      <span>{manualPublicIp}</span>
                    </span>
                  )}
                </div>
              )}

              <div
                data-testid="web-multi-ip-summary"
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 8,
                  flexWrap: 'wrap',
                  fontSize: 11.5,
                  color: 'var(--muted)',
                  background: 'rgba(255,255,255,0.7)',
                  padding: '6px 10px',
                  borderRadius: 12,
                  marginBottom: 8,
                }}
              >
                <span>
                  已加密封装 {allCandidateIps.length} 条通道
                  {effectivePublicIp ? `（含公网 ${effectivePublicIp}）` : '（仅局域网 · 未检测到公网 IP）'}
                </span>
                <button
                  type="button"
                  className="pill-btn"
                  data-testid="web-manual-public-ip-btn"
                  style={{ padding: '3px 9px', fontSize: 11 }}
                  onClick={() => {
                    setManualPublicIpInput(manualPublicIp);
                    setShowManualPublicIpModal(true);
                  }}
                >
                  {manualPublicIp ? '修改公网 IP' : '设置公网 IP'}
                </button>
              </div>

              <div style={{ textAlign: 'center', margin: '10px 0 12px' }}>
                {qrDataUrl ? (
                  <>
                    <img
                      src={qrDataUrl}
                      alt="whoosh! Pairing QR"
                      data-testid="pairing-qr-img"
                      onClick={() => setQrZoomUrl(qrDataUrl)}
                      title="点击放大二维码"
                      style={{
                        width: 256,
                        height: 256,
                        maxWidth: '100%',
                        borderRadius: 20,
                        background: '#fff',
                        padding: 10,
                        cursor: 'zoom-in',
                        boxShadow: '0 6px 20px rgba(30, 36, 56, 0.08)',
                      }}
                    />
                    <div style={{ fontSize: 11.5, color: 'var(--muted)', marginTop: 6 }}>
                      点击二维码可放大扫码
                    </div>
                  </>
                ) : (
                  <div style={{ padding: 48, color: 'var(--muted)' }}>正在生成局域网二维码…</div>
                )}
              </div>

              <div
                data-testid="pairing-url"
                data-full-url={pairingUrl}
                className="selectable-text"
                style={{
                  fontSize: 11.5,
                  color: 'var(--muted)',
                  wordBreak: 'break-all',
                  background: 'rgba(255,255,255,0.78)',
                  padding: '8px 10px',
                  borderRadius: 12,
                  marginBottom: 10,
                }}
              >
                {pairingUrl || '正在建房…'}
              </div>

              <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 14 }}>
                <button
                  type="button"
                  className="pill-btn primary"
                  onClick={() => {
                    if (pairingUrl) {
                      void navigator.clipboard?.writeText(pairingUrl);
                      showToast('已复制离线配对链接', 'success');
                    }
                  }}
                >
                  复制链接
                </button>
                <button type="button" className="pill-btn" onClick={() => connectSession()}>
                  刷新二维码
                </button>
              </div>

              <div style={{ borderTop: '1px solid rgba(99,140,235,0.16)', paddingTop: 12 }}>
                <div style={{ fontSize: 12.5, fontWeight: 700, marginBottom: 6 }}>
                  输入对方 IP 地址或粘贴配对链接（无需密钥）
                </div>
                <div style={{ display: 'flex', gap: 8 }}>
                  <input
                    className="desk-input"
                    data-testid="direct-ip-or-link-input"
                    value={externalUrl}
                    onChange={(e) => setExternalUrl(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') joinExternalInput();
                    }}
                    placeholder="输入 192.168.x.x（或 ip:port / 配对链接）"
                  />
                  <button
                    type="button"
                    className="pill-btn primary"
                    data-testid="direct-ip-or-link-btn"
                    disabled={probingIp}
                    onClick={joinExternalInput}
                  >
                    {probingIp ? '探测中…' : '连接'}
                  </button>
                </div>
              </div>
            </>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
              <div style={{ fontSize: 12.5, fontWeight: 700 }}>
                输入对端 IP 地址直接连接（支持桌面端/手机端/网页端，无需密钥）
              </div>
              <div style={{ display: 'flex', gap: 8 }}>
                <input
                  className="desk-input"
                  data-testid="direct-ip-or-link-input"
                  value={externalUrl}
                  onChange={(e) => setExternalUrl(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') joinExternalInput();
                  }}
                  placeholder="输入 192.168.x.x 或 192.168.x.x:8080"
                />
                <button
                  type="button"
                  className="pill-btn primary"
                  data-testid="direct-ip-or-link-btn"
                  disabled={probingIp}
                  onClick={joinExternalInput}
                >
                  {probingIp ? '探测中…' : 'IP 直连'}
                </button>
              </div>
              <div style={{ borderTop: '1px solid rgba(99,140,235,0.16)', paddingTop: 10, display: 'flex', flexDirection: 'column', gap: 8 }}>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                  <p style={{ margin: 0, fontSize: 12, color: 'var(--muted)' }}>
                    纯离线扫码直连（手机 App 可直接扫下方二维码；内含 LAN + {effectivePublicIp ? `公网 ${effectivePublicIp}` : '多网段'} 候选地址）：
                  </p>
                  <button
                    type="button"
                    className="pill-btn"
                    data-testid="web-manual-public-ip-btn"
                    style={{ padding: '4px 10px', fontSize: 11.5 }}
                    onClick={() => {
                      setManualPublicIpInput(manualPublicIp);
                      setShowManualPublicIpModal(true);
                    }}
                  >
                    {manualPublicIp ? `公网 IP: ${manualPublicIp}` : '设置公网 IP'}
                  </button>
                </div>
                <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
                  <button
                    type="button"
                    className="pill-btn primary"
                    onClick={() => {
                      void createManualOfflineOffer();
                      showToast('已刷新精简离线二维码', 'success');
                    }}
                  >
                    刷新离线二维码
                  </button>
                  <button
                    type="button"
                    className="pill-btn"
                    data-testid="web-open-qr-scanner-btn"
                    onClick={() => setShowWebQrScannerModal(true)}
                  >
                    摄像头扫手机应答码
                  </button>
                </div>
                {manualCodeOut ? (
                  <div>
                    {offlineCodeQrUrl && (
                      <div style={{ textAlign: 'center', margin: '6px 0 10px' }}>
                        <img
                          src={offlineCodeQrUrl}
                          alt="Offline P2P QR"
                          data-testid="offline-qr-img"
                          onClick={() => setQrZoomUrl(offlineCodeQrUrl)}
                          title="点击放大二维码"
                          style={{
                            width: 256,
                            height: 256,
                            maxWidth: '100%',
                            borderRadius: 20,
                            background: '#fff',
                            padding: 10,
                            cursor: 'zoom-in',
                            boxShadow: '0 6px 20px rgba(30, 36, 56, 0.08)',
                          }}
                        />
                        <div style={{ fontSize: 11.5, color: 'var(--muted)', marginTop: 6 }}>
                          手机 App 或浏览器扫码接入（点击可放大）
                        </div>
                      </div>
                    )}
                    <textarea
                      className="desk-input selectable-text"
                      rows={3}
                      readOnly
                      value={manualCodeOut}
                      style={{ fontSize: 11 }}
                    />
                    <button
                      type="button"
                      className="pill-btn"
                      style={{ marginTop: 6 }}
                      onClick={() => {
                        void navigator.clipboard?.writeText(manualCodeOut);
                        showToast('已复制离线连接码', 'success');
                      }}
                    >
                      复制连接码
                    </button>
                  </div>
                ) : (
                  <div style={{ fontSize: 12, color: 'var(--muted)', padding: '10px 0' }}>
                    正在收集本地与公网 WebRTC 地址并生成离线二维码…
                  </div>
                )}
                <textarea
                  className="desk-input"
                  rows={3}
                  value={manualOfferInput}
                  onChange={(e) => setManualOfferInput(e.target.value)}
                  placeholder="2. 粘贴手机生成的应答码 (w1|a|…) 或点击上方「摄像头扫手机应答码」"
                  style={{ fontSize: 11 }}
                />
                <button type="button" className="pill-btn primary" onClick={() => void acceptManualOfflineCode()}>
                  导入并建立直连
                </button>
              </div>
            </div>
          )}
        </div>
      </section>

      {/* 3. 传输记录 */}
      <section className="records-card" data-testid="web-history-section">
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 12, flexWrap: 'wrap', gap: 8 }}>
          <h2 style={{ margin: 0, fontSize: 18 }}>传输记录 ({queue.length})</h2>
          {queue.length > 0 && (
            <button
              type="button"
              className="pill-btn"
              onClick={() => setQueue((prev) => prev.filter((q) => q.status === 'transferring'))}
            >
              清空记录
            </button>
          )}
        </div>

        {activeTransfer && (
          <div
            data-testid="web-top-receive-bar"
            className={`active-transfer-box ${activeTransfer.status === 'failed' ? 'is-failed' : ''}`}
          >
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
              <div>
                <strong>
                  {activeTransfer.status === 'completed'
                    ? `✓ ${activeTransfer.direction === 'send' ? '发送完成' : '接收完成'} · ${activeTransfer.fileSummary}`
                    : activeTransfer.status === 'failed'
                      ? `✕ ${activeTransfer.direction === 'send' ? '发送中断' : '接收中断'} · ${activeTransfer.fileSummary}`
                      : `${activeTransfer.direction === 'send' ? '正在发送到' : '正在接收来自'} ${activeTransfer.peerName} · ${activeTransfer.fileSummary}`}
                </strong>
                <span style={{ marginLeft: 10, fontSize: 13, fontWeight: 700 }}>
                  {activeTransfer.progressPct}% ({formatBytes(activeTransfer.receivedBytes)} / {formatBytes(activeTransfer.totalBytes)}) · {activeTransfer.speedLabel}
                </span>
              </div>
              <div style={{ display: 'flex', gap: 8 }}>
                {(activeTransfer.status === 'receiving' || activeTransfer.status === 'sending') && (
                  <button
                    type="button"
                    className="pill-btn danger"
                    style={{ padding: '4px 10px', fontSize: 12 }}
                    onClick={() => {
                      abortTxRef.current = true;
                    }}
                  >
                    取消
                  </button>
                )}
                {activeTransfer.status !== 'receiving' && activeTransfer.status !== 'sending' && (
                  <button
                    type="button"
                    className="pill-btn"
                    style={{ padding: '4px 10px', fontSize: 12 }}
                    onClick={() => setActiveTransfer(null)}
                  >
                    关闭
                  </button>
                )}
              </div>
            </div>
            <div className="notify-progress-track">
              <div className="notify-progress-fill" style={{ width: `${Math.max(4, activeTransfer.progressPct)}%` }} />
            </div>
          </div>
        )}

        {queue.length === 0 ? (
          <p style={{ margin: 0, color: 'var(--muted)', fontSize: 13.5 }}>暂无传输记录</p>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            {queue.map((item) => (
              <div
                key={item.id}
                style={{
                  background: 'var(--bg-soft)',
                  padding: '11px 15px',
                  borderRadius: 16,
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  gap: 10,
                  flexWrap: 'wrap',
                }}
              >
                <div>
                  <strong style={{ fontSize: 14 }}>{item.name}</strong>
                  <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>
                    {item.direction === 'send' ? '发送到' : '来自'} {item.peerName} · {formatBytes(item.size)} ·{' '}
                    {item.status === 'completed' ? '已完成' : item.status === 'failed' ? '已中断' : `${item.progress}%`} · {item.speedMbps.toFixed(1)} MB/s
                  </div>
                </div>
                {item.downloadUrl && (
                  <a className="pill-btn primary" href={item.downloadUrl} download={item.name} style={{ textDecoration: 'none' }}>
                    保存文件
                  </a>
                )}
              </div>
            ))}
          </div>
        )}
      </section>

      {/* 设备管理弹窗（改名 / 删除） */}
      {managePeerModal && (
        <div className="modal-backdrop" onClick={() => setManagePeerModal(null)}>
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <h3 style={{ margin: '0 0 8px' }}>管理设备 · {getPeerDisplayTitle(managePeerModal)}</h3>
            <p style={{ margin: '0 0 12px', fontSize: 12.5, color: 'var(--muted)' }}>
              原名称：{managePeerModal.display_name} · ID：<code>{managePeerModal.peer_id}</code>
            </p>
            <input
              className="desk-input"
              value={remarkInput}
              onChange={(e) => setRemarkInput(e.target.value)}
              placeholder="修改设备名称（留空恢复原名）"
              style={{ marginBottom: 14 }}
            />
            <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8 }}>
              <button type="button" className="pill-btn danger" onClick={() => deletePeer(managePeerModal)}>
                删除设备
              </button>
              <div style={{ display: 'flex', gap: 8 }}>
                <button type="button" className="pill-btn" onClick={() => setManagePeerModal(null)}>
                  取消
                </button>
                <button
                  type="button"
                  className="pill-btn primary"
                  onClick={() => {
                    savePeerRemark(managePeerModal, remarkInput);
                    setManagePeerModal(null);
                  }}
                >
                  保存名称
                </button>
              </div>
            </div>
          </div>
        </div>
      )}

      {/* IP 直连确认弹窗 */}
      {directIpConfirmModal && (
        <div className="modal-backdrop" onClick={() => setDirectIpConfirmModal(null)}>
          <div
            className="modal-card"
            data-testid="direct-ip-confirm-modal"
            onClick={(e) => e.stopPropagation()}
          >
            <h3 style={{ margin: '0 0 8px' }}>确认连接局域网设备</h3>
            <p style={{ margin: '0 0 12px', fontSize: 13, color: 'var(--muted)' }}>
              已在目标地址探测到以下 Whoosh 设备（无需密钥）：
            </p>
            <div
              style={{
                background: 'var(--bg-soft)',
                borderRadius: 16,
                padding: '12px 14px',
                marginBottom: 16,
              }}
            >
              <div style={{ fontWeight: 800, fontSize: 15 }}>{directIpConfirmModal.displayName}</div>
              <div style={{ fontSize: 12.5, color: 'var(--muted)', marginTop: 4 }}>
                地址：{directIpConfirmModal.host}:{directIpConfirmModal.wsPort} · 类型：{directIpConfirmModal.deviceType}
              </div>
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 10 }}>
              <button
                type="button"
                className="pill-btn"
                onClick={() => setDirectIpConfirmModal(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="pill-btn primary"
                data-testid="direct-ip-confirm-btn"
                onClick={() => {
                  const hit = directIpConfirmModal;
                  setDirectIpConfirmModal(null);
                  connectDirectIpWebSocket(hit);
                }}
              >
                确认连接
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 点击放大二维码弹窗 */}
      {qrZoomUrl && (
        <div className="modal-backdrop" onClick={() => setQrZoomUrl('')}>
          <div
            className="modal-card"
            data-testid="qr-zoom-modal"
            onClick={(e) => e.stopPropagation()}
            style={{ textAlign: 'center', width: 'min(400px, 92vw)' }}
          >
            <h3 style={{ margin: '0 0 12px' }}>放大扫码</h3>
            <img
              src={qrZoomUrl}
              alt="Zoomed Pairing QR"
              style={{
                width: 340,
                height: 340,
                maxWidth: '82vw',
                maxHeight: '82vw',
                borderRadius: 20,
                background: '#fff',
                padding: 12,
                boxShadow: '0 8px 28px rgba(30, 36, 56, 0.12)',
              }}
            />
            <p style={{ margin: '10px 0 14px', fontSize: 12.5, color: 'var(--muted)' }}>
              请使用手机相机或 Whoosh App 对准识别
            </p>
            <button type="button" className="pill-btn primary" onClick={() => setQrZoomUrl('')}>
              关闭
            </button>
          </div>
        </div>
      )}

      {/* 网页端手动设置公网 IP 弹窗 */}
      {showManualPublicIpModal && (
        <div className="modal-backdrop" onClick={() => setShowManualPublicIpModal(false)}>
          <div
            className="modal-card"
            data-testid="web-manual-public-ip-modal"
            onClick={(e) => e.stopPropagation()}
          >
            <h3 style={{ margin: '0 0 8px' }}>设置公网 IP（支持 IPv4 / IPv6）</h3>
            <p style={{ margin: '0 0 12px', fontSize: 13, color: 'var(--muted)', lineHeight: 1.5 }}>
              当自动 STUN 探测公网 IP 失败（或需写入指定的公网/DDNS 出口地址）时，可在此填写，设置后会自动同步加密写入当前二维码。
              {autoPublicIp && (
                <>
                  {' '}
                  当前自动探测到：<code>{autoPublicIp}</code>（{publicIpSource}）
                </>
              )}
              {publicIpAutoFailed && !autoPublicIp && ' 当前未自动探测到公网 IP。'}
            </p>
            <input
              className="desk-input"
              data-testid="web-manual-public-ip-input"
              value={manualPublicIpInput}
              onChange={(e) => setManualPublicIpInput(e.target.value)}
              placeholder="例如 203.0.113.10 或 2408:8207::1"
              style={{ marginBottom: 14 }}
            />
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8, flexWrap: 'wrap' }}>
              {manualPublicIp && (
                <button
                  type="button"
                  className="pill-btn danger"
                  onClick={() => saveWebManualPublicIp(true)}
                >
                  清除公网 IP
                </button>
              )}
              <button
                type="button"
                className="pill-btn"
                onClick={() => setShowManualPublicIpModal(false)}
              >
                取消
              </button>
              <button
                type="button"
                className="pill-btn primary"
                data-testid="web-save-manual-ip-btn"
                onClick={() => saveWebManualPublicIp(false)}
              >
                保存并更新二维码
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 网页端摄像头扫描应答码 / 配对码弹窗 */}
      {showWebQrScannerModal && (
        <div className="modal-backdrop" onClick={() => setShowWebQrScannerModal(false)}>
          <div
            className="modal-card"
            data-testid="web-qr-scanner-modal"
            onClick={(e) => e.stopPropagation()}
            style={{ textAlign: 'center', width: 'min(420px, 92vw)' }}
          >
            <h3 style={{ margin: '0 0 8px' }}>摄像头识别应答码 / 配对码</h3>
            <video
              ref={webScannerVideoRef}
              playsInline
              muted
              style={{
                width: '100%',
                borderRadius: 16,
                background: '#0f172a',
                maxHeight: 280,
                objectFit: 'cover',
                marginBottom: 10,
              }}
            />
            {webScannerError && (
              <p style={{ margin: '0 0 10px', fontSize: 12.5, color: '#dc2626', lineHeight: 1.5 }}>
                {webScannerError}
              </p>
            )}
            <button
              type="button"
              className="pill-btn"
              onClick={() => setShowWebQrScannerModal(false)}
            >
              关闭
            </button>
          </div>
        </div>
      )}

      {/* 公网部署直连局域网 IP 权限引导弹窗 */}
      {lanPermissionGuideModal && (
        <div className="modal-backdrop" onClick={() => setLanPermissionGuideModal(null)}>
          <div
            className="modal-card"
            data-testid="lan-permission-guide-modal"
            onClick={(e) => e.stopPropagation()}
          >
            <h3 style={{ margin: '0 0 8px' }}>
              {lanPermissionGuideModal.isHttpsPage
                ? '需要允许本网站连接局域网设备'
                : '公网 HTTP 页面受浏览器安全策略限制'}
            </h3>
            {lanPermissionGuideModal.isHttpsPage ? (
              <>
                <p style={{ margin: '0 0 12px', fontSize: 13, color: 'var(--muted)', lineHeight: 1.5 }}>
                  当前页面通过公网 HTTPS 打开，浏览器默认拦截对局域网设备（<code>http://{lanPermissionGuideModal.host}</code> / <code>ws://{lanPermissionGuideModal.host}</code>）的明文直连请求（已尝试端口 {lanPermissionGuideModal.ports.join(' / ')}）。只需对当前站点放行一次：
                </p>
                <div
                  style={{
                    background: 'var(--bg-soft)',
                    borderRadius: 16,
                    padding: '12px 14px',
                    fontSize: 12.5,
                    lineHeight: 1.65,
                    marginBottom: 14,
                  }}
                >
                  <div>1. 点击浏览器地址栏左侧的 <strong>锁形 / 设置图标</strong> → 进入 <strong>「网站设置」</strong></div>
                  <div>2. 将 <strong>「不安全内容 (Insecure content)」</strong> 设为 <strong>「允许 (Allow)」</strong>（若有 <strong>「本地网络访问」</strong> 也请允许）</div>
                  <div>3. 回到本页刷新一下，再确认目标设备已打开新版 Whoosh 后点击下方重试</div>
                </div>
              </>
            ) : (
              <>
                <p style={{ margin: '0 0 12px', fontSize: 13, color: 'var(--muted)', lineHeight: 1.5 }}>
                  现代浏览器禁止非加密的公网 <code>http://</code> 网页探测或连接用户的局域网私有 IP（<code>{lanPermissionGuideModal.host}</code>）。请改为以下任一方式：
                </p>
                <div
                  style={{
                    background: 'var(--bg-soft)',
                    borderRadius: 16,
                    padding: '12px 14px',
                    fontSize: 12.5,
                    lineHeight: 1.65,
                    marginBottom: 14,
                  }}
                >
                  <div>1. 推荐为该服务器域名启用 <strong>HTTPS</strong>，并在浏览器网站设置中允许「不安全内容」</div>
                  <div>
                    2. 或直接通过桌面端/手机端在同一局域网扫码配对，免配置跨网互通
                  </div>
                </div>
              </>
            )}
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 10 }}>
              <button
                type="button"
                className="pill-btn"
                onClick={() => setLanPermissionGuideModal(null)}
              >
                我知道了
              </button>
              <button
                type="button"
                className="pill-btn primary"
                data-testid="lan-permission-retry-btn"
                onClick={() => {
                  const g = lanPermissionGuideModal;
                  setLanPermissionGuideModal(null);
                  void probeAndPromptDirectIp(g.host, g.explicitPort, g.explicitSecure);
                }}
              >
                重试连接 {lanPermissionGuideModal.host}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 首次连接 4 位安全验证码核对弹窗 */}
      {rtcPinModal && (
        <div className="modal-backdrop">
          <div className="modal-card">
            <h3 style={{ margin: '0 0 6px' }}>首次连接安全核对</h3>
            <p style={{ margin: 0, fontSize: 13, color: 'var(--muted)' }}>
              请与对端「{rtcPinModal.peerName}」确认屏幕显示的 4 位验证码一致：
            </p>
            <div className="pin-tiles">
              {rtcPinModal.pinDigits.map((d, idx) => (
                <div key={idx} className="pin-tile">
                  {d}
                </div>
              ))}
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 10 }}>
              <button
                type="button"
                className="pill-btn danger"
                onClick={() => {
                  if (transportRef.current && isTransportOpen(transportRef.current)) {
                    sendTransport(
                      transportRef.current,
                      JSON.stringify({ type: 'rtc_pair_decision', accepted: false }),
                    );
                  }
                  setRtcPinModal(null);
                  cleanupPeer();
                }}
              >
                不一致 · 断开
              </button>
              <button
                type="button"
                className="pill-btn primary"
                disabled={rtcPinModal.localConfirmed}
                onClick={() => {
                  if (transportRef.current && isTransportOpen(transportRef.current)) {
                    sendTransport(
                      transportRef.current,
                      JSON.stringify({ type: 'rtc_pair_decision', accepted: true }),
                    );
                  }
                  if (rtcPinModal.remoteConfirmed) {
                    const savedPeer: Peer = {
                      peer_id: rtcPinModal.peerId,
                      display_name: rtcPinModal.peerName,
                      device_type: rtcPinModal.deviceType,
                      fingerprint: rtcPinModal.fingerprint,
                      network_hint: 'P2P · 已信任',
                      trust_level: 'trusted_permanent',
                      online: true,
                      rtc_connected: true,
                    };
                    const nextTrusted = { ...trustedWebPeers, [rtcPinModal.peerId]: savedPeer };
                    setTrustedWebPeers(nextTrusted);
                    localStorage.setItem(TRUSTED_WEB_STORAGE_KEY, JSON.stringify(nextTrusted));
                    setRtcPeerVerified(true);
                    setRtcPinModal(null);
                    showToast('安全核对完成，已永久信任', 'success');
                  } else {
                    setRtcPinModal((prev) => (prev ? { ...prev, localConfirmed: true } : null));
                  }
                }}
              >
                {rtcPinModal.localConfirmed ? '已确认，等待对端…' : '核对一致 · 确认'}
              </button>
            </div>
          </div>
        </div>
      )}
    </main>
  );
}

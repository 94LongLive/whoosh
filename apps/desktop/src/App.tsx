import { useEffect, useRef, useState } from 'react';
import QRCode from 'qrcode';
import { generateRoomKeyBase64Url, openSignalJson, sealSignalJson } from './crypto';

const API_BASE = 'http://127.0.0.1:8080/v1';
const WS_URL = 'ws://127.0.0.1:8080/v1/ws';
const KVM_WS_URL = 'ws://127.0.0.1:8080/v1/kvm/ws';
const CHUNK_SIZE = 256 * 1024;
const HIGH_WATERMARK = 4 * 1024 * 1024;
const LOW_WATERMARK = 1024 * 1024;

interface Peer {
  peer_id: string;
  display_name: string;
  device_type: string;
  fingerprint?: string;
  transport?: string;
  network_hint: string;
  trust_level: string;
  accent_hex: string;
  remark?: string;
  online?: boolean;
  error_message?: string;
}

type KvmPlacement = 'left' | 'right' | 'top' | 'bottom';

interface KvmScreenRect {
  id: string;
  label: string;
  role: string;
  x: number;
  y: number;
  width: number;
  height: number;
  edge_hint: string;
}

interface KvmPeerProbe {
  peer_id: string;
  display_name: string;
  remark: string;
  device_type: string;
  ip_addr: string;
  tcp_port: number;
  transport: string;
  kvm_service_enabled: boolean;
  kvm_udp_port: number;
  screen_width: number;
  screen_height: number;
  latency_ms: number | null;
  reachable: boolean;
  probed_at_ms: number;
  kvm_trusted?: boolean;
}

interface KvmSessionOffer {
  session_id: string;
  controller_peer_id: string;
  controller_name: string;
  controller_ip: string;
  controller_tcp_port: number;
  controller_udp_port: number;
  target_peer_id: string;
  target_name: string;
  placement: KvmPlacement;
  screens: KvmScreenRect[];
  clipboard_sync: boolean;
  edge_debounce_ms: number;
  created_at_ms: number;
}

interface KvmActiveSession {
  session_id: string;
  role: 'controller' | 'controlled';
  status: 'pending_outgoing' | 'active' | 'rejected' | 'stopped';
  peer_id: string;
  peer_name: string;
  peer_ip: string;
  peer_tcp_port: number;
  peer_udp_port: number;
  placement: KvmPlacement;
  screens: KvmScreenRect[];
  clipboard_sync: boolean;
  edge_debounce_ms: number;
  latency_ms: number | null;
  started_at_ms: number;
  last_error?: string | null;
}

function getPeerStateMeta(peer: Peer, isOnline: boolean) {
  if (!isOnline) {
    return {
      stateClass: 'peer-state-offline is-offline',
      badgeBg: '#e2e8f0',
      badgeColor: '#64748b',
      label: '中断 · 不在线',
    };
  }
  if (peer.error_message?.trim() || peer.trust_level === 'revoked') {
    const errText = peer.error_message?.trim() || '连接异常';
    return {
      stateClass: 'peer-state-error',
      badgeBg: '#fee2e2',
      badgeColor: '#b91c1c',
      label: `错误 · ${errText}`,
    };
  }
  if (peer.trust_level === 'trusted_permanent' || peer.trust_level === 'verified_session') {
    return {
      stateClass: 'peer-state-online',
      badgeBg: '#dcfce7',
      badgeColor: '#15803d',
      label: peer.transport === 'usb_direct' ? 'USB · 在线可通讯' : '在线可通讯',
    };
  }
  return {
    stateClass: 'peer-state-pending',
    badgeBg: '#dbeafe',
    badgeColor: '#1d4ed8',
    label: '可通讯 · 待信任',
  };
}

function getPeerImageSrc(deviceType: string, displayName?: string): string {
  if (deviceType === 'mobile') return '/assets/glass/dev_phone.png';
  const name = (displayName || '').toLowerCase();
  if (/studio|mac mini|imac|pc|desktop|台式|win/.test(name)) {
    return '/assets/glass/dev_pc.png';
  }
  return '/assets/glass/dev_laptop.png';
}

async function fetchJsonWithTimeout(url: string, init: RequestInit, timeoutMs: number) {
  const ctrl = new AbortController();
  const timer = window.setTimeout(() => ctrl.abort(), timeoutMs);
  try {
    const resp = await fetch(url, { ...init, signal: ctrl.signal });
    return await resp.json();
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError') {
      throw new Error('发送请求超时，请检查对端设备是否在线');
    }
    throw err;
  } finally {
    window.clearTimeout(timer);
  }
}

async function waitForDcDrain(dc: RTCDataChannel, timeoutMs = 15000): Promise<void> {
  if (dc.readyState !== 'open') {
    throw new Error('WebRTC 连接已断开');
  }
  await new Promise<void>((resolve, reject) => {
    const timer = window.setTimeout(() => {
      cleanup();
      reject(new Error('WebRTC 发送缓冲区超时，连接可能已中断'));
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
      reject(new Error('WebRTC 数据通道已中断'));
    };
    dc.addEventListener('bufferedamountlow', onLow);
    dc.addEventListener('close', onErr);
    dc.addEventListener('error', onErr);
  });
}

function getPeerDisplayTitle(peer: Peer): string {
  return peer.remark?.trim() ? peer.remark.trim() : peer.display_name;
}

interface ChatProfile {
  nickname: string;
  avatar: string;
  avatar_color: string;
}

interface ChatMember {
  peer_id: string;
  display_name: string;
  fingerprint: string;
  ip_addr?: string;
  tcp_port?: number;
}

interface ChatConversation {
  chat_id: string;
  chat_type: 'direct' | 'group';
  title: string;
  members: ChatMember[];
  group_key_b64?: string;
  unread_count: number;
  updated_at_ms: number;
}

interface ChatAttachment {
  file_name: string;
  file_size: number;
  mime_type?: string;
  saved_path?: string | null;
  preview_data_url?: string | null;
}

interface ChatMessage {
  msg_id: string;
  chat_id: string;
  sender_peer_id: string;
  sender_nickname: string;
  sender_avatar: string;
  sender_avatar_color: string;
  text: string;
  encrypted: boolean;
  burn_after_read: boolean;
  burn_seconds: number;
  revealed_at_ms?: number | null;
  burned: boolean;
  outgoing: boolean;
  sent_at_ms: number;
  attachment?: ChatAttachment | null;
  read_at_ms?: number | null;
  send_status?: 'sent' | 'failed';
}

interface IncomingClipboard {
  clip_id: string;
  sender_peer_id: string;
  sender_name: string;
  text: string;
  created_at_ms: number;
  source?: 'lan' | 'webrtc';
}

const AVATAR_PRESETS = [
  'avatar-01',
  'avatar-02',
  'avatar-03',
  'avatar-04',
  'avatar-05',
  'avatar-06',
  'avatar-07',
  'avatar-08',
];
const CHAT_PICK_EMOJIS = [
  '😀', '😂', '🥰', '😎', '🤩', '😭', '🙏', '👍',
  '🎉', '🔥', '❤️', '✨', '🚀', '🥳', '🤔', '👌',
];
const AVATAR_COLORS = ['#638CEB', '#EC6E9B', '#10B981', '#F59E0B', '#8B5CF6', '#EF4444', '#06B6D4', '#334155'];

function resolveAvatarSrc(avatar?: string): string {
  if (!avatar) return '/assets/avatars/avatar-01.png';
  if (avatar.startsWith('data:image/')) return avatar;
  if (/^avatar-0[1-8]$/.test(avatar)) return `/assets/avatars/${avatar}.png`;
  let hash = 0;
  for (let i = 0; i < avatar.length; i++) hash = (hash * 31 + avatar.charCodeAt(i)) | 0;
  const idx = (Math.abs(hash) % AVATAR_PRESETS.length) + 1;
  return `/assets/avatars/avatar-0${idx}.png`;
}

const SvgFolder = ({ size = 16 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
  </svg>
);
const SvgFile = ({ size = 16 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
    <polyline points="14 2 14 8 20 8" />
  </svg>
);
const SvgChat = ({ size = 16 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
  </svg>
);
const SvgGroup = ({ size = 16 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2" />
    <circle cx="9" cy="7" r="4" />
    <path d="M23 21v-2a4 4 0 0 0-3-3.87" />
    <path d="M16 3.13a4 4 0 0 1 0 7.75" />
  </svg>
);
const SvgClipboard = ({ size = 16 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2" />
    <rect x="8" y="2" width="8" height="4" rx="1" ry="1" />
  </svg>
);
const SvgLock = ({ size = 14 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
    <rect x="3" y="11" width="18" height="11" rx="2" ry="2" />
    <path d="M7 11V7a5 5 0 0 1 10 0v4" />
  </svg>
);
const SvgFlame = ({ size = 14 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
    <path d="M8.5 14.5A2.5 2.5 0 0 0 11 12c0-1.38-.5-2-1-3-1.072-2.143-.224-4.054 2-6 .5 2.5 2 4.9 4 6.5 2 1.6 3 3.5 3 5.5a7 7 0 1 1-14 0c0-1.153.433-2.294 1-3a2.5 2.5 0 0 0 2.5 2.5z" />
  </svg>
);
const SvgSmile = ({ size = 18 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <circle cx="12" cy="12" r="10" />
    <path d="M8 14s1.5 2 4 2 4-2 4-2" />
    <line x1="9" y1="9" x2="9.01" y2="9" />
    <line x1="15" y1="9" x2="15.01" y2="9" />
  </svg>
);
const SvgPaperclip = ({ size = 18 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <path d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48" />
  </svg>
);
const SvgSettings = ({ size = 15 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <circle cx="12" cy="12" r="3" />
    <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1z" />
  </svg>
);
const SvgBoltSend = ({ size = 15 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
    <path d="M13 2L4.5 13.5H12L11 22l8.5-11.5H12L13 2z" />
  </svg>
);
const SvgQrViewfinder = ({ size = 15 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
    <path d="M4 8V6a2 2 0 0 1 2-2h2" />
    <path d="M16 4h2a2 2 0 0 1 2 2v2" />
    <path d="M4 16v2a2 2 0 0 0 2 2h2" />
    <path d="M16 20h2a2 2 0 0 0 2-2v-2" />
    <rect x="8" y="8" width="3" height="3" rx="0.8" />
    <rect x="13" y="13" width="3" height="3" rx="0.8" />
  </svg>
);
const SvgDisplays = ({ size = 15 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
    <rect x="2" y="4" width="14" height="10" rx="2.5" />
    <path d="M7 18h4" />
    <rect x="15" y="10" width="7" height="10" rx="2" />
  </svg>
);
const SvgChatBubble = ({ size = 15 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
    <path d="M21 11.5a8.38 8.38 0 0 1-.9 3.8 8.5 8.5 0 0 1-7.6 4.7 8.38 8.38 0 0 1-3.8-.9L3 21l1.9-5.7a8.38 8.38 0 0 1-.9-3.8 8.5 8.5 0 0 1 4.7-7.6 8.38 8.38 0 0 1 3.8-.9h.5a8.48 8.48 0 0 1 8 8v.5z" />
  </svg>
);
const SvgGrid = ({ size = 13 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
    <rect x="3" y="3" width="7" height="7" rx="1.8" />
    <rect x="14" y="3" width="7" height="7" rx="1.8" />
    <rect x="3" y="14" width="7" height="7" rx="1.8" />
    <rect x="14" y="14" width="7" height="7" rx="1.8" />
  </svg>
);
const SvgList = ({ size = 13 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
    <line x1="8" y1="6" x2="21" y2="6" />
    <line x1="8" y1="12" x2="21" y2="12" />
    <line x1="8" y1="18" x2="21" y2="18" />
    <circle cx="4" cy="6" r="1" />
    <circle cx="4" cy="12" r="1" />
    <circle cx="4" cy="18" r="1" />
  </svg>
);
const SvgEdit = ({ size = 14 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <path d="M12 20h9" />
    <path d="M16.5 3.5a2.121 2.121 0 1 1 3 3L7 19l-4 1 1-4L16.5 3.5z" />
  </svg>
);
const SvgTrash = ({ size = 14 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
    <polyline points="3 6 5 6 21 6" />
    <path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6" />
    <path d="M10 11v6M14 11v6" />
  </svg>
);
const SvgAlertCircle = ({ size = 12 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.3" strokeLinecap="round" strokeLinejoin="round">
    <circle cx="12" cy="12" r="10" />
    <line x1="12" y1="8" x2="12" y2="12" />
    <line x1="12" y1="16" x2="12.01" y2="16" />
  </svg>
);
const SvgRetry = ({ size = 11 }: { size?: number }) => (
  <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.3" strokeLinecap="round" strokeLinejoin="round">
    <polyline points="23 4 23 10 17 10" />
    <path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10" />
  </svg>
);

interface TransferItem {
  transfer_id: string;
  peer_id?: string;
  peer_name: string;
  direction: string;
  file_name: string;
  file_size_bytes?: number;
  received_bytes?: number;
  speed_mbps?: number;
  speed_label: string;
  progress_pct: number;
  status: string;
  saved_path?: string;
  created_at_ms?: number;
}

interface HwLink {
  link_id: string;
  kind: string;
  peer_name: string;
  bandwidth_label: string;
  status_text: string;
}

interface PendingTofu {
  offer_id: string;
  sender_peer_id?: string;
  sender_name: string;
  pin_digits: string[];
  files_summary: string;
  total_bytes?: number;
  pair_only?: boolean;
  already_trusted?: boolean;
  files?: { file_name: string; size_bytes: number }[];
}

interface OutgoingPair {
  offer_id: string;
  peer_id: string;
  peer_name: string;
  pin_digits: string[];
  status: string;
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

interface ActiveReceiveState {
  id: string;
  source: 'lan' | 'webrtc';
  direction: 'send' | 'receive';
  peerName: string;
  fileSummary: string;
  progressPct: number;
  receivedBytes: number;
  totalBytes: number;
  speedMbps?: number;
  speedLabel: string;
  startedAtMs: number;
  completedAtMs?: number;
  status: 'waiting_accept' | 'receiving' | 'sending' | 'completed' | 'failed';
  savedPath?: string;
}

interface DropTargetDevice {
  key: string;
  kind: 'lan' | 'webrtc';
  peerId: string;
  displayName: string;
  subtitle: string;
  deviceType: string;
  trusted: boolean;
}

interface QrBundleMeta {
  endpointCount: number;
  hasLan: boolean;
  hasPublic: boolean;
  publicIpAutoFailed?: boolean;
  manualPublicIp?: string;
  publicSource?: string;
}

function isPeerTrusted(peer: Peer): boolean {
  return peer.trust_level === 'trusted_permanent' || peer.trust_level === 'verified_session';
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function formatDurationSec(totalSec: number): string {
  const s = Math.max(0, Math.floor(totalSec));
  if (s < 60) return `${s}秒`;
  const m = Math.floor(s / 60);
  const remS = s % 60;
  if (m < 60) return `${m}分${remS}秒`;
  const h = Math.floor(m / 60);
  const remM = m % 60;
  return `${h}小时${remM}分${remS}秒`;
}

function computeTransferTiming(params: {
  startedAtMs?: number;
  completedAtMs?: number;
  nowMs: number;
  transferredBytes: number;
  totalBytes: number;
  speedMbps?: number;
  status: string;
}): { elapsedLabel: string; etaLabel: string } {
  const start = params.startedAtMs && params.startedAtMs > 0 ? params.startedAtMs : params.nowMs;
  const end =
    params.status === 'completed' || params.status === 'failed'
      ? params.completedAtMs || params.nowMs
      : params.nowMs;
  const elapsedSec = Math.max(0, (end - start) / 1000);
  const elapsedLabel = `已耗时 ${formatDurationSec(elapsedSec)}`;
  if (params.status === 'waiting_accept') {
    return { elapsedLabel, etaLabel: '等待对方确认…' };
  }
  if (params.status === 'completed') {
    return { elapsedLabel, etaLabel: '已完成' };
  }
  if (params.status === 'failed') {
    return { elapsedLabel, etaLabel: '传输中断' };
  }
  const remaining = Math.max(0, params.totalBytes - params.transferredBytes);
  if (params.totalBytes > 0 && remaining === 0) {
    return { elapsedLabel, etaLabel: '校验落盘中…' };
  }
  let bps = (params.speedMbps || 0) * 1024 * 1024;
  if (bps <= 1024 && elapsedSec >= 0.4 && params.transferredBytes > 0) {
    bps = params.transferredBytes / elapsedSec;
  }
  if (bps <= 1024 || params.totalBytes <= 0) {
    return { elapsedLabel, etaLabel: '预计剩余 计算中…' };
  }
  const etaSec = remaining / bps;
  return { elapsedLabel, etaLabel: `预计剩余 ${formatDurationSec(etaSec)}` };
}

function stripIpBrackets(raw: string): string {
  const trimmed = raw.trim();
  if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
    return trimmed.slice(1, -1).trim();
  }
  return trimmed;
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

function isValidIpv4(ip: string): boolean {
  const parts = ip.split('.');
  if (parts.length !== 4) return false;
  return parts.every((p) => {
    if (!/^\d{1,3}$/.test(p)) return false;
    const n = Number(p);
    return n >= 0 && n <= 255;
  });
}

function isValidIpv4OrIpv6(raw: string): boolean {
  const s = stripIpBrackets(raw);
  if (!s) return false;
  if (isValidIpv4(s)) {
    return s !== '0.0.0.0';
  }
  if (!s.includes(':')) return false;
  if (s === '::' || s.includes(':::')) return false;
  const dblSplits = s.split('::');
  if (dblSplits.length > 2) return false;
  const validateGroup = (g: string, isLastInAll: boolean): number => {
    if (!g) return 0;
    const segs = g.split(':');
    let count = 0;
    for (let i = 0; i < segs.length; i++) {
      const seg = segs[i];
      if (!seg) return -1;
      if (isLastInAll && i === segs.length - 1 && seg.includes('.')) {
        if (!isValidIpv4(seg)) return -1;
        count += 2;
      } else {
        if (!/^[0-9a-fA-F]{1,4}$/.test(seg)) return -1;
        count += 1;
      }
    }
    return count;
  };
  if (dblSplits.length === 2) {
    const left = validateGroup(dblSplits[0], false);
    const right = validateGroup(dblSplits[1], true);
    if (left < 0 || right < 0) return false;
    return left + right < 8;
  }
  const total = validateGroup(s, true);
  return total === 8;
}

function uint8ToBase64(bytes: Uint8Array): string {
  let binary = '';
  const sliceSize = 0x8000;
  for (let i = 0; i < bytes.length; i += sliceSize) {
    const sub = bytes.subarray(i, Math.min(i + sliceSize, bytes.length));
    binary += String.fromCharCode(...sub);
  }
  return btoa(binary);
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

function encodeCompactSdp(desc: RTCSessionDescriptionInit): string {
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
      typ === 'h' && isIpv4 ? 0 : typ === 's' && isIpv4 ? 1 : typ === 'h' && isMdns ? 2 : typ === 'h' ? 3 : 4;
    cands.push({ addr, port, typ, rank });
  }
  cands.sort((a, b) => a.rank - b.rank);
  const picked = cands.slice(0, 2).map((c) => `${c.addr}~${c.port}~${c.typ}`);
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

function parsePairingLink(raw: string): { roomId: string; secretKey: string; wsUrl?: string } | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    const roomId = parsed.searchParams.get('r') || '';
    const keyMatch = parsed.hash.match(/key=([^&]+)/);
    const secretKey = keyMatch ? keyMatch[1] : '';
    if (!roomId || !secretKey) return null;
    let wsUrl: string | undefined;
    const proto = parsed.protocol.toLowerCase();
    if (proto === 'http:' || proto === 'https:' || proto === 'ws:' || proto === 'wss:') {
      const wsScheme = proto === 'https:' || proto === 'wss:' ? 'wss' : 'ws';
      wsUrl = `${wsScheme}://${parsed.host}/v1/ws`;
    }
    return { roomId, secretKey, wsUrl };
  } catch {
    const rMatch = trimmed.match(/[?&]r=([A-Za-z0-9_-]+)/);
    const kMatch = trimmed.match(/key=([^&\s]+)/);
    if (!rMatch || !kMatch) return null;
    return { roomId: rMatch[1], secretKey: kMatch[1] };
  }
}

export default function App() {
  const [tab, setTab] = useState<'home' | 'qr' | 'kvm' | 'chat' | 'settings' | 'staging' | 'receiving'>('home');
  const [peers, setPeers] = useState<Peer[]>([]);
  const peerViewModeSyncedRef = useRef(false);
  const [peerViewMode, setPeerViewMode] = useState<'grid' | 'list'>(() => {
    try {
      return localStorage.getItem('whoosh.desktop.peer_view_mode') === 'list' ? 'list' : 'grid';
    } catch {
      return 'grid';
    }
  });
  const togglePeerViewMode = (mode: 'grid' | 'list') => {
    peerViewModeSyncedRef.current = true;
    setPeerViewMode(mode);
    try {
      localStorage.setItem('whoosh.desktop.peer_view_mode', mode);
    } catch {
      // ignore
    }
    void fetch(`${API_BASE}/ipc/cmd_update_desktop_prefs`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ peer_view_mode: mode }),
    }).catch(() => {});
  };
  const [trustedPeers, setTrustedPeers] = useState<Peer[]>([]);
  const [history, setHistory] = useState<TransferItem[]>([]);
  const [hwLinks, setHwLinks] = useState<HwLink[]>([]);
  const [showUsbStatusModal, setShowUsbStatusModal] = useState(false);
  const [pendingTofu, setPendingTofu] = useState<PendingTofu | null>(null);
  const [outgoingPairModal, setOutgoingPairModal] = useState<OutgoingPair | null>(null);
  const [incomingPinModal, setIncomingPinModal] = useState<PendingTofu | null>(null);
  const [deviceName, setDeviceName] = useState('');
  const [saveDir, setSaveDir] = useState('');
  const [dndEnabled, setDndEnabled] = useState(false);
  const [encryptFileTransfer, setEncryptFileTransfer] = useState(true);
  const [lanDiscoverable, setLanDiscoverable] = useState(true);
  const [notifyOnIncomingFile, setNotifyOnIncomingFile] = useState(true);
  const [autoFocusOnIncomingFile, setAutoFocusOnIncomingFile] = useState(true);
  const [incomingClipboards, setIncomingClipboards] = useState<IncomingClipboard[]>([]);
  const [rtcClipboards, setRtcClipboards] = useState<IncomingClipboard[]>([]);
  const [historySelectMode, setHistorySelectMode] = useState(false);
  const [selectedHistoryIds, setSelectedHistoryIds] = useState<string[]>([]);
  const [swipedChatId, setSwipedChatId] = useState('');
  const [kvmServiceEnabled, setKvmServiceEnabled] = useState(false);
  const [kvmUdpPort, setKvmUdpPort] = useState(0);
  const [kvmLocalScreen, setKvmLocalScreen] = useState<{ width: number; height: number }>({
    width: 2560,
    height: 1440,
  });
  const [kvmAccessibilityGranted, setKvmAccessibilityGranted] = useState(true);
  const [kvmEngineState, setKvmEngineState] = useState<'idle' | 'running' | 'running_mouse_only' | 'remote_active' | 'permission_denied'>('idle');
  const [kvmEligiblePeers, setKvmEligiblePeers] = useState<KvmPeerProbe[]>([]);
  const [kvmProbing, setKvmProbing] = useState(false);
  const [kvmSelectedPeerId, setKvmSelectedPeerId] = useState('');
  const [kvmPlacement, setKvmPlacement] = useState<KvmPlacement>('right');
  const [kvmEdgeDebounceMs, setKvmEdgeDebounceMs] = useState(80);
  const [kvmClipboardSync, setKvmClipboardSync] = useState(true);
  const [kvmSession, setKvmSession] = useState<KvmActiveSession | null>(null);
  const [kvmPendingIncoming, setKvmPendingIncoming] = useState<KvmSessionOffer | null>(null);
  const [kvmTrustedPeers, setKvmTrustedPeers] = useState<string[]>([]);
  const [kvmTrustControllerChecked, setKvmTrustControllerChecked] = useState(false);
  const [kvmTxPackets, setKvmTxPackets] = useState(0);
  const [kvmRxPackets, setKvmRxPackets] = useState(0);
  const [kvmPointerLocked, setKvmPointerLocked] = useState(false);
  const kvmWsRef = useRef<WebSocket | null>(null);
  const kvmPadRef = useRef<HTMLDivElement | null>(null);
  const kvmLastMouseRef = useRef<{ x: number; y: number } | null>(null);
  const [usbActive, setUsbActive] = useState(false);
  const [qrUrl, setQrUrl] = useState('');
  const [qrZoomUrl, setQrZoomUrl] = useState('');
  const [offlineAnswerCode, setOfflineAnswerCode] = useState('');
  const [offlineAnswerQrUrl, setOfflineAnswerQrUrl] = useState('');
  const [pairingUrl, setPairingUrl] = useState('');
  const [activeRoomId, setActiveRoomId] = useState('');
  const [activeRoomKey, setActiveRoomKey] = useState('');
  const [qrBundleMeta, setQrBundleMeta] = useState<QrBundleMeta | null>(null);
  const [generatingQr, setGeneratingQr] = useState(false);
  const [showManualPublicIpModal, setShowManualPublicIpModal] = useState(false);
  const [manualPublicIpInput, setManualPublicIpInput] = useState('');
  const [savingManualPublicIp, setSavingManualPublicIp] = useState(false);
  const [externalUrl, setExternalUrl] = useState('');
  const [joiningExternal, setJoiningExternal] = useState(false);
  const [rtcState, setRtcState] = useState<'idle' | 'connecting' | 'connected'>('idle');
  const [rtcStatusLabel, setRtcStatusLabel] = useState('未连接 WebRTC');
  const [rtcPeer, setRtcPeer] = useState<{
    peer_id: string;
    display_name: string;
    device_type: string;
    fingerprint?: string;
  } | null>(null);
  const [rtcPeerVerified, setRtcPeerVerified] = useState(false);
  const [rtcPinModal, setRtcPinModal] = useState<{
    peerId: string;
    peerName: string;
    deviceType: string;
    fingerprint: string;
    pinDigits: string[];
    localConfirmed: boolean;
    remoteConfirmed: boolean;
  } | null>(null);
  const rtcPinModalRef = useRef(rtcPinModal);
  rtcPinModalRef.current = rtcPinModal;
  const trustedPeersRef = useRef<Peer[]>([]);
  trustedPeersRef.current = trustedPeers;
  const activeRoomIdRef = useRef('');
  activeRoomIdRef.current = activeRoomId;
  const [peerContextMenu, setPeerContextMenu] = useState<{
    peer: Peer;
    isOnline: boolean;
    x: number;
    y: number;
  } | null>(null);
  const [selfIdentity, setSelfIdentity] = useState<{ peer_id: string; fingerprint: string } | null>(null);
  const selfIdentityRef = useRef<{ peer_id: string; fingerprint: string } | null>(null);
  selfIdentityRef.current = selfIdentity;
  const deviceNameRef = useRef<string>('');
  deviceNameRef.current = deviceName;
  const [activeTransfers, setActiveTransfers] = useState<TransferItem[]>([]);
  const [fileDragOverlay, setFileDragOverlay] = useState<{
    active: boolean;
    mode: 'native' | 'dom';
    paths: string[];
    fileNames: string[];
    hoveredKey: string | null;
  }>({ active: false, mode: 'dom', paths: [], fileNames: [], hoveredKey: null });
  const [floatingToast, setFloatingToast] = useState<{
    message: string;
    kind: 'info' | 'success' | 'error';
  } | null>(null);
  const toastTimerRef = useRef<number | null>(null);
  const showToast = (message: string, kind: 'info' | 'success' | 'error' = 'info') => {
    if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
    if (!message) {
      setFloatingToast(null);
      return;
    }
    const inferredKind =
      kind !== 'info'
        ? kind
        : /失败|无法|错误|超时|拒收|不在线|断开|为空/.test(message)
          ? 'error'
          : /完成|已信任|已发送|已复制|已保存|已激活|已更新/.test(message)
            ? 'success'
            : 'info';
    setFloatingToast({ message, kind: inferredKind });
    toastTimerRef.current = window.setTimeout(() => setFloatingToast(null), 4000);
  };
  const setToast = (msg: string) => showToast(msg);
  const [targetPeer, setTargetPeer] = useState('');
  const [stagedFiles, setStagedFiles] = useState<StagedFile[]>([]);
  const [sendMode, setSendMode] = useState<'lan' | 'webrtc'>('lan');
  const [sendingBusy, setSendingBusy] = useState(false);
  const sendingBusyRef = useRef<boolean>(false);
  sendingBusyRef.current = sendingBusy;
  const abortTxRef = useRef<boolean>(false);
  const [sendProgressText, setSendProgressText] = useState('');
  const [pendingRtcOffer, setPendingRtcOffer] = useState<PendingRtcOffer | null>(null);
  const [activeReceive, setActiveReceive] = useState<ActiveReceiveState | null>(null);
  const activeReceiveRef = useRef<ActiveReceiveState | null>(null);
  activeReceiveRef.current = activeReceive;
  const lastRtcRxAtRef = useRef<number>(0);

  // Action bubble (+ FAB & trusted peer click)
  const [actionBubble, setActionBubble] = useState<{
    source: 'fab' | 'peer';
    peerId?: string;
    peerLabel?: string;
    x: number;
    y: number;
  } | null>(null);

  // Remark editing modal
  const [remarkModalPeer, setRemarkModalPeer] = useState<Peer | null>(null);
  const [remarkInput, setRemarkInput] = useState('');
  const [manualIpConfirmTarget, setManualIpConfirmTarget] = useState<{
    rawInput: string;
    peer_id: string;
    display_name: string;
    device_type: string;
    fingerprint: string;
    ip_addr: string;
    tcp_port: number;
    http_port: number;
    remark?: string;
    already_trusted?: boolean;
  } | null>(null);
  const [confirmingManualIp, setConfirmingManualIp] = useState(false);

  // Encrypted Chat state
  const [chatProfile, setChatProfile] = useState<ChatProfile>({
    nickname: 'Whoosh 桌面端',
    avatar: 'avatar-01',
    avatar_color: '#638CEB',
  });
  const [chatConversations, setChatConversations] = useState<ChatConversation[]>([]);
  const [chatMessages, setChatMessages] = useState<ChatMessage[]>([]);
  const [totalUnread, setTotalUnread] = useState(0);
  const [activeChatId, setActiveChatId] = useState('');
  const [chatInput, setChatInput] = useState('');
  const [showEmojiPicker, setShowEmojiPicker] = useState(false);
  const [burnMode, setBurnMode] = useState(false);
  const [burnSeconds, setBurnSeconds] = useState(10);
  const [showChatRoomMenu, setShowChatRoomMenu] = useState(false);
  const [nowTickMs, setNowTickMs] = useState(() => Date.now());
  const [showProfileModal, setShowProfileModal] = useState(false);
  const [profileNickInput, setProfileNickInput] = useState('');
  const [profileAvatarInput, setProfileAvatarInput] = useState('avatar-01');
  const [profileColorInput, setProfileColorInput] = useState('#638CEB');
  const [showNewDirectModal, setShowNewDirectModal] = useState(false);
  const [showNewGroupModal, setShowNewGroupModal] = useState(false);
  const [groupTitleInput, setGroupTitleInput] = useState('');
  const [groupMemberSelection, setGroupMemberSelection] = useState<string[]>([]);

  const stageFileRef = useRef<HTMLInputElement | null>(null);
  const stageFolderRef = useRef<HTMLInputElement | null>(null);
  const chatFileInputRef = useRef<HTMLInputElement | null>(null);
  const chatMessagesRef = useRef<HTMLDivElement | null>(null);
  const avatarUploadRef = useRef<HTMLInputElement | null>(null);
  const lastAlertSeqRef = useRef<number>(0);
  const swipeStartXRef = useRef<Record<string, number>>({});
  const encryptFileTransferRef = useRef<boolean>(true);
  encryptFileTransferRef.current = encryptFileTransfer;
  const wsRef = useRef<WebSocket | null>(null);
  const pcRef = useRef<RTCPeerConnection | null>(null);
  const dcRef = useRef<RTCDataChannel | null>(null);
  const isCreatorRef = useRef<boolean>(true);
  const qrManuallyClosedRef = useRef<boolean>(false);
  const pendingCandidatesRef = useRef<RTCIceCandidateInit[]>([]);
  const rtcAcceptWaitersRef = useRef<Map<string, (accepted: boolean) => void>>(new Map());
  const rxBatchRef = useRef<{
    offerId: string;
    peerName: string;
    totalBytes: number;
    receivedTotal: number;
    expectedFiles: number;
    completedFiles: number;
    startedAt: number;
  } | null>(null);
  const rxFileRef = useRef<{
    name: string;
    size: number;
    received: number;
    startedAt: number;
    chunks: Uint8Array[];
  } | null>(null);
  const loadSeqRef = useRef<number>(0);
  const appliedLoadSeqRef = useRef<number>(0);
  const lastLanActiveSeenAtRef = useRef<number>(0);

  const loadAll = async () => {
    const seq = ++loadSeqRef.current;
    try {
      const [pRes, hRes, hwRes, kvmRes, chatRes] = await Promise.all([
        fetch(`${API_BASE}/ipc/discovery.list_peers`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/cmd_get_transfer_history`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/hw.list_links`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/kvm.list`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/chat.state`).then((r) => r.json()).catch(() => ({ success: false })),
      ]);
      if (seq < appliedLoadSeqRef.current) return;
      appliedLoadSeqRef.current = seq;
      if (pRes.success) {
        if (pRes.data.self_identity?.peer_id) {
          setSelfIdentity({
            peer_id: String(pRes.data.self_identity.peer_id),
            fingerprint: String(pRes.data.self_identity.fingerprint || ''),
          });
        }
        const nextPeers: Peer[] = pRes.data.peers || [];
        setPeers(nextPeers);
        setTrustedPeers(pRes.data.trusted_peers || []);
        const tofu: PendingTofu | null =
          pRes.data.pending_tofu || (pRes.data.pending_offers && pRes.data.pending_offers[0]) || null;
        setPendingTofu(tofu);
        const outPairs: OutgoingPair[] = pRes.data.outgoing_pairs || [];
        setOutgoingPairModal((prev) => {
          if (!prev) return prev;
          const updated = outPairs.find((o) => o.offer_id === prev.offer_id);
          return updated ? updated : prev;
        });
        if (typeof pRes.data.encrypt_file_transfer === 'boolean') {
          setEncryptFileTransfer(pRes.data.encrypt_file_transfer);
        }
        if (typeof pRes.data.lan_discoverable === 'boolean') {
          setLanDiscoverable(pRes.data.lan_discoverable);
        }
        if (typeof pRes.data.notify_on_incoming_file === 'boolean') {
          setNotifyOnIncomingFile(pRes.data.notify_on_incoming_file);
        }
        if (typeof pRes.data.auto_focus_on_incoming_file === 'boolean') {
          setAutoFocusOnIncomingFile(pRes.data.auto_focus_on_incoming_file);
        }
        if (Array.isArray(pRes.data.incoming_clipboards)) {
          setIncomingClipboards(
            (pRes.data.incoming_clipboards as IncomingClipboard[]).map((c) => ({
              ...c,
              source: 'lan',
            })),
          );
        }
        if (
          !peerViewModeSyncedRef.current &&
          (pRes.data.peer_view_mode === 'grid' || pRes.data.peer_view_mode === 'list')
        ) {
          peerViewModeSyncedRef.current = true;
          setPeerViewMode(pRes.data.peer_view_mode);
          try {
            localStorage.setItem('whoosh.desktop.peer_view_mode', pRes.data.peer_view_mode);
          } catch {
            // ignore
          }
        }
        if (Array.isArray(pRes.data.system_alerts)) {
          for (const item of pRes.data.system_alerts as [number, string][]) {
            if (Array.isArray(item) && item.length >= 2 && item[0] > lastAlertSeqRef.current) {
              lastAlertSeqRef.current = item[0];
              showToast(item[1], 'error');
            }
          }
        }
      }
      if (chatRes?.success && chatRes.data) {
        if (chatRes.data.profile) setChatProfile(chatRes.data.profile as ChatProfile);
        if (Array.isArray(chatRes.data.conversations)) {
          const convs = chatRes.data.conversations as ChatConversation[];
          setChatConversations(convs);
          setActiveChatId((prev) => (prev && convs.some((c) => c.chat_id === prev) ? prev : convs[0]?.chat_id || ''));
        }
        if (Array.isArray(chatRes.data.messages)) {
          setChatMessages(chatRes.data.messages as ChatMessage[]);
        }
        setTotalUnread(Number(chatRes.data.total_unread || 0));
      }
      if (hRes.success) {
        const list: TransferItem[] = hRes.data.transfers || hRes.data.items || [];
        setHistory(list);
        const backendActive: TransferItem[] = Array.isArray(hRes.data.active_transfers)
          ? (hRes.data.active_transfers as TransferItem[])
          : hRes.data.active_receive
            ? [hRes.data.active_receive as TransferItem]
            : [];
        setActiveTransfers(backendActive);
        const focusedBackend: TransferItem | null =
          (hRes.data.active_receive as TransferItem | null) ||
          (hRes.data.active_send as TransferItem | null) ||
          backendActive[0] ||
          null;
        const findDoneRec = (id: string) =>
          list.find((t) => t.transfer_id === id || t.transfer_id.startsWith(`${id}_`));
        setActiveReceive((prev) => {
          if (focusedBackend) {
            lastLanActiveSeenAtRef.current = Date.now();
            if (
              prev &&
              prev.id === focusedBackend.transfer_id &&
              (prev.status === 'completed' || prev.status === 'failed')
            ) {
              return prev;
            }
            const alreadyDone = findDoneRec(focusedBackend.transfer_id);
            if (
              alreadyDone &&
              (alreadyDone.status === 'completed' ||
                alreadyDone.status === 'failed' ||
                alreadyDone.status === 'rejected')
            ) {
              const failed = alreadyDone.status === 'failed' || alreadyDone.status === 'rejected';
              return {
                id: focusedBackend.transfer_id,
                source: 'lan',
                direction: focusedBackend.direction === 'send' ? 'send' : 'receive',
                peerName: prev?.peerName || focusedBackend.peer_name,
                fileSummary: prev?.fileSummary || focusedBackend.file_name,
                progressPct: failed ? prev?.progressPct ?? alreadyDone.progress_pct : 100,
                receivedBytes: failed
                  ? alreadyDone.received_bytes ?? prev?.receivedBytes ?? 0
                  : prev?.totalBytes || alreadyDone.file_size_bytes || prev?.receivedBytes || 0,
                totalBytes: prev?.totalBytes || alreadyDone.file_size_bytes || 0,
                speedMbps: failed ? 0 : alreadyDone.speed_mbps ?? prev?.speedMbps,
                speedLabel: alreadyDone.speed_label || prev?.speedLabel || (failed ? '传输已中断' : ''),
                startedAtMs: prev?.startedAtMs || focusedBackend.created_at_ms || Date.now(),
                completedAtMs: prev?.completedAtMs || Date.now(),
                status: failed ? 'failed' : 'completed',
                savedPath: failed ? prev?.savedPath : alreadyDone.saved_path,
              };
            }
            const isSend = focusedBackend.direction === 'send';
            const sameId = prev && prev.id === focusedBackend.transfer_id;
            return {
              id: focusedBackend.transfer_id,
              source: 'lan',
              direction: isSend ? 'send' : 'receive',
              peerName: focusedBackend.peer_name,
              fileSummary: focusedBackend.file_name,
              progressPct: focusedBackend.progress_pct,
              receivedBytes: focusedBackend.received_bytes ?? (sameId ? prev.receivedBytes : 0),
              totalBytes: focusedBackend.file_size_bytes ?? (sameId ? prev.totalBytes : 0),
              speedMbps: focusedBackend.speed_mbps ?? (sameId ? prev.speedMbps : undefined),
              speedLabel: focusedBackend.speed_label,
              startedAtMs:
                (sameId && prev.startedAtMs) ||
                (focusedBackend.created_at_ms && focusedBackend.created_at_ms > 0
                  ? focusedBackend.created_at_ms
                  : Date.now()),
              status: isSend ? 'sending' : 'receiving',
              savedPath: sameId ? prev.savedPath : undefined,
            };
          }
          if (prev && prev.source === 'lan' && (prev.status === 'receiving' || prev.status === 'sending')) {
            const doneRec = findDoneRec(prev.id);
            if (doneRec) {
              const failed = doneRec.status === 'failed' || doneRec.status === 'rejected';
              return {
                ...prev,
                progressPct: failed
                  ? typeof doneRec.progress_pct === 'number'
                    ? doneRec.progress_pct
                    : prev.progressPct
                  : 100,
                receivedBytes: failed
                  ? doneRec.received_bytes ?? prev.receivedBytes
                  : prev.totalBytes || doneRec.file_size_bytes || prev.receivedBytes,
                speedMbps: failed ? 0 : doneRec.speed_mbps ?? prev.speedMbps,
                speedLabel: doneRec.speed_label || (failed ? '传输已中断' : prev.speedLabel),
                completedAtMs: prev.completedAtMs || Date.now(),
                status: failed ? 'failed' : 'completed',
                savedPath: failed ? prev.savedPath : doneRec.saved_path,
              };
            }
            const idleMs =
              Date.now() - (lastLanActiveSeenAtRef.current || prev.startedAtMs || Date.now());
            const ageMs = Date.now() - (prev.startedAtMs || Date.now());
            if (
              (prev.status === 'receiving' && idleMs > 8000 && ageMs > 8000) ||
              (prev.status === 'sending' && !sendingBusyRef.current && ageMs > 1500)
            ) {
              return {
                ...prev,
                speedMbps: 0,
                speedLabel: prev.direction === 'send' ? '发送已中断' : '连接已中断',
                completedAtMs: Date.now(),
                status: 'failed',
              };
            }
          }
          return prev;
        });
      }
      if (hwRes.success) {
        setHwLinks(hwRes.data.links || []);
        setUsbActive(Boolean(hwRes.data.usb_tunnel_active));
      }
      if (kvmRes.success && kvmRes.data) {
        const d = kvmRes.data;
        setKvmServiceEnabled(Boolean(d.service_enabled ?? d.layout?.master_enabled));
        setKvmUdpPort(Number(d.udp_port || 0));
        if (d.local_screen && typeof d.local_screen.width === 'number') {
          setKvmLocalScreen(d.local_screen);
        }
        if (typeof d.accessibility_granted === 'boolean') {
          setKvmAccessibilityGranted(d.accessibility_granted);
        }
        if (typeof d.controller_engine_state === 'string') {
          setKvmEngineState(d.controller_engine_state as 'idle' | 'running' | 'running_mouse_only' | 'remote_active' | 'permission_denied');
        }
        if (Array.isArray(d.eligible_peers)) {
          setKvmEligiblePeers(d.eligible_peers as KvmPeerProbe[]);
        }
        if (Array.isArray(d.trusted_peers)) {
          setKvmTrustedPeers(d.trusted_peers as string[]);
        }
        setKvmSession((d.session as KvmActiveSession) || null);
        const nextPending = (d.pending_incoming as KvmSessionOffer) || null;
        setKvmPendingIncoming((prev) => {
          if (prev?.session_id !== nextPending?.session_id) {
            setKvmTrustControllerChecked(false);
          }
          return nextPending;
        });
        if (typeof d.controller_engine_state === 'string') {
          setKvmEngineState(d.controller_engine_state as 'idle' | 'running' | 'running_mouse_only' | 'remote_active' | 'permission_denied');
        }
        setKvmTxPackets(Number(d.tx_packets || 0));
        setKvmRxPackets(Number(d.rx_packets || 0));
      }
    } catch {
      // Backend might still be starting up
    }
  };

  const failWebRtcTransfer = (reason: string) => {
    rxFileRef.current = null;
    rxBatchRef.current = null;
    lastRtcRxAtRef.current = 0;
    setPendingRtcOffer(null);
    setActiveReceive((prev) =>
      prev &&
      prev.source === 'webrtc' &&
      (prev.status === 'receiving' || prev.status === 'sending' || prev.status === 'waiting_accept')
        ? {
            ...prev,
            status: 'failed',
            speedMbps: 0,
            speedLabel: reason,
            completedAtMs: Date.now(),
          }
        : prev,
    );
  };

  const cleanupWebRtc = () => {
    dcRef.current?.close();
    dcRef.current = null;
    pcRef.current?.close();
    pcRef.current = null;
    pendingCandidatesRef.current = [];
    failWebRtcTransfer('WebRTC 连接已断开');
    setRtcPeer(null);
    setRtcPeerVerified(false);
    setRtcPinModal(null);
    setRtcState('idle');
    setRtcStatusLabel('未连接 WebRTC');
  };

  const stopQrListening = () => {
    qrManuallyClosedRef.current = true;
    if (wsRef.current) {
      wsRef.current.onopen = null;
      wsRef.current.onmessage = null;
      wsRef.current.onclose = null;
      wsRef.current.onerror = null;
      wsRef.current.close();
      wsRef.current = null;
    }
    cleanupWebRtc();
    setQrUrl('');
    setPairingUrl('');
    setQrBundleMeta(null);
    setGeneratingQr(false);
    setActiveRoomId('');
    setActiveRoomKey('');
  };

  useEffect(() => {
    if (stageFolderRef.current) {
      stageFolderRef.current.setAttribute('webkitdirectory', '');
      stageFolderRef.current.setAttribute('directory', '');
    }
  }, []);

  useEffect(() => {
    const id = window.setInterval(() => {
      setNowTickMs(Date.now());
      const cur = activeReceiveRef.current;
      if (cur && cur.source === 'webrtc' && cur.status === 'receiving') {
        const dcOpen = dcRef.current?.readyState === 'open';
        const staleMs = lastRtcRxAtRef.current > 0 ? performance.now() - lastRtcRxAtRef.current : 0;
        if (!dcOpen || staleMs > 12000) {
          failWebRtcTransfer(dcOpen ? '接收超时或网络已中断' : 'WebRTC 连接已断开');
          showToast('文件接收已中断', 'error');
        }
      }
    }, 1000);
    return () => window.clearInterval(id);
  }, []);

  useEffect(() => {
    void loadAll();
    const id = window.setInterval(() => void loadAll(), 2000);
    return () => {
      window.clearInterval(id);
      wsRef.current?.close();
      cleanupWebRtc();
    };
  }, []);

  // Fast polling while any LAN file send or reception is actively streaming
  useEffect(() => {
    const isLanBusy =
      activeTransfers.length > 0 ||
      (activeReceive?.source === 'lan' &&
        (activeReceive.status === 'receiving' ||
          activeReceive.status === 'sending' ||
          activeReceive.status === 'waiting_accept'));
    if (!isLanBusy) return;
    const fast = window.setInterval(() => void loadAll(), 220);
    return () => window.clearInterval(fast);
  }, [activeTransfers.length, activeReceive?.source, activeReceive?.status]);

  // Seeing an open conversation clears its unread badge without wiping unread counts of other rooms
  useEffect(() => {
    if (tab !== 'chat' || !activeChatId) return;
    const conv = chatConversations.find((c) => c.chat_id === activeChatId);
    if (!conv || conv.unread_count <= 0) return;
    void fetch(`${API_BASE}/ipc/chat.mark_read`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ chat_id: activeChatId }),
    }).then(() => loadAll());
  }, [tab, activeChatId, chatConversations]);

  // When viewing a specific conversation with unseen incoming messages, mark seen & send chat_seen_ack
  useEffect(() => {
    if (tab !== 'chat' || !activeChatId) return;
    const hasUnseen = chatMessages.some(
      (m) => m.chat_id === activeChatId && !m.outgoing && !m.read_at_ms,
    );
    if (!hasUnseen) return;
    void fetch(`${API_BASE}/ipc/chat.mark_read`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ chat_id: activeChatId }),
    }).then(() => loadAll());
  }, [tab, activeChatId, chatMessages]);

  // Auto-scroll chat feed to the newest message when entering room or receiving/sending messages
  useEffect(() => {
    if (tab !== 'chat' || !activeChatId) return;
    const el = chatMessagesRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    }
  }, [tab, activeChatId, chatMessages.length]);

  const openNativePath = async (filePath?: string | null) => {
    if (!filePath) {
      showToast('未找到该文件的本地保存路径', 'error');
      return;
    }
    try {
      const res = await fetch(`${API_BASE}/ipc/native.open_path`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ path: filePath }),
      }).then((r) => r.json());
      if (!res?.success) {
        showToast(res?.message || '无法打开文件，请确认文件未被删除或移动', 'error');
      }
    } catch {
      showToast('打开文件失败，请检查本地后台服务', 'error');
    }
  };

  const revealNativePath = async (filePath?: string | null) => {
    if (!filePath) {
      showToast('未找到该文件的本地保存路径', 'error');
      return;
    }
    try {
      const res = await fetch(`${API_BASE}/ipc/native.reveal_path`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ path: filePath }),
      }).then((r) => r.json());
      if (!res?.success) {
        showToast(res?.message || '无法定位文件目录', 'error');
      }
    } catch {
      showToast('定位目录失败，请检查本地后台服务', 'error');
    }
  };

  const deleteHistoryIds = async (ids: string[]) => {
    if (ids.length === 0) return;
    try {
      const res = await fetch(`${API_BASE}/ipc/history.delete`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ transfer_ids: ids, delete_local_files: false }),
      }).then((r) => r.json());
      if (res?.success) {
        setSelectedHistoryIds((prev) => prev.filter((id) => !ids.includes(id)));
        if (Array.isArray(res.data?.items)) {
          setHistory(res.data.items as TransferItem[]);
        } else {
          await loadAll();
        }
        showToast(`已删除 ${ids.length} 条传输记录`, 'success');
      } else {
        showToast(res?.message || '删除传输记录失败', 'error');
      }
    } catch {
      showToast('删除传输记录失败', 'error');
    }
  };

  // Native macOS menu bar & global keyboard shortcuts
  useEffect(() => {
    const handleAction = (action: string) => {
      switch (action) {
        case 'settings':
          setTab('settings');
          break;
        case 'pick-files':
          stageFileRef.current?.click();
          break;
        case 'refresh':
          void loadAll();
          break;
        case 'tab-home':
          setTab('home');
          break;
        case 'tab-qr':
          setTab('qr');
          if (rtcState === 'idle' && !pairingUrl && !qrManuallyClosedRef.current) {
            void generateQr();
          }
          break;
        case 'tab-kvm':
          setTab('kvm');
          break;
        case 'tab-chat':
          setTab('chat');
          break;
      }
    };

    const onNativeShortcut = (evt: Event) => {
      const detail = (evt as CustomEvent<string>).detail;
      if (detail) handleAction(detail);
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (actionBubble) {
          setActionBubble(null);
          return;
        }
        if (manualIpConfirmTarget) {
          setManualIpConfirmTarget(null);
          return;
        }
        if (remarkModalPeer) {
          setRemarkModalPeer(null);
          return;
        }
        if (incomingPinModal) {
          setIncomingPinModal(null);
          return;
        }
        if (outgoingPairModal) {
          setOutgoingPairModal(null);
          return;
        }
        if (pendingTofu) {
          setPendingTofu(null);
          return;
        }
        if (pendingRtcOffer) {
          setPendingRtcOffer(null);
          return;
        }
        if (peerContextMenu) {
          setPeerContextMenu(null);
          return;
        }
        if (fileDragOverlay.active) {
          setFileDragOverlay({ active: false, mode: 'dom', paths: [], fileNames: [], hoveredKey: null });
          return;
        }
        if (showManualPublicIpModal) {
          setShowManualPublicIpModal(false);
          return;
        }
        if (tab === 'settings' || tab === 'staging' || tab === 'receiving') {
          setTab('home');
        }
        return;
      }

      const mod = e.metaKey || e.ctrlKey;
      if (!mod || e.altKey) return;

      const key = e.key.toLowerCase();
      if (key === '1') {
        e.preventDefault();
        handleAction('tab-home');
      } else if (key === '2') {
        e.preventDefault();
        handleAction('tab-qr');
      } else if (key === '3') {
        e.preventDefault();
        handleAction('tab-kvm');
      } else if (key === '4') {
        e.preventDefault();
        handleAction('tab-chat');
      } else if (key === ',') {
        e.preventDefault();
        handleAction('settings');
      } else if (key === 'o') {
        e.preventDefault();
        handleAction('pick-files');
      } else if (key === 'k') {
        e.preventDefault();
        handleAction('tab-qr');
      } else if (key === 'r') {
        e.preventDefault();
        handleAction('refresh');
      }
    };

    window.addEventListener('whoosh-shortcut', onNativeShortcut);
    window.addEventListener('keydown', onKeyDown);
    return () => {
      window.removeEventListener('whoosh-shortcut', onNativeShortcut);
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [tab, rtcState, pairingUrl, incomingPinModal, outgoingPairModal, pendingTofu, pendingRtcOffer, peerContextMenu, fileDragOverlay.active, showManualPublicIpModal, manualIpConfirmTarget]);

  const placementTextMap: Record<KvmPlacement, string> = {
    left: '左侧',
    right: '右侧',
    top: '上方',
    bottom: '下方',
  };
  const oppositePlacementTextMap: Record<KvmPlacement, string> = {
    left: '右侧',
    right: '左侧',
    top: '下方',
    bottom: '上方',
  };

  const openAccessibilitySettings = async () => {
    try {
      await fetch(`${API_BASE}/ipc/kvm.open_accessibility`, { method: 'POST' });
      showToast('已打开系统「辅助功能」设置，请勾选 whoosh! 后重试', 'info');
    } catch {
      showToast('请手动前往「系统设置 → 隐私与安全性 → 辅助功能」勾选 whoosh!', 'info');
    }
  };

  const formatLatencyBadge = (peer: KvmPeerProbe) => {
    if (!peer.reachable || peer.latency_ms == null) {
      return { cls: 'offline', label: '测速不可达' };
    }
    if (peer.latency_ms <= 15) {
      return { cls: 'fast', label: `${peer.latency_ms} ms · 极速` };
    }
    if (peer.latency_ms <= 60) {
      return { cls: 'medium', label: `${peer.latency_ms} ms · 良好` };
    }
    return { cls: 'slow', label: `${peer.latency_ms} ms · 较高` };
  };

  const toggleKvmService = async (nextEnabled?: boolean) => {
    const target = typeof nextEnabled === 'boolean' ? nextEnabled : !kvmServiceEnabled;
    try {
      const res = await fetch(`${API_BASE}/ipc/kvm.service`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ enabled: target }),
      }).then((r) => r.json());
      if (res.success && res.data) {
        const d = res.data;
        setKvmServiceEnabled(Boolean(d.service_enabled));
        setKvmUdpPort(Number(d.udp_port || 0));
        if (Array.isArray(d.eligible_peers)) {
          setKvmEligiblePeers(d.eligible_peers as KvmPeerProbe[]);
        }
        if (Array.isArray(d.trusted_peers)) {
          setKvmTrustedPeers(d.trusted_peers as string[]);
        }
        setKvmSession((d.session as KvmActiveSession) || null);
        const nextPending = (d.pending_incoming as KvmSessionOffer) || null;
        setKvmPendingIncoming((prev) => {
          if (prev?.session_id !== nextPending?.session_id) {
            setKvmTrustControllerChecked(false);
          }
          return nextPending;
        });
        if (typeof d.controller_engine_state === 'string') {
          setKvmEngineState(d.controller_engine_state as 'idle' | 'running' | 'running_mouse_only' | 'remote_active' | 'permission_denied');
        }
        showToast(target ? '跨屏服务已开启，正在探测可跨屏设备' : '跨屏服务已关闭', target ? 'success' : 'info');
      } else {
        showToast(res.message || '切换跨屏服务失败', 'error');
      }
    } catch {
      showToast('切换跨屏服务失败，请检查本地服务连接', 'error');
    }
  };

  const probeKvmPeersNow = async () => {
    setKvmProbing(true);
    try {
      const res = await fetch(`${API_BASE}/ipc/kvm.probe_peers`, {
        method: 'POST',
      }).then((r) => r.json());
      if (res.success && Array.isArray(res.data?.eligible_peers)) {
        setKvmEligiblePeers(res.data.eligible_peers as KvmPeerProbe[]);
      }
    } catch {
      showToast('探测设备延迟失败', 'error');
    } finally {
      setKvmProbing(false);
    }
  };

  const buildKvmScreens = (placement: KvmPlacement, targetPeer: KvmPeerProbe): KvmScreenRect[] => {
    const lw = kvmLocalScreen.width || 2560;
    const lh = kvmLocalScreen.height || 1440;
    const rw = targetPeer.screen_width || 1920;
    const rh = targetPeer.screen_height || 1080;
    let rx = lw;
    let ry = 0;
    if (placement === 'left') {
      rx = -rw;
      ry = 0;
    } else if (placement === 'top') {
      rx = 0;
      ry = -rh;
    } else if (placement === 'bottom') {
      rx = 0;
      ry = lh;
    }
    return [
      {
        id: 'local',
        label: deviceName || '本机 (主控)',
        role: 'controller',
        x: 0,
        y: 0,
        width: lw,
        height: lh,
        edge_hint: placement,
      },
      {
        id: targetPeer.peer_id,
        label: targetPeer.remark?.trim() || targetPeer.display_name,
        role: 'controlled',
        x: rx,
        y: ry,
        width: rw,
        height: rh,
        edge_hint: placement,
      },
    ];
  };

  const startKvmArrangeRequest = async () => {
    const targetPeer = kvmEligiblePeers.find((p) => p.peer_id === kvmSelectedPeerId);
    if (!targetPeer) {
      showToast('请先选择一台可跨屏设备', 'error');
      return;
    }
    if (!targetPeer.kvm_service_enabled) {
      showToast('对方尚未开启跨屏服务，请先在对方设备开启服务', 'error');
      return;
    }
    const screens = buildKvmScreens(kvmPlacement, targetPeer);
    try {
      const res = await fetch(`${API_BASE}/ipc/kvm.session.request`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          target_peer_id: targetPeer.peer_id,
          placement: kvmPlacement,
          screens,
          clipboard_sync: kvmClipboardSync,
          edge_debounce_ms: kvmEdgeDebounceMs,
        }),
      }).then((r) => r.json());
      if (res.success && res.data?.session) {
        const sess = res.data.session as KvmActiveSession;
        setKvmSession(sess);
        if (sess.status === 'active') {
          showToast('对方已信任本机，跨屏已自动连接并启动', 'success');
        } else {
          showToast(`已向 ${targetPeer.remark?.trim() || targetPeer.display_name} 发送跨屏编排请求，等待确认`, 'info');
        }
      } else {
        showToast(res.message || '发起跨屏请求失败', 'error');
      }
    } catch {
      showToast('发起跨屏请求失败', 'error');
    }
  };

  const respondKvmIncoming = async (accepted: boolean) => {
    if (!kvmPendingIncoming) return;
    const offer = kvmPendingIncoming;
    const trustPeer = accepted && kvmTrustControllerChecked;
    try {
      const res = await fetch(`${API_BASE}/ipc/kvm.session.respond`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          session_id: offer.session_id,
          accepted,
          trust_peer: trustPeer,
          reason: accepted ? undefined : '对方拒绝了跨屏编排请求',
        }),
      }).then((r) => r.json());
      setKvmPendingIncoming(null);
      setKvmTrustControllerChecked(false);
      if (res.success) {
        if (Array.isArray(res.data?.trusted_peers)) {
          setKvmTrustedPeers(res.data.trusted_peers as string[]);
        }
        if (accepted && res.data?.session) {
          setKvmSession(res.data.session as KvmActiveSession);
          setKvmServiceEnabled(true);
          setTab('kvm');
          showToast(
            trustPeer
              ? `已接受并永久信任 ${offer.controller_name}，下次跨屏免确认`
              : `已接受来自 ${offer.controller_name} 的跨屏编排，跨屏已启动`,
            'success',
          );
        } else {
          showToast('已拒绝跨屏编排请求', 'info');
        }
        void loadAll();
      } else {
        showToast(res.message || '响应跨屏请求失败', 'error');
      }
    } catch {
      showToast('响应跨屏请求失败', 'error');
    }
  };

  const setKvmPeerTrusted = async (peerId: string, trusted: boolean) => {
    try {
      const res = await fetch(`${API_BASE}/ipc/kvm.trust.update`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ peer_id: peerId, trusted }),
      }).then((r) => r.json());
      if (res.success && Array.isArray(res.data?.trusted_peers)) {
        setKvmTrustedPeers(res.data.trusted_peers as string[]);
        showToast(trusted ? '已将该设备设为跨屏免确认信任设备' : '已取消该设备的跨屏免确认信任', 'info');
        void loadAll();
      }
    } catch {
      showToast('更新跨屏信任状态失败', 'error');
    }
  };

  const stopKvmSession = async (reason?: string) => {
    if (document.pointerLockElement) {
      document.exitPointerLock?.();
    }
    setKvmPointerLocked(false);
    try {
      await fetch(`${API_BASE}/ipc/kvm.session.stop`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ reason: reason || '用户主动断开跨屏' }),
      });
    } catch {
      // ignore
    }
    setKvmSession(null);
    await loadAll();
  };

  const sendKvmInputEvent = (payload: {
    kind: number;
    dx?: number;
    dy?: number;
    wheel?: number;
    keycode?: number;
    modifiers?: number;
  }) => {
    const ws = kvmWsRef.current;
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify(payload));
      setKvmTxPackets((c) => c + 1);
      return;
    }
    void fetch(`${API_BASE}/ipc/kvm.send_input`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    }).then(() => setKvmTxPackets((c) => c + 1));
  };

  const mapWebCodeToMacKeycode = (code: string): number | null => {
    const table: Record<string, number> = {
      KeyA: 0, KeyS: 1, KeyD: 2, KeyF: 3, KeyH: 4, KeyG: 5, KeyZ: 6, KeyX: 7,
      KeyC: 8, KeyV: 9, KeyB: 11, KeyQ: 12, KeyW: 13, KeyE: 14, KeyR: 15, KeyY: 16,
      KeyT: 17, Digit1: 18, Digit2: 19, Digit3: 20, Digit4: 21, Digit6: 22, Digit5: 23,
      Equal: 24, Digit9: 25, Digit7: 26, Minus: 27, Digit8: 28, Digit0: 29,
      BracketRight: 30, KeyO: 31, KeyU: 32, BracketLeft: 33, KeyI: 34, KeyP: 35,
      Enter: 36, KeyL: 37, KeyJ: 38, Quote: 39, KeyK: 40, Semicolon: 41,
      Backslash: 42, Comma: 43, Slash: 44, KeyN: 45, KeyM: 46, Period: 47,
      Tab: 48, Space: 49, Backquote: 50, Backspace: 51, Escape: 53,
      ShiftLeft: 56, ShiftRight: 60, ControlLeft: 59, ControlRight: 62,
      AltLeft: 58, AltRight: 61, MetaLeft: 55, MetaRight: 54,
      ArrowLeft: 123, ArrowRight: 124, ArrowDown: 125, ArrowUp: 126,
    };
    return code in table ? table[code] : null;
  };

  useEffect(() => {
    const onPointerLockChange = () => {
      const locked = document.pointerLockElement === kvmPadRef.current;
      setKvmPointerLocked(locked);
    };
    const onPanicKeyDown = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.altKey && e.shiftKey && e.key === 'Escape') {
        if (kvmSession) {
          e.preventDefault();
          void stopKvmSession('已触发紧急拉回光标快捷键');
          showToast('已触发紧急断开快捷键 (Ctrl+Alt+Shift+Esc)', 'info');
        }
      }
    };
    document.addEventListener('pointerlockchange', onPointerLockChange);
    window.addEventListener('keydown', onPanicKeyDown, true);
    return () => {
      document.removeEventListener('pointerlockchange', onPointerLockChange);
      window.removeEventListener('keydown', onPanicKeyDown, true);
    };
  }, [kvmSession]);

  useEffect(() => {
    if (kvmSession?.status === 'active' && kvmSession.role === 'controller') {
      const ws = new WebSocket(KVM_WS_URL);
      kvmWsRef.current = ws;
      return () => {
        ws.close();
        if (kvmWsRef.current === ws) {
          kvmWsRef.current = null;
        }
      };
    }
    if (kvmWsRef.current) {
      kvmWsRef.current.close();
      kvmWsRef.current = null;
    }
  }, [kvmSession?.session_id, kvmSession?.status, kvmSession?.role]);

  const setupDataChannel = (dc: RTCDataChannel) => {
    dcRef.current = dc;
    dc.binaryType = 'arraybuffer';
    dc.bufferedAmountLowThreshold = LOW_WATERMARK;
    dc.onopen = () => {
      setRtcState('connected');
      setRtcStatusLabel('WebRTC DataChannel 已就绪');
      setToast('WebRTC 端到端数据通道已打通');
      try {
        dc.send(
          JSON.stringify({
            type: 'peer_hello',
            peerId: selfIdentityRef.current?.peer_id || '',
            displayName: deviceNameRef.current || 'whoosh! Desktop',
            deviceType: 'desktop',
            fingerprint: selfIdentityRef.current?.fingerprint || '',
          }),
        );
      } catch {
        // ignore
      }
    };
    dc.onclose = () => {
      failWebRtcTransfer('WebRTC 连接已断开');
      setRtcPeer(null);
      setRtcPeerVerified(false);
      setRtcPinModal(null);
      setRtcState('idle');
      setRtcStatusLabel('WebRTC 连接已断开');
    };
    dc.onerror = () => {
      failWebRtcTransfer('WebRTC 连接异常中断');
    };
    let dcQueue = Promise.resolve();
    let remoteConfirmedEarly = false;
    const handleMessage = async (evt: MessageEvent) => {
      if (typeof evt.data === 'string') {
        const msg = JSON.parse(evt.data) as {
          type: string;
          peerId?: string;
          displayName?: string;
          deviceType?: string;
          fingerprint?: string;
          offerId?: string;
          accepted?: boolean;
          reason?: string;
          encrypted?: boolean;
          senderName?: string;
          clipId?: string;
          sentAtMs?: number;
          files?: { name: string; size: number }[];
          name?: string;
          size?: number;
          text?: string;
        };
        if (msg.type === 'peer_hello') {
          const pid = msg.peerId?.trim() || 'webrtc_peer';
          const pname = msg.displayName?.trim() || 'WebRTC 已连接设备';
          const dtype = msg.deviceType || 'desktop';
          const fp = msg.fingerprint?.trim() || '';
          setRtcPeer({
            peer_id: pid,
            display_name: pname,
            device_type: dtype,
            fingerprint: fp,
          });
          const alreadyTrusted = trustedPeersRef.current.some(
            (tp) => tp.peer_id === pid && tp.trust_level === 'trusted_permanent',
          );
          if (alreadyTrusted) {
            try {
              dc.send(JSON.stringify({ type: 'rtc_pair_decision', accepted: true }));
            } catch {
              // ignore
            }
            setRtcPeerVerified(true);
            setRtcPinModal(null);
          } else {
            setRtcPeerVerified(false);
            const pinDigits = deriveClientTofuPin(
              activeRoomIdRef.current || 'webrtc',
              selfIdentityRef.current?.fingerprint || '',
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
            showToast('对方拒绝了首次连接验证码核对，已断开连接', 'error');
            cleanupWebRtc();
            return;
          }
          remoteConfirmedEarly = true;
          const cur = rtcPinModalRef.current;
          if (cur) {
            if (cur.localConfirmed) {
              setRtcPeerVerified(true);
              setRtcPinModal(null);
              await fetch(`${API_BASE}/ipc/trust.save_trusted_peer`, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                  peer_id: cur.peerId,
                  display_name: cur.peerName,
                  device_type: cur.deviceType,
                  fingerprint: cur.fingerprint,
                  transport: 'webrtc',
                }),
              }).catch(() => {});
              showToast(`已完成与 ${cur.peerName} 的首次验证码确认并永久信任`, 'success');
              await loadAll();
            } else {
              setRtcPinModal((prev) => (prev ? { ...prev, remoteConfirmed: true } : null));
            }
          }
        } else if (msg.type === 'text' && msg.text) {
          setToast(`收到对端 WebRTC 文本：${msg.text}`);
        } else if (msg.type === 'clipboard_push' && msg.text) {
          const item: IncomingClipboard = {
            clip_id: msg.clipId || `rtc_clip_${Date.now()}`,
            sender_peer_id: 'webrtc',
            sender_name: msg.senderName || rtcPeer?.display_name || 'WebRTC 对端',
            text: msg.text,
            created_at_ms: msg.sentAtMs || Date.now(),
            source: 'webrtc',
          };
          setRtcClipboards((prev) => [item, ...prev.filter((c) => c.clip_id !== item.clip_id)]);
          void fetch('/desktop/incoming-alert', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              title: `收到来自 ${item.sender_name} 的剪切板`,
              body: item.text.slice(0, 60),
            }),
          }).catch(() => {});
        } else if (msg.type === 'file_offer' && msg.offerId && msg.files) {
          if (typeof msg.encrypted === 'boolean' && msg.encrypted !== encryptFileTransferRef.current) {
            dc.send(
              JSON.stringify({
                type: 'file_accept',
                offerId: msg.offerId,
                accepted: false,
                reason: 'encryption_mismatch',
              }),
            );
            showToast(
              msg.encrypted
                ? `已拦截来自 ${msg.senderName || '对端'} 的加密文件：本机未开启「文件发送加密」`
                : `已拦截来自 ${msg.senderName || '对端'} 的未加密文件：本机要求开启「文件发送加密」`,
              'error',
            );
            return;
          }
          const totalBytes = msg.files.reduce((sum, f) => sum + (f.size || 0), 0);
          setPendingRtcOffer({
            offerId: msg.offerId,
            senderName: msg.senderName || 'WebRTC Peer',
            files: msg.files,
            totalBytes,
          });
          const summary =
            msg.files.length === 1
              ? `${msg.files[0].name} (${formatBytes(msg.files[0].size || 0)})`
              : `${msg.files[0].name} 等 ${msg.files.length} 项文件`;
          void fetch('/desktop/incoming-alert', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              title: `收到来自 ${msg.senderName || 'WebRTC 对端'} 的文件`,
              body: summary,
            }),
          }).catch(() => {});
        } else if (msg.type === 'file_accept' && msg.offerId) {
          if (!msg.accepted && msg.reason === 'encryption_mismatch') {
            showToast('文件加密状态不一致：发送方与接收方需同时开启（或关闭）文件加密', 'error');
          }
          const resolver = rtcAcceptWaitersRef.current.get(msg.offerId);
          if (resolver) {
            rtcAcceptWaitersRef.current.delete(msg.offerId);
            resolver(Boolean(msg.accepted));
          }
        } else if (msg.type === 'file_cancel') {
          failWebRtcTransfer('发送端已取消传输');
          showToast('发送端已取消文件传输', 'error');
        } else if (msg.type === 'file_meta' && msg.name) {
          lastRtcRxAtRef.current = performance.now();
          rxFileRef.current = {
            name: msg.name,
            size: msg.size ?? 0,
            received: 0,
            startedAt: performance.now(),
            chunks: [],
          };
          if (!rxBatchRef.current) {
            rxBatchRef.current = {
              offerId: `rtc_${Date.now()}`,
              peerName: 'WebRTC Peer',
              totalBytes: msg.size ?? 0,
              receivedTotal: 0,
              expectedFiles: 1,
              completedFiles: 0,
              startedAt: performance.now(),
            };
          }
          setActiveReceive((prev) => ({
            id: prev?.id || rxBatchRef.current!.offerId,
            source: 'webrtc',
            direction: 'receive',
            peerName: prev?.peerName || 'WebRTC Peer',
            fileSummary: msg.name!,
            progressPct: prev?.progressPct ?? 0,
            receivedBytes: prev?.receivedBytes ?? 0,
            totalBytes: prev?.totalBytes || msg.size || 0,
            speedMbps: prev?.speedMbps,
            speedLabel: prev?.speedLabel || '0.0 MB/s',
            startedAtMs: prev?.startedAtMs || Date.now(),
            status: 'receiving',
          }));
        } else if (msg.type === 'file_eof' && rxFileRef.current) {
          const rx = rxFileRef.current;
          rxFileRef.current = null;
          const totalLen = rx.chunks.reduce((acc, c) => acc + c.byteLength, 0);
          const merged = new Uint8Array(totalLen);
          let offset = 0;
          for (const c of rx.chunks) {
            merged.set(c, offset);
            offset += c.byteLength;
          }
          const secs = Math.max((performance.now() - rx.startedAt) / 1000, 0.001);
          const speedMbps = totalLen / (1024 * 1024) / secs;
          const httpRes = await fetch(`${API_BASE}/ipc/webrtc.save_received`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              file_name: rx.name,
              peer_name: rxBatchRef.current?.peerName || 'WebRTC Peer',
              bytes_base64: uint8ToBase64(merged),
              speed_mbps: speedMbps,
            }),
          });
          const res = await httpRes.json().catch(async () => ({
            success: false,
            message: `HTTP ${httpRes.status}`,
            data: {},
          }));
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
          setActiveReceive((prev) =>
            prev
              ? {
                  ...prev,
                  progressPct: batchDone ? 100 : prev.progressPct,
                  receivedBytes: batchDone
                    ? Math.max(prev.receivedBytes, prev.totalBytes)
                    : prev.receivedBytes,
                  speedMbps,
                  speedLabel: `${speedMbps.toFixed(1)} MB/s`,
                  completedAtMs: batchDone ? Date.now() : prev.completedAtMs,
                  status: batchDone ? (res.success ? 'completed' : 'failed') : 'receiving',
                  savedPath: res.success ? res.data.saved_path : prev.savedPath,
                }
              : null,
          );
          if (res.success) {
            setToast(`已接收并保存 ${rx.name}`);
            await loadAll();
          } else {
            setToast(`保存接收文件失败：${res.message || '未知错误'}`);
          }
        }
      } else if (evt.data instanceof ArrayBuffer && rxFileRef.current) {
        lastRtcRxAtRef.current = performance.now();
        const chunk = new Uint8Array(evt.data);
        rxFileRef.current.received += chunk.byteLength;
        rxFileRef.current.chunks.push(chunk);
        if (rxBatchRef.current) {
          rxBatchRef.current.receivedTotal += chunk.byteLength;
          const b = rxBatchRef.current;
          const secs = Math.max((performance.now() - b.startedAt) / 1000, 0.001);
          const mbps = b.receivedTotal / (1024 * 1024) / secs;
          const pct = b.totalBytes > 0 ? Math.min(100, Math.round((b.receivedTotal * 100) / b.totalBytes)) : 100;
          setActiveReceive((prev) =>
            prev
              ? {
                  ...prev,
                  fileSummary: rxFileRef.current?.name || prev.fileSummary,
                  receivedBytes: b.receivedTotal,
                  totalBytes: b.totalBytes || prev.totalBytes,
                  progressPct: pct,
                  speedMbps: mbps,
                  speedLabel: `${mbps.toFixed(1)} MB/s`,
                  status: 'receiving',
                }
              : null,
          );
        }
      }
    };
    dc.onmessage = (evt) => {
      dcQueue = dcQueue.then(() => handleMessage(evt)).catch(() => {});
    };
  };

  const createPeerConnection = (activeRoomId: string, secretKey: string, isInitiator: boolean) => {
    cleanupWebRtc();
    setRtcState('connecting');
    setRtcStatusLabel('正在建立 WebRTC P2P 握手...');

    const pc = new RTCPeerConnection({
      iceServers: [{ urls: 'stun:stun.cloudflare.com:3478' }],
    });
    pcRef.current = pc;

    pc.onconnectionstatechange = () => {
      if (
        pc.connectionState === 'disconnected' ||
        pc.connectionState === 'failed' ||
        pc.connectionState === 'closed'
      ) {
        failWebRtcTransfer('WebRTC 连接已中断');
      }
    };

    pc.onicecandidate = async (ev) => {
      if (!ev.candidate || !wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) return;
      const sealed = await sealSignalJson(secretKey, { kind: 'candidate', candidate: ev.candidate });
      wsRef.current.send(
        JSON.stringify({ type: 'signal_relay', room_id: activeRoomId, payload: { sealed } }),
      );
    };

    pc.ondatachannel = (ev) => setupDataChannel(ev.channel);

    if (isInitiator) {
      const dc = pc.createDataChannel('whoosh-data');
      setupDataChannel(dc);
      void pc.createOffer().then(async (offer) => {
        await pc.setLocalDescription(offer);
        const sealed = await sealSignalJson(secretKey, { kind: 'sdp', sdp: offer });
        wsRef.current?.send(
          JSON.stringify({ type: 'signal_relay', room_id: activeRoomId, payload: { sealed } }),
        );
      });
    }
  };

  const refreshQrBundleForRoom = async (
    roomId: string,
    secretKey: string,
    customPublicIp?: string,
  ) => {
    setGeneratingQr(true);
    let finalLink = `whoosh://pair?r=${roomId}#key=${secretKey}`;
    let nextMeta: QrBundleMeta | null = null;
    try {
      const payload: Record<string, unknown> = {
        room_id: roomId,
        secret_key: secretKey,
        include_public: true,
      };
      if (typeof customPublicIp === 'string') {
        payload.custom_public_ip = customPublicIp;
      }
      const bundleRes = await fetch(`${API_BASE}/network/qr_bundle`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      }).then((r) => r.json());
      if (bundleRes?.success && bundleRes.data?.pairing_url) {
        finalLink = String(bundleRes.data.pairing_url);
        nextMeta = {
          endpointCount: Number(bundleRes.data.endpoint_count || 1),
          hasLan: Boolean(bundleRes.data.has_lan),
          hasPublic: Boolean(bundleRes.data.has_public),
          publicIpAutoFailed: Boolean(bundleRes.data.public_ip_auto_failed),
          manualPublicIp: bundleRes.data.manual_public_ip
            ? String(bundleRes.data.manual_public_ip)
            : undefined,
          publicSource: bundleRes.data.public_source
            ? String(bundleRes.data.public_source)
            : undefined,
        };
      }
    } catch {
      // fall back to encrypted zero-IP room token
    }
    if (qrManuallyClosedRef.current) {
      setGeneratingQr(false);
      return;
    }
    setQrBundleMeta(nextMeta);
    setPairingUrl(finalLink);
    const qr = await QRCode.toDataURL(finalLink, {
      width: 520,
      margin: 2,
      errorCorrectionLevel: 'L',
      color: { dark: '#000000', light: '#ffffff' },
    });
    setQrUrl(qr);
    setGeneratingQr(false);
    setRtcStatusLabel(`加密配对码已就绪（房间 ${roomId}），等待扫码接入`);
  };

  const saveManualPublicIp = async (clearOnly = false) => {
    const cleaned = clearOnly ? '' : stripIpBrackets(manualPublicIpInput);
    if (!clearOnly && !isValidIpv4OrIpv6(cleaned)) {
      showToast('请输入有效的 IPv4 或 IPv6 公网地址（例如 203.0.113.10 或 2408:8207::1）', 'error');
      return;
    }
    setSavingManualPublicIp(true);
    try {
      const res = await fetch(`${API_BASE}/network/public_ip`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ public_ip: cleaned }),
      }).then((r) => r.json());
      if (!res?.success) {
        showToast(res?.message || '保存公网 IP 失败', 'error');
        return;
      }
      setShowManualPublicIpModal(false);
      if (activeRoomId && activeRoomKey) {
        await refreshQrBundleForRoom(activeRoomId, activeRoomKey, cleaned);
      } else {
        await generateQr();
      }
      showToast(
        clearOnly ? '已清除手动公网 IP 并刷新二维码' : `已设置公网 IP (${cleaned}) 并更新二维码`,
        'success',
      );
    } catch {
      showToast('更新公网 IP 失败，请检查本地服务', 'error');
    } finally {
      setSavingManualPublicIp(false);
    }
  };

  const connectWebRtcRoom = (existingRoom?: string, existingKey?: string, overrideWsUrl?: string) => {
    wsRef.current?.close();
    cleanupWebRtc();

    const creator = !existingRoom;
    isCreatorRef.current = creator;
    const secretKey = existingKey || generateRoomKeyBase64Url();
    const targetWsUrl = overrideWsUrl || WS_URL;

    setRtcState('connecting');
    setRtcStatusLabel(creator ? '等待对端扫码接入...' : '正在加入加密信令房间...');

    const ws = new WebSocket(targetWsUrl);
    wsRef.current = ws;

    ws.onopen = () => {
      if (existingRoom) {
        ws.send(JSON.stringify({ type: 'join_room', room_id: existingRoom, peer_role: 'guest' }));
      } else {
        ws.send(JSON.stringify({ type: 'create_room' }));
      }
    };

    ws.onmessage = async (evt) => {
      const pkt = JSON.parse(evt.data as string) as {
        type: string;
        room_id?: string;
        payload?: { sealed?: string };
        message?: string;
      };
      if (pkt.type === 'room_created' && pkt.room_id) {
        setActiveRoomId(pkt.room_id);
        setActiveRoomKey(secretKey);
        await refreshQrBundleForRoom(pkt.room_id, secretKey);
      } else if (pkt.type === 'peer_joined' && pkt.room_id) {
        if (!pcRef.current) {
          createPeerConnection(pkt.room_id, secretKey, isCreatorRef.current);
        }
      } else if (pkt.type === 'signal_relay' && pkt.payload?.sealed && pcRef.current) {
        try {
          const inner = await openSignalJson<{
            kind: string;
            sdp?: RTCSessionDescriptionInit;
            candidate?: RTCIceCandidateInit;
          }>(secretKey, pkt.payload.sealed);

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
              const sealed = await sealSignalJson(secretKey, { kind: 'sdp', sdp: ans });
              ws.send(
                JSON.stringify({
                  type: 'signal_relay',
                  room_id: pkt.room_id,
                  payload: { sealed },
                }),
              );
            }
          } else if (inner.kind === 'candidate' && inner.candidate) {
            if (pcRef.current.remoteDescription) {
              await pcRef.current.addIceCandidate(new RTCIceCandidate(inner.candidate));
            } else {
              pendingCandidatesRef.current.push(inner.candidate);
            }
          }
        } catch {
          // ignore frames failing AES-GCM tag verification
        }
      } else if (pkt.type === 'error' && pkt.message) {
        setToast(pkt.message);
        setRtcState('idle');
        setRtcStatusLabel(pkt.message);
      }
    };

    ws.onerror = () => {
      setToast(`无法连接信令服务 ${targetWsUrl}`);
      setRtcState('idle');
      setRtcStatusLabel('信令连接失败');
    };
  };

  const generateQr = async () => {
    qrManuallyClosedRef.current = false;
    connectWebRtcRoom();
  };

  const isManualIpInput = (raw: string): boolean => {
    const t = raw.trim();
    if (!t || t.includes('?') || t.includes('#')) return false;
    const authority = t.replace(/^[a-zA-Z]+:\/\//, '').split('/')[0] || '';
    if (/^\d{1,3}(?:\.\d{1,3}){3}(?::\d{1,5})?$/.test(authority)) return true;
    if (/^\[[0-9a-fA-F:]+\](?::\d{1,5})?$/.test(authority)) return true;
    if (/^[0-9a-fA-F:]+$/.test(authority) && authority.includes(':')) return true;
    return false;
  };

  const finalizeDirectPeerConnection = async (dp: {
    peer_id: string;
    display_name: string;
    ip_addr: string;
    tcp_port: number;
    already_trusted?: boolean;
  }) => {
    setTargetPeer(dp.peer_id);
    setSendMode('lan');
    setTab('home');
    await loadAll();
    if (dp.already_trusted) {
      setToast(`已通过加密通道连接已信任设备 ${dp.display_name}`);
    } else {
      try {
        const pairRes = await fetch(`${API_BASE}/ipc/trust.request_pair`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ peer_id: dp.peer_id }),
        }).then((r) => r.json());
        if (pairRes?.success && pairRes.data?.pair) {
          setOutgoingPairModal(pairRes.data.pair as OutgoingPair);
        }
      } catch {
        // fallback toast below
      }
      setToast(`首次连接 ${dp.display_name}，请双方核对 4 位安全验证码并确认`);
    }
  };

  const confirmManualIpConnect = async () => {
    if (!manualIpConfirmTarget || confirmingManualIp) return;
    setConfirmingManualIp(true);
    try {
      const res = await fetch(`${API_BASE}/ipc/cmd_scan_or_join_room`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ url: manualIpConfirmTarget.rawInput, probe_only: false }),
      }).then((r) => r.json());
      if (res?.success && res.data?.direct_peer) {
        const dp = res.data.direct_peer;
        setManualIpConfirmTarget(null);
        setExternalUrl('');
        await finalizeDirectPeerConnection(dp);
      } else {
        showToast(res?.message || '手动 IP 连接失败，请确认对方设备在线', 'error');
      }
    } catch {
      showToast('手动 IP 连接失败，请确认本地服务正常运行', 'error');
    } finally {
      setConfirmingManualIp(false);
    }
  };

  const joinExternalUrl = async () => {
    if (joiningExternal) return;
    const trimmed = externalUrl.trim();
    if (!trimmed) {
      setToast('请先粘贴配对链接或输入设备 IP 地址');
      return;
    }
    setJoiningExternal(true);
    try {
      const offlineSdp = tryParseOfflineSdpCode(trimmed);
      if (offlineSdp) {
        if (offlineSdp.type === 'offer') {
          cleanupWebRtc();
          const pc = new RTCPeerConnection({
            iceServers: [{ urls: 'stun:stun.cloudflare.com:3478' }],
          });
          pcRef.current = pc;
          pc.ondatachannel = (ev) => setupDataChannel(ev.channel);
          await pc.setRemoteDescription(new RTCSessionDescription(offlineSdp));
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
          const answerCode = encodeCompactSdp(pc.localDescription || ans);
          setOfflineAnswerCode(answerCode);
          try {
            const aqr = await QRCode.toDataURL(answerCode, {
              width: 520,
              margin: 2,
              errorCorrectionLevel: 'L',
              color: { dark: '#000000', light: '#ffffff' },
            });
            setOfflineAnswerQrUrl(aqr);
          } catch {
            setOfflineAnswerQrUrl('');
          }
          try {
            await navigator.clipboard?.writeText(answerCode);
          } catch {
            // ignore clipboard failure
          }
          setExternalUrl('');
          showToast('已解析网页离线发起码并生成应答码（已自动复制），请发回网页端完成连接', 'success');
          return;
        }
        if (offlineSdp.type === 'answer' && pcRef.current) {
          await pcRef.current.setRemoteDescription(new RTCSessionDescription(offlineSdp));
          setExternalUrl('');
          showToast('已导入网页应答码，正在建立离线 P2P 直连…', 'info');
          return;
        }
        showToast('请先生成本机发起码后再导入应答码', 'error');
        return;
      }

      const parsedWebOrPair = parsePairingLink(trimmed);
      if (parsedWebOrPair?.wsUrl && !trimmed.includes('ep=')) {
        connectWebRtcRoom(
          parsedWebOrPair.roomId,
          parsedWebOrPair.secretKey,
          parsedWebOrPair.wsUrl,
        );
        setExternalUrl('');
        showToast('正在连接网页端信令房间…', 'info');
        return;
      }

      const manualIp = isManualIpInput(trimmed);
      let joinedDirect = false;
      try {
        const res = await fetch(`${API_BASE}/ipc/cmd_scan_or_join_room`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ url: trimmed, probe_only: manualIp }),
        }).then((r) => r.json());
        if (manualIp) {
          if (res?.success && res.data?.direct_peer) {
            setManualIpConfirmTarget({
              rawInput: trimmed,
              ...res.data.direct_peer,
            });
            return;
          }
          showToast(
            res?.message || '未能探测到该 IP 上的 Whoosh! 设备，请确认对方已打开 App 且在同一局域网',
            'error',
          );
          return;
        }
        if (res?.success && res.data?.web_ws_url) {
          connectWebRtcRoom(
            String(res.data.room_id || ''),
            String(res.data.secret_key || ''),
            String(res.data.web_ws_url),
          );
          setExternalUrl('');
          joinedDirect = true;
          showToast('已解密网页端多路径二维码并接入信令房间', 'success');
          return;
        }
        if (res?.success && res.data?.direct_peer) {
          await finalizeDirectPeerConnection(res.data.direct_peer);
          joinedDirect = true;
          return;
        }
        if (!res?.success && trimmed.includes('ep=')) {
          setToast(res?.message || '解密或测试候选地址失败，请确认双方在同一网络或公网可达');
          return;
        }
      } catch {
        if (manualIp) {
          showToast('探测 IP 地址失败，请确认本地服务正常运行', 'error');
          return;
        }
        if (trimmed.includes('ep=')) {
          setToast('接入加密配对链接失败，请确认本地服务正常运行');
          return;
        }
        // fall through to WebRTC room join
      }

      if (!joinedDirect) {
        const parsed = parsePairingLink(trimmed);
        if (!parsed) {
          setToast('输入格式无效：请粘贴加密配对链接、网页离线码或输入设备 IP');
          return;
        }
        connectWebRtcRoom(parsed.roomId, parsed.secretKey, parsed.wsUrl);
      }
    } finally {
      setJoiningExternal(false);
    }
  };

  const deletePeerById = async (peer: Peer) => {
    setPeerContextMenu(null);
    try {
      const res = await fetch(`${API_BASE}/ipc/trust.delete_peer`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ peer_id: peer.peer_id }),
      }).then((r) => r.json());
      if (res?.success) {
        if (targetPeer === peer.peer_id) {
          setTargetPeer('');
        }
        await loadAll();
        showToast(`已删除设备 ${getPeerDisplayTitle(peer)}`, 'success');
      } else {
        showToast(res?.message || '删除设备失败', 'error');
      }
    } catch {
      showToast('删除设备失败，请检查本地服务', 'error');
    }
  };

  const respondRtcPinConfirm = async (accepted: boolean) => {
    const cur = rtcPinModal;
    if (!cur) return;
    if (!accepted) {
      try {
        if (dcRef.current?.readyState === 'open') {
          dcRef.current.send(JSON.stringify({ type: 'rtc_pair_decision', accepted: false }));
        }
      } catch {
        // ignore
      }
      setRtcPinModal(null);
      setRtcPeerVerified(false);
      showToast('已拒绝并断开此次首次连接', 'info');
      cleanupWebRtc();
      return;
    }
    try {
      if (dcRef.current?.readyState === 'open') {
        dcRef.current.send(JSON.stringify({ type: 'rtc_pair_decision', accepted: true }));
      }
    } catch {
      // ignore
    }
    if (cur.remoteConfirmed) {
      setRtcPeerVerified(true);
      setRtcPinModal(null);
      await fetch(`${API_BASE}/ipc/trust.save_trusted_peer`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          peer_id: cur.peerId,
          display_name: cur.peerName,
          device_type: cur.deviceType,
          fingerprint: cur.fingerprint,
          transport: 'webrtc',
        }),
      }).catch(() => {});
      showToast(`已完成与 ${cur.peerName} 的首次验证码确认并永久信任`, 'success');
      await loadAll();
    } else {
      setRtcPinModal((prev) => (prev ? { ...prev, localConfirmed: true } : null));
    }
  };

  const openDirectChatForPeer = async (peerId?: string) => {
    const resolvedId = peerId || targetPeer || peers.find(isPeerTrusted)?.peer_id || peers[0]?.peer_id;
    if (!resolvedId) {
      setTab('chat');
      setShowNewDirectModal(true);
      return;
    }
    const res = await fetch(`${API_BASE}/ipc/chat.create_direct`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ peer_id: resolvedId }),
    }).then((r) => r.json());
    if (res?.success && res.data?.conversation) {
      const conv = res.data.conversation as ChatConversation;
      setActiveChatId(conv.chat_id);
      setTab('chat');
      await loadAll();
    } else {
      setTab('chat');
      setToast(res?.message || '请先选择要开启聊天的在线或已信任设备');
    }
  };

  const sendClipboardToTarget = async (peerId?: string) => {
    const resolvedId = peerId || targetPeer || peers.find(isPeerTrusted)?.peer_id || peers[0]?.peer_id;
    const peerObj = peers.find((p) => p.peer_id === resolvedId);
    const useWebRtc =
      !resolvedId && rtcState === 'connected' && dcRef.current?.readyState === 'open';
    if (!useWebRtc && (!resolvedId || !peerObj || peerObj.online === false)) {
      showToast('目标设备当前不在线，请确认设备在线后再发送', 'error');
      return;
    }

    let clipFiles: string[] = [];
    let clipText = '';
    try {
      const r = await fetch('/desktop/read-clipboard').then((x) => x.json());
      if (Array.isArray(r?.files)) {
        clipFiles = r.files.filter((p: unknown): p is string => typeof p === 'string' && p.length > 0);
      }
      if (typeof r?.text === 'string') clipText = r.text;
    } catch {
      // ignore
    }

    if (clipFiles.length > 0) {
      try {
        if (useWebRtc) {
          await sendNativePathsViaWebRtc(clipFiles, rtcPeer?.display_name);
          return;
        }
        setSendingBusy(true);
        setSendProgressText(`检测到剪贴板文件，正在直传 ${clipFiles.length} 项文件…`);
        setTab('receiving');
        const res = await fetchJsonWithTimeout(
          `${API_BASE}/ipc/transfer.send_paths`,
          {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ target_peer_id: resolvedId, paths: clipFiles }),
          },
          35000,
        );
        if (res?.success && res.data?.accepted !== false) {
          showToast(`检测到剪贴板文件，已直传 ${clipFiles.length} 项文件至 ${getPeerDisplayTitle(peerObj!)}`, 'success');
        } else {
          showToast(res?.message || '发送剪贴板文件失败或对端拒收', 'error');
        }
        await loadAll();
      } catch (err) {
        showToast(`发送剪贴板文件失败：${err instanceof Error ? err.message : String(err)}`, 'error');
      } finally {
        setSendingBusy(false);
        setSendProgressText('');
      }
      return;
    }

    if (!clipText) {
      try {
        clipText = await navigator.clipboard.readText();
      } catch {
        // ignore
      }
    }
    if (!clipText.trim()) {
      setToast('系统剪切板当前为空，请先复制内容');
      return;
    }
    try {
      if (useWebRtc && dcRef.current?.readyState === 'open') {
        dcRef.current.send(
          JSON.stringify({
            type: 'clipboard_push',
            clipId: `rtc_clip_${Date.now()}`,
            senderName: deviceName || 'whoosh! Desktop',
            text: clipText,
            sentAtMs: Date.now(),
          }),
        );
        showToast(`已通过 WebRTC 投送剪切板文本 (${clipText.length} 字符)`, 'success');
        return;
      }
      const res = await fetchJsonWithTimeout(
        `${API_BASE}/ipc/mobile/clipboard.send_current`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ target_peer: resolvedId, text: clipText }),
        },
        8000,
      );
      if (res?.success && res.data?.sent !== false) {
        setToast(`已将系统剪切板投送至对端 (${clipText.length} 字符)`);
      } else {
        showToast(res?.message || '发送剪切板失败，请确认设备在线', 'error');
      }
    } catch (err) {
      showToast(`发送剪切板失败：${err instanceof Error ? err.message : String(err)}`, 'error');
    }
  };

  const dismissDesktopClipboard = async (clip: IncomingClipboard) => {
    if (clip.source === 'webrtc') {
      setRtcClipboards((prev) => prev.filter((c) => c.clip_id !== clip.clip_id));
      return;
    }
    setIncomingClipboards((prev) => prev.filter((c) => c.clip_id !== clip.clip_id));
    await fetch(`${API_BASE}/ipc/clipboard.dismiss`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ clip_id: clip.clip_id }),
    }).catch(() => {});
  };

  const copyDesktopClipboard = async (clip: IncomingClipboard) => {
    try {
      await fetch('/desktop/write-clipboard', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text: clip.text }),
      });
    } catch {
      // ignore
    }
    try {
      await navigator.clipboard.writeText(clip.text);
    } catch {
      // ignore
    }
    await dismissDesktopClipboard(clip);
    showToast('已复制到系统剪切板', 'success');
  };

  const retryDesktopChatMessage = async (m: ChatMessage) => {
    try {
      await fetchJsonWithTimeout(
        `${API_BASE}/ipc/chat.delete_message`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ msg_id: m.msg_id }),
        },
        6000,
      );
      const res = await fetchJsonWithTimeout(
        `${API_BASE}/ipc/chat.send`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            chat_id: m.chat_id,
            text: m.text,
            burn_after_read: m.burn_after_read,
            burn_seconds: m.burn_seconds || 30,
          }),
        },
        12000,
      );
      if (!res?.success) {
        showToast(res?.message || '重发失败，请检查对端设备连接状态', 'error');
      }
      await loadAll();
    } catch (err) {
      showToast(`重发失败：${err instanceof Error ? err.message : String(err)}`, 'error');
      await loadAll();
    }
  };

  const handleActionBubbleSelect = (kind: 'folder' | 'file' | 'text' | 'clipboard') => {
    const chosenPeerId = actionBubble?.peerId || targetPeer;
    setActionBubble(null);
    if (chosenPeerId) {
      setTargetPeer(chosenPeerId);
      setSendMode('lan');
    } else if (rtcState === 'connected' && !peers.some(isPeerTrusted)) {
      setSendMode('webrtc');
    }
    if (kind === 'folder') {
      stageFolderRef.current?.click();
    } else if (kind === 'file') {
      stageFileRef.current?.click();
    } else if (kind === 'text') {
      void openDirectChatForPeer(chosenPeerId);
    } else if (kind === 'clipboard') {
      void sendClipboardToTarget(chosenPeerId);
    }
  };

  // Requirement 1: Unverified peer tap MUST open 4-digit PIN verification modal; trusted peer opens 4-option action bubble
  const handlePeerCardClick = async (peer: Peer, rect?: DOMRect) => {
    if (!isPeerTrusted(peer)) {
      if (pendingTofu && (pendingTofu.sender_peer_id === peer.peer_id || pendingTofu.sender_name === peer.display_name)) {
        setIncomingPinModal(pendingTofu);
        return;
      }
      const res = await fetch(`${API_BASE}/ipc/trust.request_pair`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ peer_id: peer.peer_id }),
      }).then((r) => r.json());
      if (res.success && res.data.pair) {
        setOutgoingPairModal(res.data.pair as OutgoingPair);
      } else {
        setToast(res.message || '无法发起核对码验证');
      }
      return;
    }
    setTargetPeer(peer.peer_id);
    setSendMode('lan');
    const x = rect ? Math.min(Math.max(16, rect.left + rect.width / 2 - 159), window.innerWidth - 334) : window.innerWidth / 2 - 159;
    const y = rect ? Math.min(rect.bottom + 8, window.innerHeight - 175) : window.innerHeight / 2 - 80;
    setActionBubble({
      source: 'peer',
      peerId: peer.peer_id,
      peerLabel: getPeerDisplayTitle(peer),
      x,
      y,
    });
  };

  // Requirement 2: Always stage picked files into the staging list view before sending
  const stagePickedFiles = (files: FileList | null, preferredMode?: 'lan' | 'webrtc') => {
    if (!files || files.length === 0) return;
    if (preferredMode) {
      setSendMode(preferredMode);
    } else if (rtcState === 'connected' && peers.filter(isPeerTrusted).length === 0) {
      setSendMode('webrtc');
    }
    const additions: StagedFile[] = Array.from(files).map((file, idx) => ({
      id: `${Date.now()}_${idx}_${file.name}`,
      file,
    }));
    setStagedFiles((prev) => [...prev, ...additions]);
    setTab('staging');
  };

  const onlineDropTargets: DropTargetDevice[] = [
    ...peers.map((p) => ({
      key: `lan:${p.peer_id}`,
      kind: 'lan' as const,
      peerId: p.peer_id,
      displayName: getPeerDisplayTitle(p),
      subtitle: getPeerStateMeta(p, true).label,
      deviceType: p.device_type,
      trusted: isPeerTrusted(p),
    })),
    ...(rtcState === 'connected' && (!rtcPeer || !peers.some((p) => p.peer_id === rtcPeer.peer_id))
      ? [
          {
            key: `webrtc:${rtcPeer?.peer_id || 'active'}`,
            kind: 'webrtc' as const,
            peerId: rtcPeer?.peer_id || 'webrtc_active',
            displayName: rtcPeer?.display_name || 'WebRTC 已连接设备',
            subtitle: rtcPeerVerified ? 'WebRTC · 在线直连' : 'WebRTC · 待核对验证码',
            deviceType: rtcPeer?.device_type || 'desktop',
            trusted: rtcPeerVerified,
          },
        ]
      : []),
  ];

  const streamFilesOverLan = async (
    peerId: string,
    peerDisplayName: string,
    files: File[],
    chatAttachment: boolean,
  ): Promise<{ accepted: boolean; transfers: { status?: string }[]; rejectedReason?: string }> => {
    abortTxRef.current = false;
    const totalAllBytes = files.reduce((sum, f) => sum + f.size, 0);
    const fileSummary =
      files.length === 1 ? files[0].name : `${files[0].name} 等 ${files.length} 项文件`;
    const startedAtMs = Date.now();
    const tempId = `tx_pending_${startedAtMs}`;

    setActiveReceive({
      id: tempId,
      source: 'lan',
      direction: 'send',
      peerName: peerDisplayName,
      fileSummary,
      progressPct: 0,
      receivedBytes: 0,
      totalBytes: totalAllBytes,
      speedMbps: 0,
      speedLabel: '等待对方确认…',
      startedAtMs,
      status: 'waiting_accept',
    });
    if (!chatAttachment) {
      setTab('receiving');
    }

    const startRes = await fetchJsonWithTimeout(
      `${API_BASE}/ipc/transfer.stream.start`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          target_peer_id: peerId,
          chat_attachment: chatAttachment,
          files: files.map((f) => ({
            file_name: f.name,
            size_bytes: f.size,
          })),
        }),
      },
      35000,
    );

    if (!startRes.success) {
      setActiveReceive((prev) =>
        prev?.id === tempId ? { ...prev, status: 'failed', completedAtMs: Date.now() } : prev,
      );
      return {
        accepted: false,
        transfers: [],
        rejectedReason: startRes.message || '发起传输失败',
      };
    }
    if (!startRes.data?.accepted) {
      const txList = Array.isArray(startRes.data?.transfers)
        ? (startRes.data.transfers as { status?: string }[])
        : [];
      setActiveReceive((prev) =>
        prev?.id === tempId ? { ...prev, status: 'failed', completedAtMs: Date.now() } : prev,
      );
      return { accepted: false, transfers: txList };
    }

    const offerId = String(startRes.data.offer_id || '');
    if (abortTxRef.current) {
      await fetch(`${API_BASE}/ipc/transfer.stream.abort`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ offer_id: offerId }),
      }).catch(() => {});
      throw new Error('已取消发送');
    }
    const resumeMap = new Map<number, number>();
    if (Array.isArray(startRes.data?.resume_offsets)) {
      for (const pair of startRes.data.resume_offsets as [number, number][]) {
        if (Array.isArray(pair) && pair.length >= 2) {
          resumeMap.set(Number(pair[0]), Number(pair[1]));
        }
      }
    }

    const streamStartedAt = Date.now();
    setActiveReceive({
      id: offerId,
      source: 'lan',
      direction: 'send',
      peerName: peerDisplayName,
      fileSummary,
      progressPct: 0,
      receivedBytes: 0,
      totalBytes: totalAllBytes,
      speedMbps: 0,
      speedLabel: '0.0 MB/s',
      startedAtMs: streamStartedAt,
      status: 'sending',
    });

    const SLICE_SIZE = 4 * 1024 * 1024;
    let sentSoFar = 0;

    try {
      for (let idx = 0; idx < files.length; idx++) {
        const file = files[idx];
        const itemId = idx + 1;
        let offset = Math.min(resumeMap.get(itemId) || 0, file.size);
        sentSoFar += offset;

        if (file.size === 0 && offset === 0) {
          const emptyRes = await fetchJsonWithTimeout(
            `${API_BASE}/ipc/transfer.stream.chunk`,
            {
              method: 'POST',
              headers: {
                'x-offer-id': offerId,
                'x-item-id': String(itemId),
              },
              body: new ArrayBuffer(0),
            },
            15000,
          );
          if (!emptyRes.success) {
            throw new Error(emptyRes.message || '发送分片失败');
          }
          continue;
        }

        while (offset < file.size) {
          if (abortTxRef.current) {
            throw new Error('已取消发送');
          }
          const end = Math.min(offset + SLICE_SIZE, file.size);
          const ab = await file.slice(offset, end).arrayBuffer();
          const chunkRes = await fetchJsonWithTimeout(
            `${API_BASE}/ipc/transfer.stream.chunk`,
            {
              method: 'POST',
              headers: {
                'x-offer-id': offerId,
                'x-item-id': String(itemId),
              },
              body: ab,
            },
            15000,
          );
          if (!chunkRes.success) {
            throw new Error(chunkRes.message || '发送分片失败');
          }
          sentSoFar += ab.byteLength;
          offset = end;
          const secs = Math.max((Date.now() - streamStartedAt) / 1000, 0.001);
          const mbps = sentSoFar / (1024 * 1024) / secs;
          const speedLabel = mbps >= 10 ? `${mbps.toFixed(1)} MB/s` : `${mbps.toFixed(2)} MB/s`;
          const pct = totalAllBytes > 0 ? Math.min(100, Math.round((sentSoFar * 100) / totalAllBytes)) : 100;
          setSendProgressText(`发送中 ${pct}% (${formatBytes(sentSoFar)} / ${formatBytes(totalAllBytes)})`);
          setActiveReceive((prev) => ({
            id: offerId,
            source: 'lan',
            direction: 'send',
            peerName: peerDisplayName,
            fileSummary: file.name,
            progressPct: pct,
            receivedBytes: sentSoFar,
            totalBytes: totalAllBytes,
            speedMbps: mbps,
            speedLabel,
            startedAtMs: prev?.startedAtMs || streamStartedAt,
            status: 'sending',
          }));
        }
      }

      const finishRes = await fetchJsonWithTimeout(
        `${API_BASE}/ipc/transfer.stream.finish`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ offer_id: offerId }),
        },
        15000,
      );
      if (!finishRes.success) {
        throw new Error(finishRes.message || '完成传输确认失败');
      }
      const txList = Array.isArray(finishRes.data?.transfers)
        ? (finishRes.data.transfers as { status?: string; speed_label?: string; speed_mbps?: number }[])
        : [];
      const finalSpeedLabel = txList[0]?.speed_label;
      const finalSpeedMbps = txList[0]?.speed_mbps;
      setActiveReceive((prev) =>
        prev
          ? {
              ...prev,
              progressPct: 100,
              receivedBytes: totalAllBytes,
              speedMbps: finalSpeedMbps ?? prev.speedMbps,
              speedLabel: finalSpeedLabel || prev.speedLabel,
              completedAtMs: Date.now(),
              status: 'completed',
            }
          : null,
      );
      return { accepted: true, transfers: txList };
    } catch (err) {
      setActiveReceive((prev) =>
        prev
          ? {
              ...prev,
              completedAtMs: Date.now(),
              status: 'failed',
            }
          : null,
      );
      await fetch(`${API_BASE}/ipc/transfer.stream.abort`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ offer_id: offerId }),
      }).catch(() => {});
      throw err;
    }
  };

  const sendFilesViaWebRtc = async (files: File[], targetDisplayName?: string): Promise<boolean> => {
    abortTxRef.current = false;
    const dc = dcRef.current;
    if (!dc || dc.readyState !== 'open') {
      setToast('WebRTC 尚未连接，请先在「扫码」建立 P2P 连接');
      return false;
    }
    const peerDisplayName = targetDisplayName || rtcPeer?.display_name || 'WebRTC 对端';
    const totalAllBytes = files.reduce((sum, f) => sum + f.size, 0);
    const fileSummary =
      files.length === 1 ? files[0].name : `${files[0].name} 等 ${files.length} 项文件`;
    const offerId = `rtc_tx_${Date.now()}`;
    const startedAtMs = Date.now();

    setSendingBusy(true);
    setSendProgressText('已发送接收请求，等待对端点击接收…');
    setActiveReceive({
      id: offerId,
      source: 'webrtc',
      direction: 'send',
      peerName: peerDisplayName,
      fileSummary,
      progressPct: 0,
      receivedBytes: 0,
      totalBytes: totalAllBytes,
      speedMbps: 0,
      speedLabel: '等待对方确认…',
      startedAtMs,
      status: 'waiting_accept',
    });
    setTab('receiving');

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
      dc.send(
        JSON.stringify({
          type: 'file_offer',
          offerId,
          senderName: deviceName || 'whoosh! Desktop',
          encrypted: encryptFileTransfer,
          files: filesMeta,
        }),
      );
      setToast('已发送接收请求，等待对端点击接收...');
    });

    if (!accepted) {
      setSendingBusy(false);
      setSendProgressText('');
      setActiveReceive((prev) =>
        prev?.id === offerId ? { ...prev, status: 'failed', completedAtMs: Date.now() } : prev,
      );
      setToast('对端拒收或确认超时');
      return false;
    }

    const txStartMs = Date.now();
    let sentTotal = 0;
    setActiveReceive((prev) =>
      prev ? { ...prev, startedAtMs: txStartMs, status: 'sending', speedLabel: '0.0 MB/s' } : prev,
    );

    try {
      for (const file of files) {
        dc.send(JSON.stringify({ type: 'file_meta', name: file.name, size: file.size }));
        let offset = 0;
        while (offset < file.size) {
          if (abortTxRef.current) {
            try {
              dc.send(JSON.stringify({ type: 'file_cancel', offerId }));
            } catch {
              // ignore
            }
            throw new Error('已取消发送');
          }
          if (dc.bufferedAmount > HIGH_WATERMARK) {
            await waitForDcDrain(dc, 15000);
          }
          const buf = await file.slice(offset, offset + CHUNK_SIZE).arrayBuffer();
          dc.send(buf);
          offset += buf.byteLength;
          sentTotal += buf.byteLength;
          const secs = Math.max((Date.now() - txStartMs) / 1000, 0.001);
          const mbps = sentTotal / (1024 * 1024) / secs;
          const speedLabel = mbps >= 10 ? `${mbps.toFixed(1)} MB/s` : `${mbps.toFixed(2)} MB/s`;
          const pct = totalAllBytes > 0 ? Math.min(100, Math.round((sentTotal * 100) / totalAllBytes)) : 100;
          setSendProgressText(`WebRTC 发送中 ${pct}% (${formatBytes(sentTotal)} / ${formatBytes(totalAllBytes)})`);
          setActiveReceive((prev) =>
            prev
              ? {
                  ...prev,
                  fileSummary: file.name,
                  progressPct: pct,
                  receivedBytes: sentTotal,
                  totalBytes: totalAllBytes,
                  speedMbps: mbps,
                  speedLabel,
                  status: 'sending',
                }
              : prev,
          );
          if (file.size > CHUNK_SIZE * 2) {
            await new Promise((r) => setTimeout(r, 15));
          }
        }
        dc.send(JSON.stringify({ type: 'file_eof', name: file.name }));
      }
      setActiveReceive((prev) =>
        prev
          ? {
              ...prev,
              progressPct: 100,
              receivedBytes: totalAllBytes,
              completedAtMs: Date.now(),
              status: 'completed',
            }
          : prev,
      );
      setToast(`已通过 WebRTC 发送 ${filesMeta.length} 个文件`);
      return true;
    } catch {
      setActiveReceive((prev) =>
        prev ? { ...prev, status: 'failed', completedAtMs: Date.now() } : prev,
      );
      showToast('WebRTC 发送中断', 'error');
      return false;
    } finally {
      setSendingBusy(false);
      setSendProgressText('');
    }
  };

  const sendNativePathsViaWebRtc = async (paths: string[], targetDisplayName?: string) => {
    abortTxRef.current = false;
    const dc = dcRef.current;
    if (!dc || dc.readyState !== 'open') {
      showToast('WebRTC 尚未连接', 'error');
      return;
    }
    const statRes = await fetch(`${API_BASE}/ipc/native.stat_paths`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ paths }),
    }).then((r) => r.json());
    const filesInfo: { path: string; name: string; size: number }[] = statRes?.data?.files || [];
    if (filesInfo.length === 0) {
      showToast('暂仅支持拖拽单个或多个文件通过 WebRTC 直发', 'error');
      return;
    }
    const peerDisplayName = targetDisplayName || rtcPeer?.display_name || 'WebRTC 对端';
    const totalAllBytes = filesInfo.reduce((sum, f) => sum + (f.size || 0), 0);
    const fileSummary =
      filesInfo.length === 1
        ? filesInfo[0].name
        : `${filesInfo[0].name} 等 ${filesInfo.length} 项文件`;
    const offerId = `rtc_tx_${Date.now()}`;
    const startedAtMs = Date.now();

    setSendingBusy(true);
    setActiveReceive({
      id: offerId,
      source: 'webrtc',
      direction: 'send',
      peerName: peerDisplayName,
      fileSummary,
      progressPct: 0,
      receivedBytes: 0,
      totalBytes: totalAllBytes,
      speedMbps: 0,
      speedLabel: '等待对方确认…',
      startedAtMs,
      status: 'waiting_accept',
    });
    setTab('receiving');

    const accepted = await new Promise<boolean>((resolve) => {
      const timer = window.setTimeout(() => {
        rtcAcceptWaitersRef.current.delete(offerId);
        resolve(false);
      }, 60000);
      rtcAcceptWaitersRef.current.set(offerId, (ok) => {
        window.clearTimeout(timer);
        resolve(ok);
      });
      dc.send(
        JSON.stringify({
          type: 'file_offer',
          offerId,
          senderName: deviceName || 'whoosh! Desktop',
          encrypted: encryptFileTransfer,
          files: filesInfo.map((f) => ({ name: f.name, size: f.size })),
        }),
      );
    });

    if (!accepted) {
      setSendingBusy(false);
      setActiveReceive((prev) =>
        prev?.id === offerId ? { ...prev, status: 'failed', completedAtMs: Date.now() } : prev,
      );
      showToast('对端拒收或确认超时', 'error');
      return;
    }

    const txStartMs = Date.now();
    let sentTotal = 0;
    setActiveReceive((prev) =>
      prev ? { ...prev, startedAtMs: txStartMs, status: 'sending', speedLabel: '0.0 MB/s' } : prev,
    );

    try {
      for (const f of filesInfo) {
        dc.send(JSON.stringify({ type: 'file_meta', name: f.name, size: f.size }));
        let offset = 0;
        while (offset < f.size) {
          if (abortTxRef.current) {
            try {
              dc.send(JSON.stringify({ type: 'file_cancel', offerId }));
            } catch {
              // ignore
            }
            throw new Error('已取消发送');
          }
          if (dc.bufferedAmount > HIGH_WATERMARK) {
            await waitForDcDrain(dc, 15000);
          }
          const resp = await fetch(`${API_BASE}/ipc/native.read_path_chunk`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ path: f.path, offset, length: CHUNK_SIZE }),
          });
          if (!resp.ok) throw new Error('读取本地文件失败');
          const buf = await resp.arrayBuffer();
          if (buf.byteLength === 0) break;
          dc.send(buf);
          offset += buf.byteLength;
          sentTotal += buf.byteLength;
          const secs = Math.max((Date.now() - txStartMs) / 1000, 0.001);
          const mbps = sentTotal / (1024 * 1024) / secs;
          const speedLabel = mbps >= 10 ? `${mbps.toFixed(1)} MB/s` : `${mbps.toFixed(2)} MB/s`;
          const pct = totalAllBytes > 0 ? Math.min(100, Math.round((sentTotal * 100) / totalAllBytes)) : 100;
          setActiveReceive((prev) =>
            prev
              ? {
                  ...prev,
                  fileSummary: f.name,
                  progressPct: pct,
                  receivedBytes: sentTotal,
                  totalBytes: totalAllBytes,
                  speedMbps: mbps,
                  speedLabel,
                  status: 'sending',
                }
              : prev,
          );
          if (f.size > CHUNK_SIZE * 2) {
            await new Promise((r) => setTimeout(r, 15));
          }
        }
        dc.send(JSON.stringify({ type: 'file_eof', name: f.name }));
      }
      setActiveReceive((prev) =>
        prev
          ? {
              ...prev,
              progressPct: 100,
              receivedBytes: totalAllBytes,
              completedAtMs: Date.now(),
              status: 'completed',
            }
          : prev,
      );
      showToast(`已通过 WebRTC 发送 ${filesInfo.length} 个文件`, 'success');
    } catch {
      setActiveReceive((prev) =>
        prev ? { ...prev, status: 'failed', completedAtMs: Date.now() } : prev,
      );
      showToast('WebRTC 发送中断', 'error');
    } finally {
      setSendingBusy(false);
    }
  };

  const sendDroppedNativePathsToTarget = async (target: DropTargetDevice, paths: string[]) => {
    if (paths.length === 0 || sendingBusy) return;
    if (target.kind === 'webrtc') {
      if (!rtcPeerVerified) {
        if (rtcPinModal) {
          showToast('首次通过扫码/链接连接该设备，请先确认 4 位安全验证码', 'info');
        }
        return;
      }
      await sendNativePathsViaWebRtc(paths, target.displayName);
      return;
    }
    if (!target.trusted) {
      const targetPeerObj = peers.find((p) => p.peer_id === target.peerId);
      if (targetPeerObj) {
        showToast(`首次连接 ${target.displayName}，请先完成 4 位安全验证码核对`, 'info');
        await handlePeerCardClick(targetPeerObj);
        return;
      }
    }
    const statRes = await fetch(`${API_BASE}/ipc/native.stat_paths`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ paths }),
    })
      .then((r) => r.json())
      .catch(() => null);
    const statFiles: { name: string; size: number }[] = statRes?.data?.files || [];
    const totalBytes = statFiles.reduce((s, f) => s + (f.size || 0), 0);
    const names = paths.map((p) => p.split(/[/\\]/).pop() || p);
    const summary = names.length === 1 ? names[0] : `${names[0]} 等 ${names.length} 项文件`;
    const startedAtMs = Date.now();
    const pendingId = `drop_tx_${startedAtMs}`;

    setTargetPeer(target.peerId);
    setSendMode('lan');
    setSendingBusy(true);
    setActiveReceive({
      id: pendingId,
      source: 'lan',
      direction: 'send',
      peerName: target.displayName,
      fileSummary: summary,
      progressPct: 0,
      receivedBytes: 0,
      totalBytes,
      speedMbps: 0,
      speedLabel: '正在连接对端…',
      startedAtMs,
      status: 'waiting_accept',
    });
    setTab('receiving');

    try {
      const res = await fetch(`${API_BASE}/ipc/transfer.send_paths`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ target_peer_id: target.peerId, paths }),
      }).then((r) => r.json());
      if (!res?.success) {
        setActiveReceive((prev) =>
          prev?.id === pendingId ? { ...prev, status: 'failed', completedAtMs: Date.now() } : prev,
        );
        showToast(res?.message || '发送失败', 'error');
        await loadAll();
        return;
      }
      if (!res.data?.accepted) {
        setActiveReceive((prev) =>
          prev?.id === pendingId ? { ...prev, status: 'failed', completedAtMs: Date.now() } : prev,
        );
        showToast('对端已取消接收', 'error');
        await loadAll();
        return;
      }
      const firstTx = res.data?.transfer as TransferItem | undefined;
      setActiveReceive((prev) =>
        prev
          ? {
              ...prev,
              progressPct: 100,
              receivedBytes: prev.totalBytes || firstTx?.file_size_bytes || prev.receivedBytes,
              speedMbps: firstTx?.speed_mbps ?? prev.speedMbps,
              speedLabel: firstTx?.speed_label || prev.speedLabel,
              completedAtMs: Date.now(),
              status: 'completed',
            }
          : null,
      );
      showToast(`已发送 ${paths.length} 项文件至 ${target.displayName}`, 'success');
      await loadAll();
    } catch {
      setActiveReceive((prev) =>
        prev ? { ...prev, status: 'failed', completedAtMs: Date.now() } : prev,
      );
      showToast('直传发送失败', 'error');
    } finally {
      setSendingBusy(false);
    }
  };

  const sendDroppedDomFilesToTarget = async (target: DropTargetDevice, files: File[]) => {
    if (files.length === 0 || sendingBusy) return;
    if (target.kind === 'webrtc') {
      if (!rtcPeerVerified) {
        showToast('首次通过扫码/链接连接该设备，请先确认 4 位安全验证码', 'info');
        return;
      }
      await sendFilesViaWebRtc(files, target.displayName);
      return;
    }
    if (!target.trusted) {
      const targetPeerObj = peers.find((p) => p.peer_id === target.peerId);
      if (targetPeerObj) {
        showToast(`首次连接 ${target.displayName}，请先完成 4 位安全验证码核对`, 'info');
        await handlePeerCardClick(targetPeerObj);
        return;
      }
    }
    setTargetPeer(target.peerId);
    setSendMode('lan');
    setSendingBusy(true);
    setSendProgressText('正在等待对方确认接收…');
    try {
      const outcome = await streamFilesOverLan(target.peerId, target.displayName, files, false);
      if (outcome.rejectedReason) {
        showToast(outcome.rejectedReason, 'error');
        await loadAll();
        return;
      }
      if (!outcome.accepted) {
        showToast('对端已取消接收', 'error');
        await loadAll();
        return;
      }
      showToast(`已发送 ${files.length} 项文件至 ${target.displayName}`, 'success');
      await loadAll();
    } catch (err) {
      showToast(err instanceof Error ? err.message : '发送失败', 'error');
      await loadAll();
    } finally {
      setSendingBusy(false);
      setSendProgressText('');
    }
  };

  const dragCtxRef = useRef<{
    targets: DropTargetDevice[];
    overlayMode: 'native' | 'dom';
    hoveredKey: string | null;
    sendNative: typeof sendDroppedNativePathsToTarget;
    sendDom: typeof sendDroppedDomFilesToTarget;
  }>({
    targets: onlineDropTargets,
    overlayMode: fileDragOverlay.mode,
    hoveredKey: fileDragOverlay.hoveredKey,
    sendNative: sendDroppedNativePathsToTarget,
    sendDom: sendDroppedDomFilesToTarget,
  });
  dragCtxRef.current = {
    targets: onlineDropTargets,
    overlayMode: fileDragOverlay.mode,
    hoveredKey: fileDragOverlay.hoveredKey,
    sendNative: sendDroppedNativePathsToTarget,
    sendDom: sendDroppedDomFilesToTarget,
  };

  useEffect(() => {
    let domDepth = 0;
    let lastDragPos = { x: 0, y: 0 };
    const resolveHoveredKey = (x: number, y: number): string | null => {
      const cards = Array.from(document.querySelectorAll<HTMLElement>('[data-drop-peer-key]'));
      const pad = 6;
      let bestKey: string | null = null;
      let bestDist = Infinity;
      for (const card of cards) {
        const rect = card.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) continue;
        if (x >= rect.left - pad && x <= rect.right + pad && y >= rect.top - pad && y <= rect.bottom + pad) {
          const cx = (rect.left + rect.right) / 2;
          const cy = (rect.top + rect.bottom) / 2;
          const dist = Math.hypot(x - cx, y - cy);
          if (dist < bestDist) {
            bestDist = dist;
            bestKey = card.getAttribute('data-drop-peer-key');
          }
        }
      }
      if (bestKey) return bestKey;
      const el = document.elementFromPoint(x, y) as HTMLElement | null;
      const card = el?.closest('[data-drop-peer-key]') as HTMLElement | null;
      return card?.getAttribute('data-drop-peer-key') || null;
    };

    const onNativeDrag = (evt: Event) => {
      const detail = (
        evt as CustomEvent<{
          phase: 'enter' | 'over' | 'drop' | 'leave';
          paths?: string[];
          x?: number;
          y?: number;
        }>
      ).detail;
      if (!detail) return;
      const x = detail.x ?? 0;
      const y = detail.y ?? 0;
      lastDragPos = { x, y };
      if (detail.phase === 'enter') {
        const paths = Array.isArray(detail.paths) ? detail.paths : [];
        const fileNames = paths.map((p) => p.split(/[/\\]/).pop() || p);
        setFileDragOverlay({
          active: true,
          mode: 'native',
          paths,
          fileNames,
          hoveredKey: resolveHoveredKey(x, y),
        });
        window.requestAnimationFrame(() => {
          const hk = resolveHoveredKey(lastDragPos.x, lastDragPos.y);
          setFileDragOverlay((prev) =>
            prev.active && prev.mode === 'native' && prev.hoveredKey !== hk
              ? { ...prev, hoveredKey: hk }
              : prev,
          );
        });
      } else if (detail.phase === 'over') {
        const hk = resolveHoveredKey(x, y);
        setFileDragOverlay((prev) =>
          prev.active ? (prev.hoveredKey === hk ? prev : { ...prev, hoveredKey: hk }) : prev,
        );
      } else if (detail.phase === 'leave') {
        setFileDragOverlay({ active: false, mode: 'dom', paths: [], fileNames: [], hoveredKey: null });
      } else if (detail.phase === 'drop') {
        const paths = Array.isArray(detail.paths) ? detail.paths : [];
        const dropKey = resolveHoveredKey(x, y) || dragCtxRef.current.hoveredKey;
        const matched = dropKey
          ? dragCtxRef.current.targets.find((t) => t.key === dropKey)
          : undefined;
        setFileDragOverlay({ active: false, mode: 'dom', paths: [], fileNames: [], hoveredKey: null });
        if (matched && paths.length > 0) {
          void dragCtxRef.current.sendNative(matched, paths);
        } else if (paths.length > 0) {
          showToast('请将文件直接拖放到任意在线设备卡片上以发送', 'info');
        }
      }
    };

    const hasFilePayload = (dt: DataTransfer | null): boolean => {
      if (!dt) return false;
      return Array.from(dt.types || []).includes('Files');
    };

    const onDomDragEnter = (e: DragEvent) => {
      if (!hasFilePayload(e.dataTransfer) || dragCtxRef.current.overlayMode === 'native') return;
      e.preventDefault();
      domDepth += 1;
      const names = Array.from(e.dataTransfer?.files || []).map((f) => f.name);
      setFileDragOverlay((prev) => ({
        active: true,
        mode: 'dom',
        paths: [],
        fileNames: names.length > 0 ? names : prev.fileNames,
        hoveredKey: resolveHoveredKey(e.clientX, e.clientY),
      }));
    };

    const onDomDragOver = (e: DragEvent) => {
      if (!hasFilePayload(e.dataTransfer)) return;
      e.preventDefault();
      if (e.dataTransfer) {
        e.dataTransfer.dropEffect = 'copy';
      }
      if (dragCtxRef.current.overlayMode !== 'native') {
        const hk = resolveHoveredKey(e.clientX, e.clientY);
        setFileDragOverlay((prev) =>
          prev.active && prev.hoveredKey !== hk ? { ...prev, hoveredKey: hk } : prev,
        );
      }
    };

    const onDomDragLeave = (e: DragEvent) => {
      if (dragCtxRef.current.overlayMode === 'native') return;
      if (e.relatedTarget === null || domDepth <= 1) {
        domDepth = 0;
        setFileDragOverlay({ active: false, mode: 'dom', paths: [], fileNames: [], hoveredKey: null });
      } else {
        domDepth = Math.max(0, domDepth - 1);
      }
    };

    const onDomDrop = (e: DragEvent) => {
      if (!hasFilePayload(e.dataTransfer) || dragCtxRef.current.overlayMode === 'native') return;
      e.preventDefault();
      domDepth = 0;
      const files = Array.from(e.dataTransfer?.files || []);
      const dropKey = resolveHoveredKey(e.clientX, e.clientY) || dragCtxRef.current.hoveredKey;
      const matched = dropKey
        ? dragCtxRef.current.targets.find((t) => t.key === dropKey)
        : undefined;
      setFileDragOverlay({ active: false, mode: 'dom', paths: [], fileNames: [], hoveredKey: null });
      if (matched && files.length > 0) {
        void dragCtxRef.current.sendDom(matched, files);
      } else if (files.length > 0) {
        showToast('请将文件直接拖放到任意在线设备卡片上以发送', 'info');
      }
    };

    window.addEventListener('whoosh-file-drag', onNativeDrag);
    window.addEventListener('dragenter', onDomDragEnter);
    window.addEventListener('dragover', onDomDragOver);
    window.addEventListener('dragleave', onDomDragLeave);
    window.addEventListener('drop', onDomDrop);
    return () => {
      window.removeEventListener('whoosh-file-drag', onNativeDrag);
      window.removeEventListener('dragenter', onDomDragEnter);
      window.removeEventListener('dragover', onDomDragOver);
      window.removeEventListener('dragleave', onDomDragLeave);
      window.removeEventListener('drop', onDomDrop);
    };
  }, []);

  const confirmSendStaged = async () => {
    if (stagedFiles.length === 0 || sendingBusy) return;

    if (sendMode === 'webrtc') {
      if (!rtcPeerVerified) {
        showToast('首次通过扫码/链接连接该设备，请先确认 4 位安全验证码', 'info');
        return;
      }
      const files = stagedFiles.map((s) => s.file);
      const ok = await sendFilesViaWebRtc(files);
      if (ok) {
        setStagedFiles([]);
      }
      return;
    }

    // LAN transfer
    const recipientId = targetPeer || peers.find(isPeerTrusted)?.peer_id || peers[0]?.peer_id;
    const recipientObj = peers.find((p) => p.peer_id === recipientId);
    if (!recipientObj || recipientObj.online === false) {
      showToast('目标设备当前不在线，请确认设备在线后再发送', 'error');
      return;
    }
    if (!isPeerTrusted(recipientObj)) {
      await handlePeerCardClick(recipientObj);
      return;
    }

    setSendingBusy(true);
    setSendProgressText('正在等待对方确认接收…');
    try {
      const outcome = await streamFilesOverLan(
        recipientObj.peer_id,
        getPeerDisplayTitle(recipientObj),
        stagedFiles.map((s) => s.file),
        false,
      );
      if (outcome.rejectedReason) {
        showToast(outcome.rejectedReason, 'error');
        await loadAll();
        return;
      }
      if (!outcome.accepted) {
        showToast('对端已取消接收', 'error');
        setStagedFiles([]);
        setTab('home');
        await loadAll();
        return;
      }
      showToast(`已发送 ${stagedFiles.length} 项文件至 ${recipientObj.display_name}`, 'success');
      setStagedFiles([]);
      await loadAll();
    } catch (err) {
      showToast(err instanceof Error ? err.message : '发送失败', 'error');
      await loadAll();
    } finally {
      setSendingBusy(false);
      setSendProgressText('');
    }
  };

  // Requirement 3: Accept incoming offer -> auto-enter receiving screen; Back suspends to top bar
  const respondTofu = async (offer: PendingTofu, accept: boolean, trustPermanently: boolean) => {
    setPendingTofu(null);
    setIncomingPinModal(null);
    if (accept && !offer.pair_only) {
      lastLanActiveSeenAtRef.current = Date.now();
      setActiveReceive({
        id: offer.offer_id,
        source: 'lan',
        direction: 'receive',
        peerName: offer.sender_name,
        fileSummary: offer.files_summary,
        progressPct: 0,
        receivedBytes: 0,
        totalBytes: offer.total_bytes || 0,
        speedMbps: 0,
        speedLabel: '0.0 MB/s',
        startedAtMs: Date.now(),
        status: 'receiving',
      });
      setTab('receiving');
    }
    const respRes = await fetch(`${API_BASE}/ipc/cmd_respond_incoming_offer`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        offer_id: offer.offer_id,
        accept,
        trust_permanently: trustPermanently,
      }),
    })
      .then((r) => r.json())
      .catch(() => null);
    if (accept && !offer.pair_only && respRes?.data?.resolved_offer === false) {
      setActiveReceive((prev) =>
        prev?.id === offer.offer_id
          ? {
              ...prev,
              status: 'failed',
              speedMbps: 0,
              speedLabel: '发送端已取消',
              completedAtMs: Date.now(),
            }
          : prev,
      );
      showToast('发送端已取消传输或连接已断开', 'error');
    }
    if (offer.pair_only) {
      setToast(accept ? `已完成与 ${offer.sender_name} 的核对配对` : '已拒绝首次核对请求');
    }
    await loadAll();
  };

  const cancelActiveTransfer = async () => {
    const cur = activeReceiveRef.current;
    if (!cur) return;
    abortTxRef.current = true;
    for (const [offerId, waiter] of Array.from(rtcAcceptWaitersRef.current.entries())) {
      rtcAcceptWaitersRef.current.delete(offerId);
      waiter(false);
    }
    if (cur.source === 'lan') {
      await fetch(`${API_BASE}/ipc/transfer.stream.abort`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ offer_id: cur.id }),
      }).catch(() => {});
    } else if (cur.source === 'webrtc') {
      try {
        if (dcRef.current?.readyState === 'open') {
          dcRef.current.send(JSON.stringify({ type: 'file_cancel', offerId: cur.id }));
        }
      } catch {
        // ignore
      }
      rxFileRef.current = null;
      rxBatchRef.current = null;
      lastRtcRxAtRef.current = 0;
    }
    setSendingBusy(false);
    setSendProgressText('');
    setActiveReceive((prev) =>
      prev && prev.id === cur.id
        ? {
            ...prev,
            status: 'failed',
            speedMbps: 0,
            speedLabel: cur.direction === 'send' ? '已取消发送' : '已停止接收',
            completedAtMs: Date.now(),
          }
        : prev,
    );
    showToast(cur.direction === 'send' ? '已取消发送' : '已停止接收', 'info');
    await loadAll();
  };

  const respondRtcOffer = (accept: boolean) => {
    if (!pendingRtcOffer) return;
    const offer = pendingRtcOffer;
    setPendingRtcOffer(null);
    if (dcRef.current?.readyState === 'open') {
      dcRef.current.send(
        JSON.stringify({ type: 'file_accept', offerId: offer.offerId, accepted: accept }),
      );
    }
    if (accept) {
      lastRtcRxAtRef.current = performance.now();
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
      setActiveReceive({
        id: offer.offerId,
        source: 'webrtc',
        direction: 'receive',
        peerName: offer.senderName,
        fileSummary: summary,
        progressPct: 0,
        receivedBytes: 0,
        totalBytes: offer.totalBytes,
        speedMbps: 0,
        speedLabel: '0.0 MB/s',
        startedAtMs: Date.now(),
        status: 'receiving',
      });
      setTab('receiving');
    } else {
      setToast('已拒收 WebRTC 文件传输请求');
    }
  };

  const totalStagedBytes = stagedFiles.reduce((sum, item) => sum + item.file.size, 0);

  return (
    <div className="desk-window">
      <input
        ref={stageFileRef}
        type="file"
        multiple
        data-testid="desk-file-input"
        style={{ display: 'none' }}
        onChange={(e) => {
          stagePickedFiles(e.target.files);
          e.target.value = '';
        }}
      />
      <input
        ref={stageFolderRef}
        type="file"
        multiple
        data-testid="desk-folder-input"
        style={{ display: 'none' }}
        onChange={(e) => {
          stagePickedFiles(e.target.files);
          e.target.value = '';
        }}
      />

      {actionBubble && (
        <div
          style={{ position: 'fixed', inset: 0, zIndex: 44 }}
          onClick={() => setActionBubble(null)}
        >
          <div
            className="action-bubble"
            data-testid="desk-action-bubble"
            style={
              actionBubble.source === 'fab'
                ? {
                    position: 'fixed',
                    left: '50%',
                    bottom: 84,
                    transform: 'translateX(-50%)',
                  }
                : {
                    position: 'fixed',
                    left: actionBubble.x,
                    top: actionBubble.y,
                  }
            }
            onClick={(e) => e.stopPropagation()}
          >
            {actionBubble.peerLabel && (
              <div style={{ gridColumn: '1 / -1', fontSize: 12, fontWeight: 800, color: 'var(--ink)', padding: '2px 4px' }}>
                发往：{actionBubble.peerLabel}
              </div>
            )}
            <button type="button" className="action-bubble-btn" onClick={() => handleActionBubbleSelect('folder')}>
              <span className="clay-icon-badge periwinkle"><SvgFolder size={22} /></span>
              <span>文件夹</span>
            </button>
            <button type="button" className="action-bubble-btn" onClick={() => handleActionBubbleSelect('file')}>
              <span className="clay-icon-badge mint"><SvgFile size={22} /></span>
              <span>文件</span>
            </button>
            <button type="button" className="action-bubble-btn" onClick={() => handleActionBubbleSelect('text')}>
              <span className="clay-icon-badge sakura"><SvgChat size={22} /></span>
              <span>文本聊天</span>
            </button>
            <button type="button" className="action-bubble-btn" onClick={() => handleActionBubbleSelect('clipboard')}>
              <span className="clay-icon-badge butter"><SvgClipboard size={22} /></span>
              <span>剪切板</span>
            </button>
          </div>
        </div>
      )}

      {peerContextMenu && (
        <div
          style={{ position: 'fixed', inset: 0, zIndex: 104 }}
          onClick={() => setPeerContextMenu(null)}
          onContextMenu={(e) => {
            e.preventDefault();
            setPeerContextMenu(null);
          }}
        >
          <div
            className="peer-context-menu"
            data-testid="desk-peer-context-menu"
            style={{
              left: peerContextMenu.x,
              top: peerContextMenu.y,
            }}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="peer-context-header">
              {getPeerDisplayTitle(peerContextMenu.peer)} · {peerContextMenu.isOnline ? '在线' : '不在线'}
            </div>
            <button
              type="button"
              className="peer-context-item"
              data-testid="desk-ctx-edit-peer"
              onClick={() => {
                const target = peerContextMenu.peer;
                setPeerContextMenu(null);
                setRemarkModalPeer(target);
                setRemarkInput(target.remark || '');
              }}
            >
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                <SvgEdit size={14} />
                编辑备注
              </span>
            </button>
            {(!peerContextMenu.isOnline ||
              trustedPeers.some((tp) => tp.peer_id === peerContextMenu.peer.peer_id)) && (
              <button
                type="button"
                className="peer-context-item danger"
                data-testid="desk-ctx-delete-peer"
                onClick={() => void deletePeerById(peerContextMenu.peer)}
              >
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                  <SvgTrash size={14} />
                  删除设备
                </span>
              </button>
            )}
          </div>
        </div>
      )}

      {(() => {
        const activeClip = rtcClipboards[0] || incomingClipboards[0];
        if (!activeClip) return null;
        return (
          <div
            className="modal-backdrop"
            style={{ zIndex: 120 }}
            data-testid="desk-incoming-clipboard-modal"
          >
            <div className="modal-panel" style={{ maxWidth: 460 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 10, marginBottom: 10 }}>
                <span className="clay-icon-badge butter" style={{ width: 38, height: 38 }}>
                  <SvgClipboard size={19} />
                </span>
                <div style={{ minWidth: 0 }}>
                  <h3 style={{ margin: 0, fontSize: 16 }}>收到剪切板文本</h3>
                  <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>
                    来自 {activeClip.sender_name}
                  </div>
                </div>
              </div>
              <pre
                className="selectable-text"
                data-testid="desk-incoming-clipboard-text"
                style={{
                  margin: '0 0 16px',
                  padding: '12px 14px',
                  borderRadius: 16,
                  background: '#f3f5fa',
                  maxHeight: 240,
                  overflowY: 'auto',
                  whiteSpace: 'pre-wrap',
                  wordBreak: 'break-word',
                  fontFamily: 'inherit',
                  fontSize: 13.5,
                  lineHeight: 1.55,
                  color: 'var(--ink)',
                }}
              >
                {activeClip.text}
              </pre>
              <div style={{ display: 'flex', gap: 10, justifyContent: 'flex-end' }}>
                <button
                  type="button"
                  className="pill-btn"
                  data-testid="desk-clipboard-close-btn"
                  onClick={() => void dismissDesktopClipboard(activeClip)}
                >
                  关闭
                </button>
                <button
                  type="button"
                  className="pill-btn primary"
                  data-testid="desk-clipboard-copy-btn"
                  onClick={() => void copyDesktopClipboard(activeClip)}
                >
                  复制
                </button>
              </div>
            </div>
          </div>
        );
      })()}

      {rtcPinModal && (
        <div className="modal-backdrop" data-testid="desk-rtc-tofu-modal">
          <div className="modal-panel">
            <h3 style={{ margin: '0 0 6px' }}>首次扫码/链接安全验证码核对</h3>
            <p style={{ margin: '0 0 10px', color: 'var(--muted)', fontSize: 13 }}>
              首次通过 WebRTC 连接 <strong>{rtcPinModal.peerName}</strong>：请确认两端屏幕显示相同 4 位验证码后再信任通讯
            </p>
            <div className="pin-tiles">
              {rtcPinModal.pinDigits.map((d, idx) => (
                <div key={idx} className="pin-tile">
                  {d}
                </div>
              ))}
            </div>
            <div style={{ textAlign: 'center', fontSize: 13, color: 'var(--muted)', marginBottom: 14 }}>
              {rtcPinModal.localConfirmed
                ? '✓ 本端已确认，正在等待对端点击确认…'
                : rtcPinModal.remoteConfirmed
                  ? '✓ 对端已确认一致，请点击下方按钮完成验证'
                  : '请双方核对一致后点击确认'}
            </div>
            <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end', flexWrap: 'wrap' }}>
              <button
                type="button"
                className="pill-btn danger"
                data-testid="desk-rtc-pin-reject-btn"
                onClick={() => void respondRtcPinConfirm(false)}
              >
                拒绝并断开
              </button>
              <button
                type="button"
                className="pill-btn primary"
                data-testid="desk-rtc-pin-accept-btn"
                disabled={rtcPinModal.localConfirmed}
                onClick={() => void respondRtcPinConfirm(true)}
              >
                {rtcPinModal.localConfirmed ? '等待对方确认…' : '核对一致并永久信任'}
              </button>
            </div>
          </div>
        </div>
      )}

      {manualIpConfirmTarget && (
        <div
          className="modal-backdrop"
          data-testid="desk-manual-ip-confirm-modal"
          onClick={() => !confirmingManualIp && setManualIpConfirmTarget(null)}
        >
          <div className="modal-panel" onClick={(e) => e.stopPropagation()}>
            <h3 style={{ margin: '0 0 8px' }}>确认手动 IP 连接</h3>
            <p style={{ margin: '0 0 12px', fontSize: 13, color: 'var(--muted)' }}>
              已探测到目标地址的 Whoosh! 设备，请确认身份与地址信息后建立连接：
            </p>
            <div
              style={{
                background: 'var(--bg-soft)',
                borderRadius: 14,
                padding: '12px 14px',
                display: 'flex',
                flexDirection: 'column',
                gap: 6,
                fontSize: 13,
                marginBottom: 14,
              }}
            >
              <div>
                <strong>设备名称：</strong>
                <span>{manualIpConfirmTarget.remark?.trim() || manualIpConfirmTarget.display_name}</span>
                {manualIpConfirmTarget.remark?.trim() && (
                  <span style={{ color: 'var(--muted)', marginLeft: 6 }}>
                    ({manualIpConfirmTarget.display_name})
                  </span>
                )}
              </div>
              <div>
                <strong>目标地址：</strong>
                <code className="selectable-text">
                  {manualIpConfirmTarget.ip_addr}
                  {manualIpConfirmTarget.tcp_port > 0
                    ? `:${manualIpConfirmTarget.tcp_port}`
                    : manualIpConfirmTarget.http_port > 0
                      ? `:${manualIpConfirmTarget.http_port}`
                      : ''}
                </code>
              </div>
              <div>
                <strong>唯一编号：</strong>
                <code className="selectable-text">{manualIpConfirmTarget.peer_id}</code>
              </div>
              <div>
                <strong>安全指纹：</strong>
                <code className="selectable-text">{manualIpConfirmTarget.fingerprint}</code>
              </div>
              <div>
                <strong>信任状态：</strong>
                <span>{manualIpConfirmTarget.already_trusted ? '已永久信任设备' : '未信任（连接后需核对安全码）'}</span>
              </div>
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button
                type="button"
                className="pill-btn"
                disabled={confirmingManualIp}
                onClick={() => setManualIpConfirmTarget(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="pill-btn primary"
                data-testid="desk-manual-ip-confirm-btn"
                disabled={confirmingManualIp}
                onClick={() => void confirmManualIpConnect()}
              >
                {confirmingManualIp ? '正在建立连接…' : '确认连接'}
              </button>
            </div>
          </div>
        </div>
      )}

      {remarkModalPeer && (
        <div className="modal-backdrop" onClick={() => setRemarkModalPeer(null)}>
          <div className="modal-panel" onClick={(e) => e.stopPropagation()}>
            <h3 style={{ margin: '0 0 6px' }}>设置设备备注</h3>
            <p style={{ margin: '0 0 10px', fontSize: 12, color: 'var(--muted)' }}>
              设备原名：{remarkModalPeer.display_name} · 唯一编号：<code>{remarkModalPeer.peer_id}</code>
            </p>
            <input
              className="desk-input"
              value={remarkInput}
              onChange={(e) => setRemarkInput(e.target.value)}
              placeholder="输入设备备注名（留空则恢复原名）"
              style={{ marginBottom: 14 }}
            />
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button className="pill-btn" onClick={() => setRemarkModalPeer(null)}>
                取消
              </button>
              <button
                className="pill-btn primary"
                onClick={async () => {
                  await fetch(`${API_BASE}/ipc/trust.set_remark`, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ peer_id: remarkModalPeer.peer_id, remark: remarkInput }),
                  });
                  setRemarkModalPeer(null);
                  setToast('设备备注已更新');
                  await loadAll();
                }}
              >
                保存备注
              </button>
            </div>
          </div>
        </div>
      )}

      <header className="desk-navbar">
        {tab === 'settings' ? (
          <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
            <button className="pill-btn" onClick={() => setTab('home')}>
              ← 返回
            </button>
            <h1 style={{ margin: 0, fontSize: 22 }}>信任设备、备注与常规设置</h1>
          </div>
        ) : tab === 'staging' ? (
          <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
            <button className="pill-btn" onClick={() => setTab('home')}>
              ← 返回
            </button>
            <h1 style={{ margin: 0, fontSize: 22 }}>待发送文件清单</h1>
          </div>
        ) : tab === 'receiving' ? (
          <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
            <button
              className="pill-btn"
              data-testid="desk-receive-back-btn"
              onClick={() => setTab('home')}
            >
              ← 返回
            </button>
            <h1 style={{ margin: 0, fontSize: 22 }}>
              {activeReceive?.direction === 'send' ? '实时发送进度' : '实时接收进度'}
            </h1>
          </div>
        ) : (
          <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
            <h1 style={{ margin: 0, fontSize: 22 }}>
              {tab === 'home'
                ? `Hey, ${deviceName || 'whoosh! Desktop'}`
                : tab === 'qr'
                  ? '扫码与 WebRTC 跨网连接'
                  : tab === 'kvm'
                    ? '多显示器拓扑与键鼠接力'
                    : '端到端加密聊天'}
            </h1>
            {rtcState !== 'idle' && (
              <span className={`status-chip ${rtcState}`} data-testid="desk-rtc-status">
                <span>{rtcStatusLabel}</span>
                <button
                  type="button"
                  className="chip-close-btn"
                  data-testid="desk-rtc-close-btn"
                  aria-label="关闭监听"
                  title="关闭监听并断开房间"
                  onClick={stopQrListening}
                >
                  ×
                </button>
              </span>
            )}
          </div>
        )}
        <div style={{ display: 'flex', gap: 8, alignItems: 'center', position: 'relative' }}>
          {tab === 'home' && (
            <>
              <button
                type="button"
                data-testid="desk-usb-switch"
                className={`usb-switch-pill ${usbActive ? 'active' : ''}`}
                onClick={async () => {
                  const next = !usbActive;
                  const res = await fetch(`${API_BASE}/ipc/hw.open_usb_tunnel`, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ enable_usb: next, strict: false }),
                  }).then((r) => r.json());
                  await loadAll();
                  if (res?.success) {
                    const usbCount = Number(res.data?.usb_connected_peers || 0);
                    const hasCable = Array.isArray(res.data?.links) && res.data.links.some((l: HwLink) => l.kind === 'usb_direct');
                    setToast(
                      next
                        ? usbCount > 0
                          ? `USB 直连已激活并接入 ${usbCount} 台有线设备`
                          : hasCable
                            ? 'USB 隧道监听已开启（检测到数据线，请在手机端打开 whoosh! 即可自动握手上线）'
                            : 'USB 直连开关已开启（插入数据线并在手机端打开 whoosh! 将自动建立隧道）'
                        : 'USB 有线直连已关闭',
                    );
                  }
                }}
              >
                <span>USB 直连</span>
                <span className="usb-switch-track">
                  <span className="usb-switch-thumb" />
                </span>
              </button>
              {hwLinks.length > 0 && (
                <button
                  type="button"
                  className="pill-btn"
                  style={{ padding: '7px 11px', fontSize: 12 }}
                  onClick={() => setShowUsbStatusModal((v) => !v)}
                >
                  硬件链路 ({hwLinks.length})
                </button>
              )}
              {showUsbStatusModal && (
                <div
                  style={{
                    position: 'absolute',
                    top: 44,
                    right: 0,
                    width: 280,
                    background: '#fff',
                    borderRadius: 18,
                    padding: 12,
                    boxShadow: '0 16px 36px rgba(30,36,56,0.18)',
                    zIndex: 35,
                  }}
                >
                  <div style={{ fontSize: 12, fontWeight: 800, marginBottom: 8 }}>检测到的物理链路</div>
                  {hwLinks.map((l) => (
                    <div key={l.link_id} style={{ background: 'var(--bg-soft)', padding: 8, borderRadius: 12, marginBottom: 6, fontSize: 12 }}>
                      <div><strong>{l.peer_name}</strong></div>
                      <div style={{ color: 'var(--muted)' }}>{l.bandwidth_label} · {l.status_text}</div>
                    </div>
                  ))}
                </div>
              )}
              <button
                className="pill-btn"
                onClick={async () => {
                  const next = !dndEnabled;
                  setDndEnabled(next);
                  await fetch(`${API_BASE}/ipc/cmd_update_desktop_prefs`, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ dnd_enabled: next }),
                  });
                }}
              >
                {dndEnabled ? '免打扰开' : '免打扰关'}
              </button>
            </>
          )}
          <button className="pill-btn" onClick={() => void loadAll()}>
            刷新
          </button>
          {tab !== 'settings' && (
            <button className="pill-btn" aria-label="设置" onClick={() => setTab('settings')}>
              <SvgSettings />
              <span>设置</span>
            </button>
          )}
        </div>
      </header>

      {/* Global floating toast above all views and modals */}
      {floatingToast && (
        <div
          className={`floating-toast ${floatingToast.kind}`}
          data-testid="desk-toast-bar"
          role="status"
        >
          <span style={{ overflow: 'hidden', textOverflow: 'ellipsis' }}>{floatingToast.message}</span>
          <button
            type="button"
            className="chip-close-btn"
            aria-label="关闭提示"
            onClick={() => setFloatingToast(null)}
          >
            ×
          </button>
        </div>
      )}

      {/* Top suspended live send/receive progress bar */}
      {activeReceive && tab !== 'receiving' && (() => {
        const timing = computeTransferTiming({
          startedAtMs: activeReceive.startedAtMs,
          completedAtMs: activeReceive.completedAtMs,
          nowMs: nowTickMs,
          transferredBytes: activeReceive.receivedBytes,
          totalBytes: activeReceive.totalBytes,
          speedMbps: activeReceive.speedMbps,
          status: activeReceive.status,
        });
        const isSend = activeReceive.direction === 'send';
        const isBusy =
          activeReceive.status === 'receiving' ||
          activeReceive.status === 'sending' ||
          activeReceive.status === 'waiting_accept';
        return (
        <div
          className="top-notify-bar"
          data-testid="desk-top-receive-bar"
          style={{ cursor: 'pointer', flexShrink: 0 }}
          onClick={() => setTab('receiving')}
        >
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12, flexWrap: 'wrap' }}>
            <div>
              <strong>
                {activeReceive.status === 'completed'
                  ? `✓ ${isSend ? '发送完成' : '接收完成'} · ${activeReceive.fileSummary}`
                  : activeReceive.status === 'failed'
                    ? `✕ ${isSend ? '发送中断' : '接收中断'} · ${activeReceive.fileSummary}`
                    : activeReceive.status === 'waiting_accept'
                      ? `等待 ${activeReceive.peerName} 确认接收 · ${activeReceive.fileSummary}`
                      : isSend
                        ? `正在发送至 ${activeReceive.peerName} · ${activeReceive.fileSummary}`
                        : `正在接收来自 ${activeReceive.peerName} · ${activeReceive.fileSummary}`}
              </strong>
              <span style={{ marginLeft: 10, fontSize: 13, fontWeight: 700, color: '#166534' }}>
                {activeReceive.progressPct}% · {activeReceive.speedLabel}
              </span>
              <span style={{ marginLeft: 10, fontSize: 12, color: '#334155' }}>
                {timing.elapsedLabel} · {timing.etaLabel}
              </span>
            </div>
            <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
              <span style={{ fontSize: 12, fontWeight: 700, color: 'var(--accent)' }}>查看详情 ›</span>
              {isBusy ? (
                <button
                  type="button"
                  className="pill-btn danger"
                  data-testid="desk-cancel-transfer-btn"
                  style={{ padding: '4px 10px', fontSize: 12 }}
                  onClick={(e) => {
                    e.stopPropagation();
                    void cancelActiveTransfer();
                  }}
                >
                  {isSend ? '取消发送' : '停止接收'}
                </button>
              ) : (
                <button
                  type="button"
                  className="pill-btn"
                  style={{ padding: '4px 10px', fontSize: 12, background: 'rgba(255,255,255,0.85)' }}
                  onClick={(e) => {
                    e.stopPropagation();
                    setActiveReceive(null);
                  }}
                >
                  关闭
                </button>
              )}
            </div>
          </div>
          <div className="notify-progress-track">
            <div
              className="notify-progress-fill"
              style={{ width: `${Math.max(4, activeReceive.progressPct)}%` }}
            />
          </div>
        </div>
        );
      })()}

      {/* Full-window drag-to-send centered online device grid */}
      {fileDragOverlay.active && (() => {
        const hoveredTarget = fileDragOverlay.hoveredKey
          ? onlineDropTargets.find((t) => t.key === fileDragOverlay.hoveredKey) || null
          : null;
        return (
        <div
          className="file-drop-overlay"
          data-testid="desk-file-drop-overlay"
          onClick={() =>
            setFileDragOverlay({ active: false, mode: 'dom', paths: [], fileNames: [], hoveredKey: null })
          }
        >
          <div className="file-drop-sheet" onClick={(e) => e.stopPropagation()}>
            <h2 style={{ margin: '0 0 6px' }}>拖放文件到设备卡片上直接发送</h2>
            {hoveredTarget ? (
              <div
                data-testid="desk-drop-hover-hint"
                style={{
                  display: 'inline-block',
                  margin: '4px 0 6px',
                  padding: '6px 14px',
                  borderRadius: 9999,
                  background: 'var(--accent)',
                  color: '#fff',
                  fontSize: 13,
                  fontWeight: 800,
                }}
              >
                ✓ 松开鼠标立即发送给：{hoveredTarget.displayName}
              </div>
            ) : (
              <div style={{ fontSize: 13, color: 'var(--muted)' }}>
                {fileDragOverlay.fileNames.length > 0
                  ? `待发送：${fileDragOverlay.fileNames.slice(0, 3).join('、')}${fileDragOverlay.fileNames.length > 3 ? ` 等 ${fileDragOverlay.fileNames.length} 项` : ''}`
                  : '松手前将文件悬停在下方任意在线设备卡片上即可立即发出'}
              </div>
            )}

            {onlineDropTargets.length === 0 ? (
              <div style={{ padding: '36px 16px', color: 'var(--muted)', fontSize: 14 }}>
                当前暂无在线设备（请先在局域网发现设备或通过二维码/WebRTC 配对连接）
              </div>
            ) : (
              <div className="drop-device-grid" data-testid="desk-drop-device-grid">
                {onlineDropTargets.map((target) => {
                  const isHovered = fileDragOverlay.hoveredKey === target.key;
                  return (
                    <div
                      key={target.key}
                      data-drop-peer-key={target.key}
                      data-testid={`desk-drop-target-${target.peerId}`}
                      className={`drop-device-card ${isHovered ? 'is-hovered' : ''}`}
                    >
                      <span className="peer-3d-box" style={{ width: 54, height: 54, borderRadius: 16 }}>
                        <img
                          className="peer-3d-thumb"
                          src={getPeerImageSrc(target.deviceType, target.displayName)}
                          alt={target.displayName}
                        />
                        <span className="peer-dot" />
                      </span>
                      <strong style={{ fontSize: 15, maxWidth: '100%', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                        {target.displayName}
                      </strong>
                      <span style={{ fontSize: 11, fontWeight: 700, color: 'var(--accent)' }}>
                        {target.subtitle}
                      </span>
                      <span
                        style={{
                          fontSize: 11,
                          fontWeight: isHovered ? 800 : 500,
                          padding: isHovered ? '3px 10px' : '0',
                          borderRadius: 9999,
                          background: isHovered ? 'var(--accent)' : 'transparent',
                          color: isHovered ? '#fff' : 'var(--muted)',
                        }}
                      >
                        {isHovered ? '松手立即发送给此设备' : '拖放到这里'}
                      </span>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </div>
        );
      })()}

      {qrZoomUrl && (
        <div
          className="modal-backdrop"
          data-testid="desk-qr-zoom-modal"
          onClick={() => setQrZoomUrl('')}
        >
          <div
            className="modal-panel"
            style={{ textAlign: 'center', maxWidth: 420 }}
            onClick={(e) => e.stopPropagation()}
          >
            <h3 style={{ margin: '0 0 10px' }}>放大扫码连接</h3>
            <img
              src={qrZoomUrl}
              alt="Zoomed Pairing QR"
              style={{
                width: 340,
                height: 340,
                maxWidth: '100%',
                display: 'block',
                margin: '0 auto 14px',
                borderRadius: 16,
                background: '#fff',
                padding: 10,
                boxSizing: 'border-box',
              }}
            />
            <button
              type="button"
              className="pill-btn primary"
              onClick={() => setQrZoomUrl('')}
            >
              关闭
            </button>
          </div>
        </div>
      )}

      {/* Manual Public IP (IPv4 / IPv6) Configuration Modal */}
      {showManualPublicIpModal && (
        <div
          className="modal-backdrop"
          data-testid="desk-manual-public-ip-modal"
          onClick={() => setShowManualPublicIpModal(false)}
        >
          <div className="modal-panel" onClick={(e) => e.stopPropagation()}>
            <h3 style={{ margin: '0 0 6px' }}>手动设置公网 IP（支持 IPv4 / IPv6）</h3>
            <p style={{ margin: '0 0 12px', fontSize: 13, color: 'var(--muted)', lineHeight: 1.5 }}>
              当自动探测公网出口失败（或需使用主机公网 IPv6 直连）时，可在此填写公网 IP，保存后会自动加密写入并刷新配对二维码。
            </p>
            <input
              className="desk-input"
              data-testid="desk-manual-public-ip-input"
              value={manualPublicIpInput}
              onChange={(e) => setManualPublicIpInput(e.target.value)}
              placeholder="例如 203.0.113.10 或 2408:8207:1800::1"
              style={{ marginBottom: 14 }}
            />
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8, flexWrap: 'wrap' }}>
              {qrBundleMeta?.manualPublicIp && (
                <button
                  type="button"
                  className="pill-btn danger"
                  disabled={savingManualPublicIp}
                  onClick={() => void saveManualPublicIp(true)}
                >
                  清除手动 IP
                </button>
              )}
              <button
                type="button"
                className="pill-btn"
                disabled={savingManualPublicIp}
                onClick={() => setShowManualPublicIpModal(false)}
              >
                取消
              </button>
              <button
                type="button"
                className="pill-btn primary"
                data-testid="desk-save-manual-ip-btn"
                disabled={savingManualPublicIp}
                onClick={() => void saveManualPublicIp(false)}
              >
                {savingManualPublicIp ? '正在更新二维码…' : '保存并更新二维码'}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Requirement 1 Modal: Proactive TOFU 4-Digit PIN Verification */}
      {outgoingPairModal && (
        <div className="modal-backdrop" data-testid="desk-tofu-modal">
          <div className="modal-panel">
            <h3 style={{ margin: '0 0 6px' }}>首次连接安全核对码</h3>
            <p style={{ margin: '0 0 10px', color: 'var(--muted)', fontSize: 13 }}>
              正在与 <strong>{outgoingPairModal.peer_name}</strong> 核对连接（不会触发选文件）：请确认对端屏幕显示相同 4 位核对码
            </p>
            <div className="pin-tiles">
              {outgoingPairModal.pin_digits.map((d, idx) => (
                <div key={idx} className="pin-tile">
                  {d}
                </div>
              ))}
            </div>
            <div style={{ textAlign: 'center', fontSize: 13, color: 'var(--muted)', marginBottom: 14 }}>
              {outgoingPairModal.status === 'accepted'
                ? '✓ 对端已核对一致并建立信任，现在可以点击设备选文件发送'
                : outgoingPairModal.status === 'rejected'
                  ? '对端未确认或不可直连，若已线下核对一致可手动信任'
                  : '等待对端点击确认…'}
            </div>
            <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end', flexWrap: 'wrap' }}>
              {outgoingPairModal.status !== 'accepted' && (
                <button
                  className="pill-btn primary"
                  data-testid="desk-tofu-confirm-local-btn"
                  onClick={async () => {
                    await fetch(`${API_BASE}/ipc/trust.confirm_local_pair`, {
                      method: 'POST',
                      headers: { 'Content-Type': 'application/json' },
                      body: JSON.stringify({ peer_id: outgoingPairModal.peer_id }),
                    });
                    setTargetPeer(outgoingPairModal.peer_id);
                    setOutgoingPairModal(null);
                    setToast(`已信任 ${outgoingPairModal.peer_name}`);
                    await loadAll();
                  }}
                >
                  核对一致，设为信任
                </button>
              )}
              <button
                className="pill-btn"
                data-testid="desk-tofu-close-btn"
                onClick={() => setOutgoingPairModal(null)}
              >
                {outgoingPairModal.status === 'accepted' ? '完成' : '取消'}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Requirement 1 Modal: Answering incoming pair-only TOFU offer triggered by peer card click */}
      {incomingPinModal && (
        <div className="modal-backdrop" data-testid="desk-tofu-modal">
          <div className="modal-panel">
            <h3 style={{ margin: '0 0 6px' }}>首次连接安全核对</h3>
            <p style={{ margin: '0 0 10px', color: 'var(--muted)', fontSize: 13 }}>
              来自 <strong>{incomingPinModal.sender_name}</strong> · {incomingPinModal.files_summary}
            </p>
            <div className="pin-tiles">
              {incomingPinModal.pin_digits.map((d, idx) => (
                <div key={idx} className="pin-tile">
                  {d}
                </div>
              ))}
            </div>
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
              <button
                className="pill-btn primary"
                onClick={() => void respondTofu(incomingPinModal, true, true)}
              >
                {incomingPinModal.pair_only ? '核对一致并永久信任' : '核对一致并接收'}
              </button>
              <button
                className="pill-btn danger"
                onClick={() => void respondTofu(incomingPinModal, false, false)}
              >
                拒绝
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Incoming LAN offer: modal for file transfers (global across all tabs) or pair banner */}
      {pendingTofu && !incomingPinModal && pendingTofu.pair_only && (
        <div className="modal-backdrop" data-testid="desk-tofu-modal">
          <div className="modal-panel">
            <h3 style={{ margin: '0 0 6px' }}>首次连接安全核对请求</h3>
            <p style={{ margin: '0 0 10px', color: 'var(--muted)', fontSize: 13 }}>
              来自 <strong>{pendingTofu.sender_name}</strong> · 请确认两端显示相同 4 位核对码
            </p>
            <div className="pin-tiles">
              {pendingTofu.pin_digits.map((d, idx) => (
                <div key={idx} className="pin-tile">
                  {d}
                </div>
              ))}
            </div>
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', justifyContent: 'flex-end' }}>
              <button className="pill-btn danger" onClick={() => void respondTofu(pendingTofu, false, false)}>
                拒绝
              </button>
              <button className="pill-btn" onClick={() => void respondTofu(pendingTofu, true, false)}>
                仅本次会话允许
              </button>
              <button className="pill-btn primary" onClick={() => void respondTofu(pendingTofu, true, true)}>
                核对一致并永久信任
              </button>
            </div>
          </div>
        </div>
      )}

      {pendingTofu && !incomingPinModal && !pendingTofu.pair_only && (
        <div className="modal-backdrop" data-testid="desk-incoming-offer-modal">
          <div className="modal-panel" style={{ maxWidth: 500 }}>
            <h3 style={{ margin: '0 0 6px' }}>
              收到{pendingTofu.already_trusted ? '已信任设备' : '陌生设备'}文件传输请求
            </h3>
            <p style={{ margin: '0 0 12px', color: 'var(--muted)', fontSize: 13 }}>
              发送端：<strong>{pendingTofu.sender_name}</strong> · {pendingTofu.files_summary}
            </p>
            {!pendingTofu.already_trusted && (
              <div className="pin-tiles">
                {pendingTofu.pin_digits.map((d, idx) => (
                  <div key={idx} className="pin-tile">
                    {d}
                  </div>
                ))}
              </div>
            )}
            <div
              style={{
                maxHeight: 220,
                overflowY: 'auto',
                background: 'var(--bg-soft)',
                borderRadius: 16,
                padding: 10,
                marginBottom: 14,
                display: 'flex',
                flexDirection: 'column',
                gap: 6,
              }}
            >
              {pendingTofu.files && pendingTofu.files.length > 0 ? (
                pendingTofu.files.map((f, idx) => (
                  <div
                    key={idx}
                    style={{
                      background: '#fff',
                      padding: '8px 12px',
                      borderRadius: 12,
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      gap: 10,
                      fontSize: 13,
                    }}
                  >
                    <strong style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                      {f.file_name}
                    </strong>
                    <span style={{ color: 'var(--muted)', flexShrink: 0 }}>{formatBytes(f.size_bytes)}</span>
                  </div>
                ))
              ) : (
                <div style={{ fontSize: 13, color: 'var(--muted)', padding: 6 }}>{pendingTofu.files_summary}</div>
              )}
            </div>
            <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end', flexWrap: 'wrap' }}>
              <button className="pill-btn danger" onClick={() => void respondTofu(pendingTofu, false, false)}>
                取消 / 拒收
              </button>
              {!pendingTofu.already_trusted && (
                <button className="pill-btn" onClick={() => void respondTofu(pendingTofu, true, false)}>
                  仅本次接收
                </button>
              )}
              <button
                className="pill-btn primary"
                data-testid="desk-accept-receive-btn"
                onClick={() => void respondTofu(pendingTofu, true, true)}
              >
                {pendingTofu.already_trusted ? '确认接收' : '核对一致并接收'}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Incoming KVM Arrangement Confirmation Modal */}
      {kvmPendingIncoming && (
        <div className="modal-backdrop" data-testid="desk-kvm-confirm-modal">
          <div className="modal-panel" style={{ maxWidth: 500 }}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, marginBottom: 8 }}>
              <h3 style={{ margin: 0 }}>收到跨屏编排请求</h3>
              <span className="kvm-latency-badge fast">待确认</span>
            </div>
            <p style={{ margin: '0 0 12px', color: 'var(--muted)', fontSize: 13, lineHeight: 1.5 }}>
              来自 <strong>{kvmPendingIncoming.controller_name}</strong> 的跨屏键鼠接力邀请。
              <br />
              编排方案：将本机置于对方的 <strong>{placementTextMap[kvmPendingIncoming.placement] || '右侧'}</strong>（防误触阈值 {kvmPendingIncoming.edge_debounce_ms} ms）。
            </p>
            <div
              className={`kvm-canvas ${kvmPendingIncoming.placement === 'top' || kvmPendingIncoming.placement === 'bottom' ? 'vertical' : ''}`}
              style={{ minHeight: 150, marginBottom: 14, padding: 14 }}
            >
              {(kvmPendingIncoming.placement === 'left' || kvmPendingIncoming.placement === 'top') ? (
                <>
                  <div className="kvm-screen-box controlled" style={{ minWidth: 130, minHeight: 72 }}>
                    <strong style={{ fontSize: 13 }}>{deviceName || '本机'}</strong>
                    <span style={{ fontSize: 11, color: 'var(--muted)' }}>被控端 · {kvmLocalScreen.width}×{kvmLocalScreen.height}</span>
                  </div>
                  <span className="kvm-edge-connector">跨屏边界</span>
                  <div className="kvm-screen-box controller" style={{ minWidth: 130, minHeight: 72 }}>
                    <strong style={{ fontSize: 13 }}>{kvmPendingIncoming.controller_name}</strong>
                    <span style={{ fontSize: 11, color: 'var(--muted)' }}>主控端</span>
                  </div>
                </>
              ) : (
                <>
                  <div className="kvm-screen-box controller" style={{ minWidth: 130, minHeight: 72 }}>
                    <strong style={{ fontSize: 13 }}>{kvmPendingIncoming.controller_name}</strong>
                    <span style={{ fontSize: 11, color: 'var(--muted)' }}>主控端</span>
                  </div>
                  <span className="kvm-edge-connector">跨屏边界</span>
                  <div className="kvm-screen-box controlled" style={{ minWidth: 130, minHeight: 72 }}>
                    <strong style={{ fontSize: 13 }}>{deviceName || '本机'}</strong>
                    <span style={{ fontSize: 11, color: 'var(--muted)' }}>被控端 · {kvmLocalScreen.width}×{kvmLocalScreen.height}</span>
                  </div>
                </>
              )}
            </div>
            <p style={{ margin: '0 0 12px', fontSize: 12, color: 'var(--muted)' }}>
              接受后对方可实时操控本机鼠标与键盘；可随时按 <code>Ctrl+Alt+Shift+Esc</code> 或点击断开立即终止。
            </p>
            <label
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 8,
                marginBottom: 14,
                padding: '8px 12px',
                borderRadius: 12,
                background: 'rgba(15, 23, 42, 0.04)',
                fontSize: 13,
                fontWeight: 600,
                cursor: 'pointer',
                userSelect: 'none',
              }}
            >
              <input
                type="checkbox"
                data-testid="desk-kvm-trust-checkbox"
                checked={kvmTrustControllerChecked}
                onChange={(e) => setKvmTrustControllerChecked(e.target.checked)}
              />
              <span>信任该设备，下次发起跨屏连接时自动接受（无需再次确认审核）</span>
            </label>
            <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
              <button
                type="button"
                className="pill-btn danger"
                data-testid="desk-kvm-reject-btn"
                onClick={() => void respondKvmIncoming(false)}
              >
                拒绝
              </button>
              <button
                type="button"
                className="pill-btn primary"
                data-testid="desk-kvm-accept-btn"
                onClick={() => void respondKvmIncoming(true)}
              >
                接受编排并开启跨屏
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Incoming WebRTC File Offer */}
      {pendingRtcOffer && (
        <div className="modal-backdrop" data-testid="desk-incoming-rtc-modal">
          <div className="modal-panel" style={{ maxWidth: 500 }}>
            <h3 style={{ margin: '0 0 6px' }}>收到 WebRTC 文件传输请求</h3>
            <p style={{ margin: '0 0 12px', color: 'var(--muted)', fontSize: 13 }}>
              来自 <strong>{pendingRtcOffer.senderName}</strong>（{pendingRtcOffer.files.length} 个文件 ·{' '}
              {formatBytes(pendingRtcOffer.totalBytes)}）
            </p>
            <div
              style={{
                maxHeight: 220,
                overflowY: 'auto',
                background: 'var(--bg-soft)',
                borderRadius: 16,
                padding: 10,
                marginBottom: 14,
                display: 'flex',
                flexDirection: 'column',
                gap: 6,
              }}
            >
              {pendingRtcOffer.files.map((f, idx) => (
                <div
                  key={idx}
                  style={{
                    background: '#fff',
                    padding: '8px 12px',
                    borderRadius: 12,
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 10,
                    fontSize: 13,
                  }}
                >
                  <strong style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {f.name}
                  </strong>
                  <span style={{ color: 'var(--muted)', flexShrink: 0 }}>{formatBytes(f.size)}</span>
                </div>
              ))}
            </div>
            <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
              <button className="pill-btn danger" onClick={() => respondRtcOffer(false)}>
                取消
              </button>
              <button
                className="pill-btn primary"
                data-testid="desk-accept-rtc-receive-btn"
                onClick={() => respondRtcOffer(true)}
              >
                确认接收
              </button>
            </div>
          </div>
        </div>
      )}

      <main className="desk-main">
      {tab === 'home' && (
        <div className="desk-split">
          <div className="desk-pane-col">
            <div className="soft-card" style={{ background: 'var(--bg-band)', flexShrink: 0 }}>
              <h2 style={{ margin: '0 0 6px' }}>极速点对点局域网 / WebRTC 传输</h2>
              <p style={{ margin: '0 0 12px', color: 'var(--muted)' }}>
                {rtcState === 'connected'
                  ? '已建立端到端 WebRTC P2P 直连，选好文件进入待发清单后一键直传'
                  : peers.length === 0
                    ? '暂无同一局域网在线设备，可前往「扫码」通过 WebRTC 与网页/手机直连'
                    : `发现 ${peers.length} 台在线设备，未核对设备点击先核对 PIN 码`}
              </p>
              <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap' }}>
                <button
                  className="pill-btn primary"
                  disabled={peers.length === 0 && rtcState !== 'connected'}
                  onClick={() => {
                    if (rtcState === 'connected' && !peers.some(isPeerTrusted)) {
                      setSendMode('webrtc');
                    }
                    stageFileRef.current?.click();
                  }}
                >
                  选取本地文件直发
                </button>
                {stagedFiles.length > 0 && (
                  <button className="pill-btn" onClick={() => setTab('staging')}>
                    查看待发清单 ({stagedFiles.length})
                  </button>
                )}
                <button className="pill-btn" onClick={() => setTab('qr')}>
                  {rtcState === 'connected' ? '查看 WebRTC 会话' : '扫码 / 链接直连网页端'}
                </button>
              </div>
            </div>

            <div className="soft-card desk-pane-scroll">
              {(() => {
                const rtcOnlinePeer: Peer[] =
                  rtcState === 'connected' && (!rtcPeer || !peers.some((p) => p.peer_id === rtcPeer.peer_id))
                    ? [
                        {
                          peer_id: rtcPeer?.peer_id || 'webrtc_active',
                          display_name: rtcPeer?.display_name || 'WebRTC 已连接设备',
                          device_type: rtcPeer?.device_type || 'desktop',
                          fingerprint: rtcPeer?.fingerprint,
                          transport: 'webrtc',
                          network_hint: rtcPeerVerified ? 'WebRTC · 在线直连' : 'WebRTC · 待核对验证码',
                          trust_level: rtcPeerVerified ? 'trusted_permanent' : 'unverified',
                          accent_hex: rtcPeerVerified ? '#D0F0DC' : '#DBEAFE',
                          online: true,
                        },
                      ]
                    : [];
                const onlineList = [
                  ...peers.map((p) => ({ ...p, online: true })),
                  ...rtcOnlinePeer,
                ];
                const offlineTrusted = trustedPeers
                  .filter((tp) => !onlineList.some((p) => p.peer_id === tp.peer_id))
                  .map((tp) => ({ ...tp, online: false }));
                const displayPeers = [
                  ...onlineList,
                  ...offlineTrusted,
                ];
                return (
                  <>
                    <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 12, gap: 8 }}>
                      <h3 style={{ margin: 0 }}>附近与已信任设备 ({onlineList.length} 在线)</h3>
                      <div className="view-seg" data-testid="desk-peer-view-toggle">
                        <button
                          type="button"
                          className={`view-seg-btn ${peerViewMode === 'grid' ? 'active' : ''}`}
                          onClick={() => togglePeerViewMode('grid')}
                        >
                          <SvgGrid size={12} />
                          <span>宫格</span>
                        </button>
                        <button
                          type="button"
                          className={`view-seg-btn ${peerViewMode === 'list' ? 'active' : ''}`}
                          onClick={() => togglePeerViewMode('list')}
                        >
                          <SvgList size={12} />
                          <span>列表</span>
                        </button>
                      </div>
                    </div>
                    {displayPeers.length === 0 ? (
                      <div style={{ textAlign: 'center', padding: 24, color: 'var(--muted)' }}>
                        <img
                          src="/assets/glass/empty_radar.png"
                          alt=""
                          style={{ width: 68, height: 68, objectFit: 'contain', marginBottom: 8 }}
                        />
                        {lanDiscoverable ? (
                          <div>正在监听 UDP 45888 局域网信标…</div>
                        ) : (
                          <div style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', gap: 10 }}>
                            <div>已关闭「允许被局域网发现」，当前仅可通过二维码或邀请链接查看和连接设备。</div>
                            <button type="button" className="pill-btn primary" onClick={() => setTab('qr')}>
                              前往扫码 / 邀请直连
                            </button>
                          </div>
                        )}
                      </div>
                    ) : (
                      <div className={peerViewMode === 'grid' ? 'peer-grid' : 'peer-list'}>
                        {displayPeers.map((p) => {
                          const isOnline = p.online !== false;
                          const stateMeta = getPeerStateMeta(p, isOnline);
                          const trusted = isPeerTrusted(p);
                          const label = getPeerDisplayTitle(p);
                          const hasErr = Boolean(p.error_message?.trim() || p.trust_level === 'revoked');
                          const onTapPeer = (rect: DOMRect) => {
                            if (!isOnline) {
                              showToast(`${label} 当前中断不在线`, 'info');
                              return;
                            }
                            if (p.transport === 'webrtc') {
                              if (!rtcPeerVerified) {
                                if (rtcPinModal) {
                                  showToast('首次连接该设备，请先在弹窗中确认 4 位安全验证码', 'info');
                                }
                                return;
                              }
                              setSendMode('webrtc');
                              stageFileRef.current?.click();
                              return;
                            }
                            void handlePeerCardClick(p, rect);
                          };
                          return (
                            <div
                              key={p.peer_id}
                              data-testid={`desk-peer-card-${p.peer_id}`}
                              className={`${peerViewMode === 'grid' ? 'peer-card-clay' : 'peer-list-row'} ${stateMeta.stateClass} ${targetPeer === p.peer_id && isOnline ? 'selected' : ''}`}
                              role="button"
                              tabIndex={0}
                              onClick={(e) => onTapPeer(e.currentTarget.getBoundingClientRect())}
                              onContextMenu={(e) => {
                                e.preventDefault();
                                e.stopPropagation();
                                setPeerContextMenu({
                                  peer: p,
                                  isOnline,
                                  x: Math.min(e.clientX, window.innerWidth - 205),
                                  y: Math.min(e.clientY, window.innerHeight - 135),
                                });
                              }}
                              onKeyDown={(e) => {
                                if (e.key === 'Enter' || e.key === ' ') {
                                  e.preventDefault();
                                  onTapPeer(e.currentTarget.getBoundingClientRect());
                                }
                              }}
                            >
                              <div style={{ display: 'flex', alignItems: 'center', gap: 10, width: '100%' }}>
                                <span className="peer-3d-box">
                                  <img
                                    className="peer-3d-thumb"
                                    src={getPeerImageSrc(p.device_type, p.display_name)}
                                    alt={label}
                                  />
                                  <span className="peer-dot" />
                                </span>
                                <div style={{ flex: 1, minWidth: 0 }}>
                                  <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 6 }}>
                                    <strong className="peer-title" style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: 14 }}>
                                      {label}
                                    </strong>
                                    <span
                                      style={{
                                        fontSize: 11,
                                        fontWeight: 700,
                                        padding: '3px 8px',
                                        borderRadius: 9999,
                                        flexShrink: 0,
                                        background: stateMeta.badgeBg,
                                        color: stateMeta.badgeColor,
                                      }}
                                    >
                                      {stateMeta.label}
                                    </span>
                                  </div>
                                  <div style={{ fontSize: 11, color: !isOnline ? '#94a3b8' : 'var(--muted)', marginTop: 3, display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 6 }}>
                                    <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                      {p.remark?.trim() ? `${p.display_name} · ` : ''}编号 {p.peer_id.slice(0, 12)}
                                    </span>
                                    <div style={{ display: 'flex', gap: 4, flexShrink: 0 }}>
                                      <button
                                        type="button"
                                        className="pill-btn"
                                        style={{ padding: '2px 8px', fontSize: 11, background: 'var(--bg-soft)' }}
                                        onClick={(e) => {
                                          e.stopPropagation();
                                          setRemarkModalPeer(p);
                                          setRemarkInput(p.remark || '');
                                        }}
                                      >
                                        备注
                                      </button>
                                      {!isOnline && (
                                        <button
                                          type="button"
                                          className="pill-btn danger"
                                          data-testid={`desk-peer-delete-${p.peer_id}`}
                                          style={{ padding: '2px 8px', fontSize: 11 }}
                                          onClick={(e) => {
                                            e.stopPropagation();
                                            void deletePeerById(p);
                                          }}
                                        >
                                          删除
                                        </button>
                                      )}
                                    </div>
                                  </div>
                                  {peerViewMode === 'grid' && (
                                    <div style={{ fontSize: 11, color: !isOnline ? '#94a3b8' : hasErr ? '#dc2626' : 'var(--muted)', marginTop: 4 }}>
                                      {!isOnline
                                        ? '连接已中断或离线，待重新上线'
                                        : hasErr
                                          ? '请检查加密设置一致或点击重试连接'
                                          : trusted
                                            ? '点击打开文件夹 / 文件 / 聊天 / 剪切板'
                                            : '点击弹出 4 位安全核对码'}
                                    </div>
                                  )}
                                </div>
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    )}
                  </>
                );
              })()}
            </div>
          </div>

          <div className="soft-card desk-pane-scroll">
            {(() => {
              const localPendingInProgress: TransferItem[] =
                activeReceive &&
                (activeReceive.source === 'webrtc' ||
                  (activeReceive.source === 'lan' && activeReceive.status === 'waiting_accept')) &&
                (activeReceive.status === 'waiting_accept' ||
                  activeReceive.status === 'sending' ||
                  activeReceive.status === 'receiving')
                  ? [
                      {
                        transfer_id: activeReceive.id,
                        peer_name: activeReceive.peerName,
                        direction: activeReceive.direction,
                        file_name: activeReceive.fileSummary,
                        file_size_bytes: activeReceive.totalBytes,
                        received_bytes: activeReceive.receivedBytes,
                        speed_mbps: activeReceive.speedMbps,
                        speed_label: activeReceive.speedLabel,
                        progress_pct: activeReceive.progressPct,
                        status: 'transferring',
                        created_at_ms: activeReceive.startedAtMs,
                      },
                    ]
                  : [];
              const inProgressRecords: TransferItem[] = [
                ...activeTransfers,
                ...(activeTransfers.length === 0 || activeReceive?.source === 'webrtc'
                  ? localPendingInProgress.filter(
                      (rt) => !activeTransfers.some((at) => at.transfer_id === rt.transfer_id),
                    )
                  : []),
              ];
              return (
                <>
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, marginBottom: 12, flexWrap: 'wrap' }}>
              <h3 style={{ margin: 0 }}>传输记录 ({inProgressRecords.length + history.length})</h3>
              {history.length > 0 && (
                <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                  {historySelectMode && (
                    <>
                      <button
                        type="button"
                        className="pill-btn"
                        style={{ padding: '5px 10px', fontSize: 12, background: '#fff' }}
                        onClick={() =>
                          setSelectedHistoryIds(
                            selectedHistoryIds.length === history.length
                              ? []
                              : history.map((h) => h.transfer_id),
                          )
                        }
                      >
                        {selectedHistoryIds.length === history.length ? '取消全选' : '全选'}
                      </button>
                      <button
                        type="button"
                        className="pill-btn danger"
                        data-testid="desk-history-delete-selected-btn"
                        disabled={selectedHistoryIds.length === 0}
                        style={{ padding: '5px 11px', fontSize: 12 }}
                        onClick={async () => {
                          await deleteHistoryIds(selectedHistoryIds);
                          setHistorySelectMode(false);
                        }}
                      >
                        删除所选 ({selectedHistoryIds.length})
                      </button>
                    </>
                  )}
                  <button
                    type="button"
                    className="pill-btn"
                    data-testid="desk-history-select-btn"
                    style={{
                      padding: '5px 11px',
                      fontSize: 12,
                      background: historySelectMode ? 'var(--bg-band)' : '#fff',
                      color: historySelectMode ? 'var(--accent)' : 'var(--ink)',
                    }}
                    onClick={() => {
                      setHistorySelectMode((v) => !v);
                      setSelectedHistoryIds([]);
                    }}
                  >
                    {historySelectMode ? '完成' : '多选删除'}
                  </button>
                </div>
              )}
            </div>
            {inProgressRecords.map((act) => {
              const totalB = act.file_size_bytes || 0;
              const doneB = act.received_bytes || 0;
              const isSend = act.direction === 'send';
              const timing = computeTransferTiming({
                startedAtMs: act.created_at_ms,
                nowMs: nowTickMs,
                transferredBytes: doneB,
                totalBytes: totalB,
                speedMbps: act.speed_mbps,
                status: isSend ? 'sending' : 'receiving',
              });
              return (
                <div
                  key={`active_${act.transfer_id}`}
                  data-testid={`desk-history-active-${act.transfer_id}`}
                  className="history-active-card"
                  onClick={() => setTab('receiving')}
                >
                  <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, marginBottom: 6 }}>
                    <div style={{ minWidth: 0, flex: 1 }}>
                      <div style={{ fontWeight: 800, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                        {act.file_name}
                      </div>
                      <div style={{ fontSize: 12, color: 'var(--muted)' }}>
                        {isSend ? `正在发送 → ${act.peer_name}` : `正在接收 ← ${act.peer_name}`} · {act.speed_label}
                      </div>
                    </div>
                    <strong style={{ fontSize: 15, color: 'var(--accent)', fontVariantNumeric: 'tabular-nums' }}>
                      {act.progress_pct}%
                    </strong>
                  </div>
                  <div className="notify-progress-track" style={{ height: 8, margin: '4px 0 6px' }}>
                    <div
                      className="notify-progress-fill"
                      style={{ width: `${Math.max(4, act.progress_pct)}%` }}
                    />
                  </div>
                  <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, fontSize: 11, color: '#334155', flexWrap: 'wrap' }}>
                    <span>{formatBytes(doneB)} / {formatBytes(totalB)}</span>
                    <span>{timing.elapsedLabel} · {timing.etaLabel}</span>
                  </div>
                </div>
              );
            })}
            {inProgressRecords.length === 0 && history.length === 0 ? (
              <p style={{ color: 'var(--muted)' }}>暂无历史传输记录</p>
            ) : (
              history.map((item) => {
                const checked = selectedHistoryIds.includes(item.transfer_id);
                const toggleCheck = () =>
                  setSelectedHistoryIds((prev) =>
                    prev.includes(item.transfer_id)
                      ? prev.filter((id) => id !== item.transfer_id)
                      : [...prev, item.transfer_id],
                  );
                return (
                <div
                  key={item.transfer_id}
                  style={{
                    background: checked ? 'var(--bg-band)' : '#fff',
                    padding: 12,
                    borderRadius: 18,
                    marginBottom: 8,
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                    cursor: historySelectMode ? 'pointer' : 'default',
                  }}
                  onClick={historySelectMode ? toggleCheck : undefined}
                >
                  <div style={{ display: 'flex', alignItems: 'center', gap: 10, minWidth: 0, flex: 1 }}>
                    {historySelectMode && (
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={toggleCheck}
                        onClick={(e) => e.stopPropagation()}
                      />
                    )}
                    <div style={{ minWidth: 0, flex: 1 }}>
                      <div style={{ fontWeight: 700, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                        {item.file_name}
                      </div>
                      <div style={{ fontSize: 12, color: 'var(--muted)' }}>
                        {item.peer_name} · {item.direction} · {item.status} · {item.speed_label}
                      </div>
                    </div>
                  </div>
                  {!historySelectMode && (
                    <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                      {item.saved_path && (
                        <>
                          <button
                            type="button"
                            className="pill-btn"
                            style={{ padding: '5px 10px', fontSize: 12 }}
                            onClick={() => void openNativePath(item.saved_path)}
                          >
                            打开
                          </button>
                          <button
                            type="button"
                            className="pill-btn"
                            style={{ padding: '5px 10px', fontSize: 12 }}
                            onClick={() => void revealNativePath(item.saved_path)}
                          >
                            位置
                          </button>
                        </>
                      )}
                      <button
                        type="button"
                        className="pill-btn danger"
                        data-testid={`desk-history-del-${item.transfer_id}`}
                        style={{ padding: '5px 10px', fontSize: 12 }}
                        onClick={() => void deleteHistoryIds([item.transfer_id])}
                      >
                        删除
                      </button>
                    </div>
                  )}
                </div>
                );
              })
            )}
                </>
              );
            })()}
          </div>
        </div>
      )}

      {/* Requirement 2 View: Staged Files List Page */}
      {tab === 'staging' && (
        <div className="desk-scroll-page">
        <div className="soft-card" data-testid="desk-staged-list">
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 14, flexWrap: 'wrap', gap: 10 }}>
            <div>
              <h2 style={{ margin: '0 0 4px' }}>
                待发送文件清单（{stagedFiles.length} 项 · {formatBytes(totalStagedBytes)}）
              </h2>
              <div style={{ fontSize: 13, color: 'var(--muted)' }}>
                可继续新增或删减文件，确认无误后再发起传输
              </div>
            </div>
            <div style={{ display: 'flex', gap: 8 }}>
              <button
                className="pill-btn"
                data-testid="desk-add-more-btn"
                onClick={() => stageFileRef.current?.click()}
              >
                + 继续添加文件
              </button>
              <button className="pill-btn danger" onClick={() => setStagedFiles([])}>
                清空列表
              </button>
            </div>
          </div>

          <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginBottom: 14 }}>
            {rtcState === 'connected' && (
              <button
                className={`pill-btn ${sendMode === 'webrtc' ? 'primary' : ''}`}
                onClick={() => setSendMode('webrtc')}
              >
                发往 WebRTC 对端
              </button>
            )}
            {peers.map((p) => (
              <button
                key={p.peer_id}
                className={`pill-btn ${sendMode === 'lan' && targetPeer === p.peer_id ? 'primary' : ''}`}
                onClick={() => {
                  setSendMode('lan');
                  setTargetPeer(p.peer_id);
                }}
              >
                {p.display_name} ({isPeerTrusted(p) ? '已信任' : '需核对码'})
              </button>
            ))}
          </div>

          {stagedFiles.length === 0 ? (
            <div style={{ padding: 28, textAlign: 'center', color: 'var(--muted)', background: '#fff', borderRadius: 20 }}>
              暂无待发送文件，点击上方「+ 继续添加文件」加入传输队列
            </div>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8, marginBottom: 16 }}>
              {stagedFiles.map((item, idx) => (
                <div
                  key={item.id}
                  data-testid="desk-staged-item"
                  style={{
                    background: '#fff',
                    padding: '12px 16px',
                    borderRadius: 18,
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                  }}
                >
                  <div>
                    <strong>{item.file.name}</strong>
                    <div style={{ fontSize: 12, color: 'var(--muted)' }}>{formatBytes(item.file.size)}</div>
                  </div>
                  <button
                    className="pill-btn danger"
                    data-testid={`desk-remove-staged-${idx}`}
                    style={{ padding: '6px 12px', fontSize: 12 }}
                    onClick={() => setStagedFiles((prev) => prev.filter((x) => x.id !== item.id))}
                  >
                    移除
                  </button>
                </div>
              ))}
            </div>
          )}

          <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 10 }}>
            <button className="pill-btn" onClick={() => setTab('home')}>
              暂不发送并返回
            </button>
            <button
              className="pill-btn primary"
              data-testid="desk-confirm-send-btn"
              disabled={stagedFiles.length === 0 || sendingBusy}
              onClick={() => void confirmSendStaged()}
            >
              {sendingBusy ? (sendProgressText || '正在发送中…') : `确认发送 (${stagedFiles.length})`}
            </button>
          </div>
        </div>
        </div>
      )}

      {/* Requirement 3 View: Live Send & Receive Progress Screen */}
      {tab === 'receiving' && activeReceive && (() => {
        const isSend = activeReceive.direction === 'send';
        const timing = computeTransferTiming({
          startedAtMs: activeReceive.startedAtMs,
          completedAtMs: activeReceive.completedAtMs,
          nowMs: nowTickMs,
          transferredBytes: activeReceive.receivedBytes,
          totalBytes: activeReceive.totalBytes,
          speedMbps: activeReceive.speedMbps,
          status: activeReceive.status,
        });
        const statusHeadline =
          activeReceive.status === 'completed'
            ? `${isSend ? '发送完成' : '接收完成'} · ${activeReceive.speedLabel}`
            : activeReceive.status === 'failed'
              ? `${isSend ? '发送中断' : '接收中断'}`
              : activeReceive.status === 'waiting_accept'
                ? '等待对端确认接收…'
                : activeReceive.speedLabel;
        return (
        <div className="desk-scroll-page">
        <div className="soft-card" data-testid="desk-receive-screen" style={{ background: 'var(--bg-band)' }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 12 }}>
            <div>
              <div style={{ fontSize: 13, color: 'var(--muted)' }}>
                {isSend ? `发送至 ${activeReceive.peerName}` : `来自 ${activeReceive.peerName}`} ·{' '}
                {activeReceive.source === 'webrtc' ? 'WebRTC 端到端通道' : 'LAN 高速直传'}
              </div>
              <h2 style={{ margin: '4px 0' }}>{activeReceive.fileSummary}</h2>
            </div>
            <div style={{ fontSize: 32, fontWeight: 800, color: 'var(--accent)', fontVariantNumeric: 'tabular-nums' }}>
              {activeReceive.progressPct}%
            </div>
          </div>

          <div className="notify-progress-track" style={{ height: 12, marginBottom: 12 }}>
            <div
              className="notify-progress-fill"
              style={{ width: `${Math.max(3, activeReceive.progressPct)}%` }}
            />
          </div>

          <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 14, color: 'var(--muted)', marginBottom: 8, flexWrap: 'wrap', gap: 8 }}>
            <span>
              {formatBytes(activeReceive.receivedBytes)} / {formatBytes(activeReceive.totalBytes)}
            </span>
            <span style={{ fontWeight: 700, color: 'var(--accent)' }}>
              {statusHeadline}
            </span>
          </div>

          <div
            data-testid="desk-transfer-timing"
            style={{
              display: 'flex',
              justifyContent: 'space-between',
              fontSize: 13,
              color: '#334155',
              background: 'rgba(255,255,255,0.68)',
              padding: '8px 12px',
              borderRadius: 12,
              marginBottom: 18,
              flexWrap: 'wrap',
              gap: 8,
            }}
          >
            <span>{timing.elapsedLabel}</span>
            <strong style={{ color: 'var(--ink)' }}>{timing.etaLabel}</strong>
          </div>

          <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap' }}>
            <button className="pill-btn" onClick={() => setTab('home')}>
              {activeReceive.status === 'completed' || activeReceive.status === 'failed'
                ? '返回主页'
                : isSend
                  ? '返回主页（后台继续发送）'
                  : '返回主页（后台继续接收）'}
            </button>
            {(activeReceive.status === 'sending' ||
              activeReceive.status === 'receiving' ||
              activeReceive.status === 'waiting_accept') && (
              <button
                type="button"
                className="pill-btn danger"
                data-testid="desk-cancel-transfer-btn"
                onClick={() => void cancelActiveTransfer()}
              >
                {isSend ? '取消发送' : '停止接收'}
              </button>
            )}
            {(activeReceive.status === 'completed' || activeReceive.status === 'failed') && (
              <button
                type="button"
                className="pill-btn"
                onClick={() => {
                  setActiveReceive(null);
                  setTab('home');
                }}
              >
                关闭记录
              </button>
            )}
            {activeReceive.savedPath && (
              <button
                type="button"
                className="pill-btn primary"
                onClick={() => void revealNativePath(activeReceive.savedPath)}
              >
                定位所在目录
              </button>
            )}
          </div>
        </div>
        </div>
        );
      })()}

      {tab === 'qr' && (
        <div className="desk-scroll-page">
        <div style={{ maxWidth: 820, margin: '0 auto' }}>
          <div className="soft-card">
            <h3 style={{ marginTop: 0 }}>1. 扫码或分享加密配对链接</h3>
            <div className="qr-pairing-layout">
              {qrUrl ? (
                <div className="qr-code-frame">
                  <img
                    src={qrUrl}
                    alt="Pairing QR"
                    title="点击放大二维码"
                    onClick={() => setQrZoomUrl(qrUrl)}
                    style={{ width: 232, height: 232, display: 'block', cursor: 'zoom-in', borderRadius: 12 }}
                  />
                  <span style={{ fontSize: 11, fontWeight: 700, color: 'var(--accent)' }}>
                    全路径加密配对码 · 点击放大
                  </span>
                </div>
              ) : (
                <button
                  className="pill-btn primary"
                  disabled={generatingQr}
                  onClick={() => void generateQr()}
                >
                  {generatingQr ? '正在封装加密网络通道…' : '生成安全配对二维码'}
                </button>
              )}
              <div style={{ flex: 1, minWidth: 260 }}>
                <div className="origin-picker-card" data-testid="desk-encrypted-qr-info">
                  <div className="origin-picker-header">
                    <span style={{ fontSize: 13, fontWeight: 800 }}>多网络地址端到端加密封装</span>
                    <span
                      className="origin-tag lan"
                      style={{ fontSize: 11, padding: '3px 10px' }}
                    >
                      {generatingQr
                        ? '采集通道中…'
                        : qrBundleMeta
                          ? `已加密 ${qrBundleMeta.endpointCount} 条网络路径`
                          : 'ChaCha20-Poly1305'}
                    </span>
                  </div>
                  <div className="origin-hint-box" style={{ marginTop: 8 }}>
                    {generatingQr
                      ? '正在自动收集本机全部局域网接口与公网出口（STUN + API 自动兜底）并加密写入二维码…'
                      : qrBundleMeta
                        ? `已自动汇集本机全部可用地址（共 ${qrBundleMeta.endpointCount} 条通道${qrBundleMeta.hasPublic ? '，含局域网与公网出口' : '，含局域网直连通道'}）并完成加密。手机端扫码后将自动解密并逐个测试连通性，无需手动选择 IP。`
                        : '二维码自动汇集并加密全部本地与公网连接路径，不会明文暴露本机 IP，扫码端将自动解密并逐个测速直连。'}
                  </div>

                  {!generatingQr && qrBundleMeta && (!qrBundleMeta.hasPublic || qrBundleMeta.publicIpAutoFailed) && !qrBundleMeta.manualPublicIp && (
                    <div
                      className="origin-hint-box warn"
                      data-testid="desk-public-ip-fail-prompt"
                      style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}
                    >
                      <span>公网 IP 获取失败，当前二维码仅包含局域网地址。是否需要手动设置（支持 IPv4 / IPv6）？</span>
                      <button
                        type="button"
                        className="pill-btn primary"
                        data-testid="desk-open-manual-ip-btn"
                        style={{ padding: '5px 12px', fontSize: 12 }}
                        onClick={() => {
                          setManualPublicIpInput('');
                          setShowManualPublicIpModal(true);
                        }}
                      >
                        手动设置
                      </button>
                    </div>
                  )}

                  {!generatingQr && qrBundleMeta?.manualPublicIp && (
                    <div
                      className="origin-hint-box"
                      data-testid="desk-manual-public-ip-active"
                      style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10, flexWrap: 'wrap', background: '#ecfdf5', color: '#065f46' }}
                    >
                      <span>已手动设置公网 IP：<code>{qrBundleMeta.manualPublicIp}</code></span>
                      <div style={{ display: 'flex', gap: 6 }}>
                        <button
                          type="button"
                          className="pill-btn"
                          style={{ padding: '4px 10px', fontSize: 12 }}
                          onClick={() => {
                            setManualPublicIpInput(qrBundleMeta.manualPublicIp || '');
                            setShowManualPublicIpModal(true);
                          }}
                        >
                          修改
                        </button>
                        <button
                          type="button"
                          className="pill-btn danger"
                          style={{ padding: '4px 10px', fontSize: 12 }}
                          onClick={() => void saveManualPublicIp(true)}
                        >
                          清除
                        </button>
                      </div>
                    </div>
                  )}
                </div>

                {pairingUrl && (
                  <div
                    data-testid="desk-pairing-url"
                    className="selectable-text"
                    style={{
                      fontSize: 12,
                      background: '#fff',
                      padding: 10,
                      borderRadius: 12,
                      wordBreak: 'break-all',
                      marginBottom: 10,
                    }}
                  >
                    {pairingUrl}
                  </div>
                )}
                <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
                  <button
                    className="pill-btn primary"
                    disabled={generatingQr}
                    onClick={() => void generateQr()}
                  >
                    {generatingQr ? '生成中…' : '重新生成二维码'}
                  </button>
                  <button
                    type="button"
                    className="pill-btn"
                    data-testid="desk-manual-ip-toolbar-btn"
                    onClick={() => {
                      setManualPublicIpInput(qrBundleMeta?.manualPublicIp || '');
                      setShowManualPublicIpModal(true);
                    }}
                  >
                    手动设置公网 IP
                  </button>
                  {pairingUrl && (
                    <button
                      type="button"
                      className="pill-btn"
                      onClick={() => {
                        void navigator.clipboard?.writeText(pairingUrl);
                        setToast('已复制加密配对链接');
                      }}
                    >
                      复制加密链接
                    </button>
                  )}
                  {qrUrl && (
                    <button
                      type="button"
                      className="pill-btn danger"
                      data-testid="desk-qr-stop-btn"
                      onClick={stopQrListening}
                    >
                      关闭监听
                    </button>
                  )}
                </div>
              </div>
            </div>

            <h3 style={{ marginTop: 18 }}>2. 接入外部配对链接、网页离线码或手动输入 IP 地址</h3>
            <input
              className="desk-input"
              data-testid="desk-join-input"
              disabled={joiningExternal}
              value={externalUrl}
              onChange={(e) => setExternalUrl(e.target.value)}
              placeholder="粘贴配对链接 (whoosh://... / http://...?r=...)、网页离线码 (w1|...) 或输入 IP"
              style={{ marginBottom: 10 }}
            />
            {offlineAnswerCode && (
              <div
                className="origin-hint-box"
                data-testid="desk-offline-answer-box"
                style={{ marginTop: 12, display: 'flex', gap: 14, alignItems: 'center', flexWrap: 'wrap' }}
              >
                {offlineAnswerQrUrl && (
                  <img
                    src={offlineAnswerQrUrl}
                    alt="Offline Answer QR"
                    title="点击放大应答二维码"
                    onClick={() => setQrZoomUrl(offlineAnswerQrUrl)}
                    style={{ width: 168, height: 168, borderRadius: 12, background: '#fff', cursor: 'zoom-in' }}
                  />
                )}
                <div style={{ flex: 1, minWidth: 220 }}>
                  <div style={{ fontWeight: 700, marginBottom: 6 }}>
                    已生成网页离线应答码（在网页端扫码或粘贴导入即可建立直连）
                  </div>
                  <div
                    style={{
                      fontSize: 11,
                      background: '#fff',
                      padding: 8,
                      borderRadius: 10,
                      wordBreak: 'break-all',
                      marginBottom: 8,
                    }}
                  >
                    {offlineAnswerCode}
                  </div>
                  <div style={{ display: 'flex', gap: 8 }}>
                    <button
                      type="button"
                      className="pill-btn primary"
                      onClick={() => {
                        void navigator.clipboard?.writeText(offlineAnswerCode);
                        setToast('已复制离线应答码');
                      }}
                    >
                      复制应答码
                    </button>
                    <button
                      type="button"
                      className="pill-btn"
                      onClick={() => {
                        setOfflineAnswerCode('');
                        setOfflineAnswerQrUrl('');
                      }}
                    >
                      收起
                    </button>
                  </div>
                </div>
              </div>
            )}
            <button
              className="pill-btn primary"
              data-testid="desk-join-btn"
              disabled={joiningExternal}
              onClick={() => void joinExternalUrl()}
            >
              {joiningExternal ? (
                <>
                  <span className="inline-spinner" aria-hidden="true" />
                  <span>正在解密或探测设备地址…</span>
                </>
              ) : (
                '解密 / 探测并连接'
              )}
            </button>
            {joiningExternal && (
              <div
                className="origin-hint-box"
                data-testid="desk-join-loading"
                style={{ display: 'flex', alignItems: 'center', gap: 8, marginTop: 10 }}
              >
                <span className="inline-spinner" aria-hidden="true" style={{ color: 'var(--accent)', marginRight: 0 }} />
                <span>正在解密配对链接或探测手动 IP 地址，请稍候…</span>
              </div>
            )}
          </div>
        </div>
        </div>
      )}

      {tab === 'kvm' && (() => {
        const selectedPeer = kvmEligiblePeers.find((p) => p.peer_id === kvmSelectedPeerId) || null;
        const activePlacement: KvmPlacement = kvmSession?.placement || kvmPlacement;
        const isVertical = activePlacement === 'top' || activePlacement === 'bottom';
        const controlledFirst = activePlacement === 'left' || activePlacement === 'top';
        const isController = kvmSession?.role === 'controller';

        return (
        <div className="desk-scroll-page" data-testid="desk-kvm-screen">
          {/* 1. Service Header Card */}
          <div className="soft-card" style={{ marginBottom: 14 }}>
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12, flexWrap: 'wrap' }}>
              <div>
                <h3 style={{ margin: '0 0 4px' }}>跨屏键鼠接力服务</h3>
                <div style={{ fontSize: 12, color: 'var(--muted)' }}>
                  本机逻辑分辨率：{kvmLocalScreen.width} × {kvmLocalScreen.height}
                  {kvmServiceEnabled && kvmUdpPort > 0 && (
                    <> · UDP 接力端口：<code>{kvmUdpPort}</code></>
                  )}
                  {' · '}紧急断开快捷键：<code>Ctrl+Alt+Shift+Esc</code>
                </div>
              </div>
              <button
                type="button"
                data-testid="desk-kvm-service-toggle"
                className={`usb-switch-pill ${kvmServiceEnabled ? 'active' : ''}`}
                onClick={() => void toggleKvmService()}
              >
                <span>{kvmServiceEnabled ? '跨屏服务已开启' : '开启跨屏服务'}</span>
                <span className="usb-switch-track">
                  <span className="usb-switch-thumb" />
                </span>
              </button>
            </div>

            {(!kvmAccessibilityGranted || kvmEngineState === 'permission_denied') && (
              <div className="origin-hint-box warn" style={{ marginTop: 12, display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                <span>
                  提示：当前应用尚未获得 macOS「辅助功能 (Accessibility)」系统权限，跨屏边缘自动滑入与远程键鼠注入需要该权限。
                </span>
                <button
                  type="button"
                  className="pill-btn primary"
                  style={{ padding: '6px 12px', fontSize: 12 }}
                  onClick={() => void openAccessibilitySettings()}
                >
                  前往系统设置开启辅助功能权限
                </button>
              </div>
            )}

            {!kvmServiceEnabled && (
              <div style={{ marginTop: 14, background: '#fff', borderRadius: 18, padding: 16 }}>
                <div style={{ fontWeight: 700, fontSize: 14, marginBottom: 6 }}>使用流程</div>
                <ol style={{ margin: '0 0 14px', paddingLeft: 20, fontSize: 13, color: 'var(--muted)', lineHeight: 1.7 }}>
                  <li>先在本机与目标设备分别点击开启跨屏服务；</li>
                  <li>查看局域网内可跨屏的桌面设备与实时延迟测速；</li>
                  <li>选择目标设备并设置屏幕相对方位编排，点击「开始跨屏」；</li>
                  <li>待目标设备确认接受编排后，直接将鼠标移向对应屏幕边缘即可无缝滑入控制。</li>
                </ol>
                <button
                  type="button"
                  className="pill-btn primary"
                  data-testid="desk-kvm-start-service-btn"
                  onClick={() => void toggleKvmService(true)}
                >
                  开启跨屏服务
                </button>
              </div>
            )}
          </div>

          {/* 2. Active Cross-Screen Session Card */}
          {kvmServiceEnabled && kvmSession?.status === 'active' && (() => {
            const controllerName = isController ? `${deviceName || '本机'} (本机)` : kvmSession.peer_name;
            const controlledName = isController ? kvmSession.peer_name : `${deviceName || '本机'} (本机)`;
            const controllerBox = (
              <div className="kvm-screen-box controller">
                <strong style={{ fontSize: 14 }}>{controllerName}</strong>
                <span style={{ fontSize: 12, color: 'var(--muted)' }}>
                  主控端{isController ? ` · ${kvmLocalScreen.width}×${kvmLocalScreen.height}` : ''}
                </span>
              </div>
            );
            const controlledBox = (
              <div className="kvm-screen-box controlled">
                <strong style={{ fontSize: 14 }}>{controlledName}</strong>
                <span style={{ fontSize: 12, color: 'var(--muted)' }}>
                  被控端{!isController ? ` · ${kvmLocalScreen.width}×${kvmLocalScreen.height}` : ''}
                </span>
              </div>
            );
            return (
            <div className="soft-card" style={{ marginBottom: 14 }} data-testid="desk-kvm-active-session">
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12, flexWrap: 'wrap', marginBottom: 12 }}>
                <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                  <span className="kvm-latency-badge fast">
                    {isController ? '主控端运行中' : '被控端运行中'}
                  </span>
                  <strong style={{ fontSize: 16 }}>
                    正在与 {kvmSession.peer_name} 跨屏协同
                  </strong>
                  {kvmSession.latency_ms != null && (
                    <span className="kvm-latency-badge medium">{kvmSession.latency_ms} ms</span>
                  )}
                  {kvmTrustedPeers.includes(kvmSession.peer_id) && (
                    <>
                      <span className="kvm-latency-badge fast" data-testid="desk-kvm-trusted-badge">
                        已信任免确认
                      </span>
                      <button
                        type="button"
                        className="pill-btn"
                        data-testid="desk-kvm-revoke-trust-btn"
                        style={{ padding: '4px 10px', fontSize: 11 }}
                        onClick={() => void setKvmPeerTrusted(kvmSession.peer_id, false)}
                      >
                        取消免确认
                      </button>
                    </>
                  )}
                </div>
                <button
                  type="button"
                  className="pill-btn danger"
                  data-testid="desk-kvm-stop-session-btn"
                  onClick={() => void stopKvmSession('用户手动断开跨屏')}
                >
                  断开跨屏
                </button>
              </div>

              <div className={`kvm-canvas ${isVertical ? 'vertical' : ''}`} style={{ minHeight: 160, marginBottom: 14 }}>
                {controlledFirst ? (
                  <>
                    {controlledBox}
                    <span className="kvm-edge-connector">被控端在{placementTextMap[activePlacement]}</span>
                    {controllerBox}
                  </>
                ) : (
                  <>
                    {controllerBox}
                    <span className="kvm-edge-connector">被控端在{placementTextMap[activePlacement]}</span>
                    {controlledBox}
                  </>
                )}
              </div>

              {isController ? (
                <>
                  <div
                    style={{
                      background: kvmEngineState === 'remote_active' ? '#dcfce7' : kvmEngineState === 'permission_denied' ? '#fef3c7' : '#eff6ff',
                      border: `1px solid ${kvmEngineState === 'remote_active' ? '#86efac' : kvmEngineState === 'permission_denied' ? '#fcd34d' : '#bfdbfe'}`,
                      color: kvmEngineState === 'remote_active' ? '#166534' : kvmEngineState === 'permission_denied' ? '#78350f' : '#1e3a8a',
                      borderRadius: 14,
                      padding: '10px 14px',
                      marginBottom: 12,
                      fontSize: 13,
                      fontWeight: 700,
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      gap: 10,
                      flexWrap: 'wrap',
                    }}
                  >
                    <span>
                      {kvmEngineState === 'remote_active'
                        ? `光标当前位于 ${kvmSession.peer_name} 屏幕上（向${oppositePlacementTextMap[activePlacement]}滑回或按 Ctrl+Alt+Shift+Esc 返回本机）`
                        : kvmEngineState === 'permission_denied'
                          ? '系统级边缘接力未生效：请先授予 macOS 辅助功能权限（仍可使用下方手动操控板）'
                          : kvmEngineState === 'running_mouse_only'
                            ? `鼠标边缘跨屏已就绪（如需键盘同步请在系统设置 → 输入监控勾选 whoosh!）：直接将鼠标移向「${placementTextMap[activePlacement]}」边缘即可滑入 ${kvmSession.peer_name}（支持 Finder 拖文件跨屏传输 · 已发送 ${kvmTxPackets} 包）`
                            : `系统级无缝跨屏已就绪：直接将鼠标或 Finder 文件拖向「${placementTextMap[activePlacement]}」边缘即可滑入/传至 ${kvmSession.peer_name}桌面（已发送 ${kvmTxPackets} 包）`}
                    </span>
                  </div>

                  <div
                    ref={kvmPadRef}
                    tabIndex={0}
                    data-testid="desk-kvm-control-pad"
                    className={`kvm-control-pad ${kvmPointerLocked ? 'locked' : ''}`}
                    onClick={() => {
                      kvmPadRef.current?.focus();
                      if (document.pointerLockElement !== kvmPadRef.current) {
                        kvmPadRef.current?.requestPointerLock?.();
                      }
                    }}
                    onContextMenu={(e) => e.preventDefault()}
                    onMouseMove={(e) => {
                      let dx = Math.round(e.movementX || 0);
                      let dy = Math.round(e.movementY || 0);
                      if (!kvmPointerLocked) {
                        if (e.buttons === 0) {
                          kvmLastMouseRef.current = null;
                          return;
                        }
                        if (dx === 0 && dy === 0 && kvmLastMouseRef.current) {
                          dx = Math.round(e.clientX - kvmLastMouseRef.current.x);
                          dy = Math.round(e.clientY - kvmLastMouseRef.current.y);
                        }
                        kvmLastMouseRef.current = { x: e.clientX, y: e.clientY };
                      }
                      if (dx !== 0 || dy !== 0) {
                        sendKvmInputEvent({ kind: 1, dx, dy });
                      }
                    }}
                    onMouseDown={(e) => {
                      kvmLastMouseRef.current = { x: e.clientX, y: e.clientY };
                      if (!kvmPointerLocked && e.button !== 0) return;
                      const kind = e.button === 2 ? 5 : e.button === 1 ? 6 : 4;
                      sendKvmInputEvent({ kind, modifiers: 1 });
                    }}
                    onMouseUp={(e) => {
                      kvmLastMouseRef.current = null;
                      if (!kvmPointerLocked && e.button !== 0) return;
                      const kind = e.button === 2 ? 5 : e.button === 1 ? 6 : 4;
                      sendKvmInputEvent({ kind, modifiers: 2 });
                    }}
                    onWheel={(e) => {
                      if (!kvmPointerLocked) return;
                      const wheel = Math.round(-e.deltaY);
                      if (wheel !== 0) {
                        sendKvmInputEvent({ kind: 2, wheel });
                      }
                    }}
                    onKeyDown={(e) => {
                      if (e.ctrlKey && e.altKey && e.shiftKey && e.key === 'Escape') return;
                      if (!kvmPointerLocked) return;
                      const keycode = mapWebCodeToMacKeycode(e.code);
                      if (keycode != null) {
                        e.preventDefault();
                        const modifiers =
                          (e.shiftKey ? 1 : 0) |
                          (e.ctrlKey ? 2 : 0) |
                          (e.altKey ? 4 : 0) |
                          (e.metaKey ? 8 : 0);
                        sendKvmInputEvent({ kind: 7, keycode, modifiers });
                      }
                    }}
                    onKeyUp={(e) => {
                      if (!kvmPointerLocked) return;
                      const keycode = mapWebCodeToMacKeycode(e.code);
                      if (keycode != null) {
                        e.preventDefault();
                        const modifiers =
                          (e.shiftKey ? 1 : 0) |
                          (e.ctrlKey ? 2 : 0) |
                          (e.altKey ? 4 : 0) |
                          (e.metaKey ? 8 : 0);
                        sendKvmInputEvent({ kind: 8, keycode, modifiers });
                      }
                    }}
                  >
                    <div style={{ fontWeight: 800, fontSize: 14, marginBottom: 4 }}>
                      {kvmPointerLocked
                        ? `已锁定窗口光标并实时接力至 ${kvmSession.peer_name}`
                        : `备选：窗口内手动操控板（点击进入操控，发送至 ${kvmSession.peer_name}）`}
                    </div>
                    <div style={{ fontSize: 12, opacity: 0.85 }}>
                      {kvmPointerLocked
                        ? `按 Esc 退出窗口锁定 · 已发送 ${kvmTxPackets} 个实时键鼠指令`
                        : `支持鼠标移动、点击、滚轮与键盘同步 · 已发送 ${kvmTxPackets} 个指令`}
                    </div>
                  </div>
                </>
              ) : (
                <div style={{ background: '#fff', borderRadius: 16, padding: 14, display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10 }}>
                  <div>
                    <div style={{ fontWeight: 700, fontSize: 14 }}>正在接收来自 {kvmSession.peer_name} 的跨屏操作</div>
                    <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>
                      本机位于主控端「{placementTextMap[activePlacement]}」（光标向{oppositePlacementTextMap[activePlacement]}滑出可返回主控端）· 已执行 {kvmRxPackets} 个键鼠指令
                    </div>
                  </div>
                  <span className="kvm-latency-badge fast">实时接管中</span>
                </div>
              )}
            </div>
            );
          })()}

          {/* 3. Eligible Peers & Latency Card */}
          {kvmServiceEnabled && kvmSession?.status !== 'active' && (
            <div className="soft-card" style={{ marginBottom: 14 }}>
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10, marginBottom: 12, flexWrap: 'wrap' }}>
                <div>
                  <h3 style={{ margin: 0 }}>可跨屏设备与实时延迟 ({kvmEligiblePeers.length})</h3>
                  <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>
                    仅显示支持跨屏键鼠接力的桌面设备（已自动过滤手机端）
                  </div>
                </div>
                <button
                  type="button"
                  className="pill-btn"
                  data-testid="desk-kvm-probe-btn"
                  disabled={kvmProbing}
                  onClick={() => void probeKvmPeersNow()}
                >
                  {kvmProbing ? '测速中…' : '刷新测速'}
                </button>
              </div>

              {kvmEligiblePeers.length === 0 ? (
                <div style={{ background: '#fff', borderRadius: 16, padding: 18, textAlign: 'center', color: 'var(--muted)', fontSize: 13 }}>
                  暂未发现同局域网桌面设备。请确认另一台电脑已打开 whoosh! 桌面端并处于同一局域网或 USB 隧道。
                </div>
              ) : (
                <div className="kvm-peer-grid">
                  {kvmEligiblePeers.map((peer) => {
                    const lat = formatLatencyBadge(peer);
                    const isSelected = peer.peer_id === kvmSelectedPeerId;
                    const displayTitle = peer.remark?.trim() || peer.display_name;
                    return (
                      <button
                        key={peer.peer_id}
                        type="button"
                        data-testid={`desk-kvm-peer-${peer.peer_id}`}
                        className={`kvm-peer-card ${isSelected ? 'selected' : ''}`}
                        onClick={() => setKvmSelectedPeerId(peer.peer_id)}
                      >
                        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, width: '100%' }}>
                          <strong style={{ fontSize: 14, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                            {displayTitle}
                          </strong>
                          <span className={`kvm-latency-badge ${lat.cls}`}>{lat.label}</span>
                        </div>
                        <div style={{ fontSize: 12, color: 'var(--muted)', display: 'flex', justifyContent: 'space-between', gap: 8, width: '100%' }}>
                          <span>{peer.ip_addr}:{peer.tcp_port}</span>
                          <span>{peer.screen_width} × {peer.screen_height}</span>
                        </div>
                        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', width: '100%' }}>
                          <span
                            style={{
                              fontSize: 11,
                              fontWeight: 700,
                              color: peer.kvm_service_enabled ? '#15803d' : '#b45309',
                            }}
                          >
                            {peer.kvm_service_enabled ? '跨屏就绪' : '对方未开启跨屏服务'}
                            {(peer.kvm_trusted || kvmTrustedPeers.includes(peer.peer_id)) ? ' · 已信任免确认' : ''}
                          </span>
                          {isSelected && (
                            <span style={{ fontSize: 11, fontWeight: 800, color: 'var(--accent)' }}>已选择</span>
                          )}
                        </div>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          )}

          {/* 4. 2D Arrangement & Start Card */}
          {kvmServiceEnabled && kvmSession?.status !== 'active' && (
            <div className="soft-card">
              <h3 style={{ margin: '0 0 10px' }}>2D 屏幕编排与发起连接</h3>
              {!selectedPeer ? (
                <div style={{ background: '#fff', borderRadius: 16, padding: 18, color: 'var(--muted)', fontSize: 13 }}>
                  请在上方列表中点击选择一台目标设备，然后设置两块屏幕的相对摆放方位并开始跨屏。
                </div>
              ) : (
                <>
                  <div className="kvm-placement-bar">
                    {(['left', 'right', 'top', 'bottom'] as KvmPlacement[]).map((dir) => (
                      <button
                        key={dir}
                        type="button"
                        data-testid={`desk-kvm-place-${dir}`}
                        className={`pill-btn ${kvmPlacement === dir ? 'primary' : ''}`}
                        onClick={() => setKvmPlacement(dir)}
                      >
                        目标在{placementTextMap[dir]}
                      </button>
                    ))}
                  </div>

                  <div className={`kvm-canvas ${isVertical ? 'vertical' : ''}`} style={{ marginBottom: 14 }}>
                    {controlledFirst ? (
                      <>
                        <div className="kvm-screen-box controlled">
                          <strong style={{ fontSize: 14 }}>{selectedPeer.remark?.trim() || selectedPeer.display_name}</strong>
                          <span style={{ fontSize: 12, color: 'var(--muted)' }}>
                            目标设备 · {selectedPeer.screen_width}×{selectedPeer.screen_height}
                          </span>
                        </div>
                        <span className="kvm-edge-connector">目标在{placementTextMap[kvmPlacement]}</span>
                        <div className="kvm-screen-box controller">
                          <strong style={{ fontSize: 14 }}>{deviceName || '本机'}</strong>
                          <span style={{ fontSize: 12, color: 'var(--muted)' }}>
                            本机主控 · {kvmLocalScreen.width}×{kvmLocalScreen.height}
                          </span>
                        </div>
                      </>
                    ) : (
                      <>
                        <div className="kvm-screen-box controller">
                          <strong style={{ fontSize: 14 }}>{deviceName || '本机'}</strong>
                          <span style={{ fontSize: 12, color: 'var(--muted)' }}>
                            本机主控 · {kvmLocalScreen.width}×{kvmLocalScreen.height}
                          </span>
                        </div>
                        <span className="kvm-edge-connector">目标在{placementTextMap[kvmPlacement]}</span>
                        <div className="kvm-screen-box controlled">
                          <strong style={{ fontSize: 14 }}>{selectedPeer.remark?.trim() || selectedPeer.display_name}</strong>
                          <span style={{ fontSize: 12, color: 'var(--muted)' }}>
                            目标设备 · {selectedPeer.screen_width}×{selectedPeer.screen_height}
                          </span>
                        </div>
                      </>
                    )}
                  </div>

                  <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12, flexWrap: 'wrap', marginBottom: 14 }}>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                      <span style={{ fontSize: 12, color: 'var(--muted)', fontWeight: 700 }}>防误触边缘阈值：</span>
                      {[0, 80, 120, 200].map((ms) => (
                        <button
                          key={ms}
                          type="button"
                          className={`origin-chip ${kvmEdgeDebounceMs === ms ? 'active' : ''}`}
                          onClick={() => setKvmEdgeDebounceMs(ms)}
                        >
                          {ms === 0 ? '0 ms (即时)' : `${ms} ms`}
                        </button>
                      ))}
                    </div>
                    <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 13, fontWeight: 700, cursor: 'pointer' }}>
                      <input
                        type="checkbox"
                        checked={kvmClipboardSync}
                        onChange={(e) => setKvmClipboardSync(e.target.checked)}
                      />
                      同步跨屏剪贴板
                    </label>
                  </div>

                  {kvmSession?.status === 'pending_outgoing' ? (
                    <div
                      data-testid="desk-kvm-pending-outgoing"
                      style={{
                        background: '#eff6ff',
                        border: '1px solid #bfdbfe',
                        borderRadius: 16,
                        padding: '12px 14px',
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        gap: 10,
                        flexWrap: 'wrap',
                      }}
                    >
                      <div style={{ fontSize: 13, fontWeight: 700, color: '#1e3a8a' }}>
                        正在等待「{kvmSession.peer_name}」确认接受编排…（对方点击接受后将自动开始跨屏）
                      </div>
                      <button
                        type="button"
                        className="pill-btn danger"
                        data-testid="desk-kvm-cancel-request-btn"
                        onClick={() => void stopKvmSession('主控端取消了跨屏请求')}
                      >
                        取消请求
                      </button>
                    </div>
                  ) : (
                    <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12, flexWrap: 'wrap' }}>
                      <div style={{ fontSize: 12, color: kvmSession?.status === 'rejected' ? '#b91c1c' : 'var(--muted)' }}>
                        {kvmSession?.status === 'rejected'
                          ? `上次请求未通过：${kvmSession.last_error || '对方拒绝了跨屏编排'}`
                          : selectedPeer.kvm_service_enabled
                            ? '点击「开始跨屏」后，目标设备需弹窗确认是否接受此编排。'
                            : '请先在目标设备开启跨屏服务，再点击开始跨屏。'}
                      </div>
                      <button
                        type="button"
                        className="pill-btn primary"
                        data-testid="desk-kvm-start-btn"
                        disabled={!selectedPeer.kvm_service_enabled}
                        onClick={() => void startKvmArrangeRequest()}
                      >
                        开始跨屏
                      </button>
                    </div>
                  )}
                </>
              )}
            </div>
          )}
        </div>
        );
      })()}

      {tab === 'chat' && (
        <div className="chat-layout" data-testid="desk-chat-screen">
          <aside className="chat-sidebar">
            <div
              style={{
                background: '#fff',
                borderRadius: 18,
                padding: 10,
                display: 'flex',
                alignItems: 'center',
                gap: 10,
                marginBottom: 10,
              }}
            >
              <span className="avatar-circle" style={{ background: chatProfile.avatar_color }}>
                <img className="avatar-img" src={resolveAvatarSrc(chatProfile.avatar)} alt={chatProfile.nickname} />
              </span>
              <div style={{ flex: 1, minWidth: 0 }}>
                <div style={{ fontWeight: 800, fontSize: 14, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                  {chatProfile.nickname}
                </div>
                <div style={{ fontSize: 11, color: '#16a34a', fontWeight: 700, display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                  <SvgLock size={12} />
                  <span>端到端加密聊天身份</span>
                </div>
              </div>
              <button
                type="button"
                className="pill-btn"
                style={{ padding: '5px 10px', fontSize: 12 }}
                onClick={() => {
                  setProfileNickInput(chatProfile.nickname);
                  setProfileAvatarInput(chatProfile.avatar);
                  setProfileColorInput(chatProfile.avatar_color);
                  setShowProfileModal(true);
                }}
              >
                改名/头像
              </button>
            </div>

            <div style={{ display: 'flex', gap: 6 }}>
              <button
                type="button"
                className="pill-btn primary"
                style={{ flex: 1, padding: '8px 10px', fontSize: 12 }}
                onClick={() => setShowNewDirectModal(true)}
              >
                + 单人聊天
              </button>
              <button
                type="button"
                className="pill-btn"
                style={{ flex: 1, padding: '8px 10px', fontSize: 12, background: 'var(--bg-band)', color: 'var(--accent)' }}
                onClick={() => {
                  setGroupTitleInput('');
                  setGroupMemberSelection([]);
                  setShowNewGroupModal(true);
                }}
              >
                + 聊天组
              </button>
            </div>

            <div className="chat-conv-list">
              {chatConversations.length === 0 ? (
                <div style={{ textAlign: 'center', color: 'var(--muted)', fontSize: 13, padding: 24 }}>
                  暂无会话，点击上方发起单人加密聊天或组建多人聊天组
                </div>
              ) : (
                chatConversations.map((c) => {
                  const convMsgs = chatMessages.filter((m) => m.chat_id === c.chat_id);
                  const last = convMsgs[convMsgs.length - 1];
                  const lastPreview = !last
                    ? `${c.members.length} 名成员 · 已加密`
                    : last.burned
                      ? '[消息已阅后自焚]'
                      : last.burn_after_read && !last.outgoing && !last.revealed_at_ms
                        ? '[阅后自焚加密消息]'
                        : last.attachment && (!last.text || last.text === `[文件] ${last.attachment.file_name}`)
                          ? `[文件] ${last.attachment.file_name}`
                          : last.text;
                  const swipedOpen = swipedChatId === c.chat_id;
                  const deleteConv = async () => {
                    await fetch(`${API_BASE}/ipc/chat.delete_conversation`, {
                      method: 'POST',
                      headers: { 'Content-Type': 'application/json' },
                      body: JSON.stringify({ chat_id: c.chat_id }),
                    });
                    if (swipedChatId === c.chat_id) setSwipedChatId('');
                    if (activeChatId === c.chat_id) {
                      setActiveChatId('');
                      setShowChatRoomMenu(false);
                    }
                    await loadAll();
                  };
                  return (
                    <div
                      key={c.chat_id}
                      className="chat-conv-swipe-row"
                      onWheel={(e) => {
                        if (Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
                          if (e.deltaX > 18) setSwipedChatId(c.chat_id);
                          else if (e.deltaX < -18 && swipedChatId === c.chat_id) setSwipedChatId('');
                        }
                      }}
                      onPointerDown={(e) => {
                        swipeStartXRef.current[c.chat_id] = e.clientX;
                      }}
                      onPointerUp={(e) => {
                        const startX = swipeStartXRef.current[c.chat_id];
                        delete swipeStartXRef.current[c.chat_id];
                        if (typeof startX === 'number') {
                          const dx = e.clientX - startX;
                          if (dx < -36) setSwipedChatId(c.chat_id);
                          else if (dx > 24 && swipedChatId === c.chat_id) setSwipedChatId('');
                        }
                      }}
                    >
                      <button
                        type="button"
                        className="chat-conv-swipe-del"
                        data-testid={`desk-chat-del-${c.chat_id}`}
                        onClick={() => void deleteConv()}
                      >
                        删除
                      </button>
                      <div
                        className="chat-conv-swipe-fg"
                        style={{ transform: swipedOpen ? 'translateX(-78px)' : 'translateX(0)' }}
                      >
                        <button
                          type="button"
                          className={`chat-conv-item ${activeChatId === c.chat_id ? 'active' : ''}`}
                          onClick={async () => {
                            if (swipedOpen) {
                              setSwipedChatId('');
                              return;
                            }
                            setActiveChatId(c.chat_id);
                            setShowChatRoomMenu(false);
                            setShowEmojiPicker(false);
                            await fetch(`${API_BASE}/ipc/chat.mark_read`, {
                              method: 'POST',
                              headers: { 'Content-Type': 'application/json' },
                              body: JSON.stringify({ chat_id: c.chat_id }),
                            });
                            await loadAll();
                          }}
                        >
                          <span
                            className="avatar-circle"
                            style={{
                              width: 34,
                              height: 34,
                              background: c.chat_type === 'group' ? 'var(--bg-band)' : '#e2e8f0',
                              color: c.chat_type === 'group' ? 'var(--accent)' : 'var(--ink)',
                            }}
                          >
                            {c.chat_type === 'group' ? <SvgGroup size={17} /> : <SvgChat size={17} />}
                          </span>
                          <div style={{ flex: 1, minWidth: 0 }}>
                            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                              <strong style={{ fontSize: 13, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                {c.title}
                              </strong>
                              {c.unread_count > 0 && <span className="unread-badge">{c.unread_count}</span>}
                            </div>
                            <div style={{ fontSize: 11, color: 'var(--muted)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                              {lastPreview}
                            </div>
                          </div>
                        </button>
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          </aside>

          <section className="chat-main">
            {(() => {
              const activeConv = chatConversations.find((c) => c.chat_id === activeChatId);
              if (!activeConv) {
                return (
                  <div style={{ flex: 1, display: 'flex', flexDirection: 'column', alignItems: 'center', justifyContent: 'center', color: 'var(--muted)' }}>
                    <div style={{ width: 64, height: 64, borderRadius: 20, background: 'var(--bg-band)', color: 'var(--accent)', display: 'flex', alignItems: 'center', justifyContent: 'center', marginBottom: 12 }}>
                      <SvgLock size={30} />
                    </div>
                    <div style={{ fontWeight: 700, marginBottom: 4 }}>端到端加密点对点聊天</div>
                    <div style={{ fontSize: 13 }}>支持 1v1 与多人聊天组、自定义头像昵称、表情文件与阅后自焚</div>
                  </div>
                );
              }
              const convMessages = chatMessages.filter((m) => m.chat_id === activeConv.chat_id);
              const sendCurrentChat = async () => {
                const txt = chatInput.trim();
                if (!txt) return;
                setShowEmojiPicker(false);
                try {
                  const res = await fetchJsonWithTimeout(
                    `${API_BASE}/ipc/chat.send`,
                    {
                      method: 'POST',
                      headers: { 'Content-Type': 'application/json' },
                      body: JSON.stringify({
                        chat_id: activeConv.chat_id,
                        text: txt,
                        burn_after_read: burnMode,
                        burn_seconds: burnSeconds,
                      }),
                    },
                    12000,
                  );
                  setChatInput('');
                  if (!res?.success) {
                    showToast(res?.message || '发送失败，请检查对端设备连接状态', 'error');
                  }
                  await loadAll();
                } catch (err) {
                  setChatInput('');
                  showToast(`发送失败：${err instanceof Error ? err.message : String(err)}`, 'error');
                  await loadAll();
                }
              };

              const sendChatFileAttachment = async (file: File) => {
                try {
                  if (file.size > 8 * 1024 * 1024) {
                    const directPeer =
                      peers.find((p) => activeConv.members.some((m) => m.peer_id === p.peer_id)) ||
                      null;
                    const peerId = directPeer?.peer_id || activeConv.members[0]?.peer_id || '';
                    if (activeConv.chat_type === 'direct' && peerId) {
                      const startRes = await fetch(`${API_BASE}/ipc/transfer.stream.start`, {
                        method: 'POST',
                        headers: { 'Content-Type': 'application/json' },
                        body: JSON.stringify({
                          target_peer_id: peerId,
                          chat_attachment: true,
                          files: [{ file_name: file.name, size_bytes: file.size }],
                        }),
                      }).then((r) => r.json());
                      if (!startRes.success || !startRes.data?.accepted) {
                        showToast(startRes.message || '对端未接受或当前不可用', 'error');
                        return;
                      }
                      const offerId = String(startRes.data.offer_id || '');
    if (abortTxRef.current) {
      await fetch(`${API_BASE}/ipc/transfer.stream.abort`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ offer_id: offerId }),
      }).catch(() => {});
      throw new Error('已取消发送');
    }
                      const SLICE_SIZE = 4 * 1024 * 1024;
                      try {
                        let offset = 0;
                        while (offset < file.size) {
                          const end = Math.min(offset + SLICE_SIZE, file.size);
                          const ab = await file.slice(offset, end).arrayBuffer();
                          const chunkRes = await fetch(`${API_BASE}/ipc/transfer.stream.chunk`, {
                            method: 'POST',
                            headers: { 'x-offer-id': offerId, 'x-item-id': '1' },
                            body: ab,
                          }).then((r) => r.json());
                          if (!chunkRes.success) {
                            throw new Error(chunkRes.message || '大文件分片上传失败');
                          }
                          offset = end;
                        }
                        const finRes = await fetch(`${API_BASE}/ipc/transfer.stream.finish`, {
                          method: 'POST',
                          headers: { 'Content-Type': 'application/json' },
                          body: JSON.stringify({ offer_id: offerId }),
                        }).then((r) => r.json());
                        if (!finRes.success) {
                          throw new Error(finRes.message || '大文件传输完成失败');
                        }
                        showToast(`已流式发送大文件：${file.name}`, 'success');
                        await loadAll();
                        return;
                      } catch (err) {
                        await fetch(`${API_BASE}/ipc/transfer.stream.abort`, {
                          method: 'POST',
                          headers: { 'Content-Type': 'application/json' },
                          body: JSON.stringify({ offer_id: offerId }),
                        }).catch(() => {});
                        throw err;
                      }
                    }
                    showToast('群聊附件单次上限 8 MB，大文件请使用设备直传发送', 'error');
                    return;
                  }
                  const bytes = new Uint8Array(await file.arrayBuffer());
                  const base64 = uint8ToBase64(bytes);
                  const res = await fetch(`${API_BASE}/ipc/chat.send_file`, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({
                      chat_id: activeConv.chat_id,
                      file_name: file.name,
                      mime_type: file.type || 'application/octet-stream',
                      bytes_base64: base64,
                      burn_after_read: burnMode,
                      burn_seconds: burnSeconds,
                    }),
                  }).then((r) => r.json());
                  if (!res?.success) {
                    showToast(res?.message || '发送文件失败，对端可能不在线或已断开', 'error');
                    return;
                  }
                  showToast(`已加密发送文件：${file.name}`, 'success');
                  await loadAll();
                } catch (err) {
                  showToast(`发送文件失败：${err instanceof Error ? err.message : String(err)}`, 'error');
                }
              };

              return (
                <>
                  <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', paddingBottom: 10, borderBottom: '1px solid rgba(30,36,56,0.08)', gap: 10 }}>
                    <div style={{ minWidth: 0 }}>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                        <strong style={{ fontSize: 16 }}>{activeConv.title}</strong>
                        <span className="status-chip connected" style={{ fontSize: 11, padding: '3px 8px' }}>
                          <SvgLock size={11} />
                          <span>ChaCha20-Poly1305</span>
                        </span>
                      </div>
                      <div style={{ fontSize: 11, color: 'var(--muted)', marginTop: 2 }}>
                        {activeConv.chat_type === 'group'
                          ? `聊天组成员 (${activeConv.members.length})：${activeConv.members.map((m) => m.display_name).join('、')}`
                          : '端到端加密直连会话 · 密钥不出设备'}
                      </div>
                    </div>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 8, position: 'relative' }}>
                      {burnMode && (
                        <span
                          className="status-chip"
                          style={{
                            fontSize: 11,
                            padding: '4px 9px',
                            background: 'rgba(234, 88, 12, 0.12)',
                            color: '#EA580C',
                            display: 'inline-flex',
                            alignItems: 'center',
                            gap: 4,
                            fontWeight: 700,
                          }}
                        >
                          <SvgFlame size={12} />
                          <span>阅后 {burnSeconds}s 自焚</span>
                        </span>
                      )}
                      <button
                        type="button"
                        data-testid="desk-chat-room-menu-btn"
                        aria-label="对话更多选项"
                        className="pill-btn"
                        style={{
                          padding: '6px 10px',
                          background: burnMode ? 'rgba(234, 88, 12, 0.12)' : 'rgba(255,255,255,0.86)',
                          color: burnMode ? '#EA580C' : 'var(--ink)',
                          border: burnMode ? '1px solid rgba(234, 88, 12, 0.35)' : '1px solid rgba(30,36,56,0.10)',
                        }}
                        onClick={() => setShowChatRoomMenu((v) => !v)}
                      >
                        <svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                          <circle cx="5" cy="12" r="2" />
                          <circle cx="12" cy="12" r="2" />
                          <circle cx="19" cy="12" r="2" />
                        </svg>
                      </button>
                      {showChatRoomMenu && (
                        <div
                          data-testid="desk-chat-room-menu"
                          style={{
                            position: 'absolute',
                            top: 'calc(100% + 8px)',
                            right: 0,
                            width: 224,
                            padding: 8,
                            borderRadius: 16,
                            background: 'rgba(255,255,255,0.92)',
                            backdropFilter: 'blur(20px)',
                            border: '1px solid rgba(255,255,255,0.95)',
                            boxShadow: '0 14px 32px rgba(108, 92, 231, 0.18)',
                            zIndex: 60,
                            display: 'flex',
                            flexDirection: 'column',
                            gap: 6,
                          }}
                        >
                          <button
                            type="button"
                            data-testid="desk-chat-burn-toggle"
                            className="pill-btn"
                            style={{
                              width: '100%',
                              justifyContent: 'space-between',
                              padding: '8px 10px',
                              fontSize: 12.5,
                              background: burnMode ? '#ffedd5' : 'rgba(243,242,250,0.85)',
                              color: burnMode ? '#c2410c' : 'var(--ink)',
                              fontWeight: 700,
                            }}
                            onClick={() => setBurnMode((v) => !v)}
                          >
                            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                              <SvgFlame size={14} />
                              <span>阅后自焚</span>
                            </span>
                            <span style={{ fontSize: 11, opacity: 0.9 }}>
                              {burnMode ? '已开启' : '已关闭'}
                            </span>
                          </button>
                          {burnMode && (
                            <div style={{ display: 'flex', gap: 6, padding: '0 2px' }}>
                              {[5, 10, 30].map((secs) => (
                                <button
                                  key={secs}
                                  type="button"
                                  className="pill-btn"
                                  style={{
                                    flex: 1,
                                    justifyContent: 'center',
                                    padding: '5px 0',
                                    fontSize: 11,
                                    background: burnSeconds === secs ? '#EA580C' : 'rgba(243,242,250,0.9)',
                                    color: burnSeconds === secs ? '#fff' : 'var(--ink)',
                                    fontWeight: 700,
                                  }}
                                  onClick={() => setBurnSeconds(secs)}
                                >
                                  {secs}s
                                </button>
                              ))}
                            </div>
                          )}
                          <div style={{ height: 1, background: 'rgba(30,36,56,0.08)', margin: '2px 4px' }} />
                          <button
                            type="button"
                            data-testid="desk-chat-delete-conv"
                            className="pill-btn"
                            style={{
                              width: '100%',
                              justifyContent: 'flex-start',
                              gap: 7,
                              padding: '8px 10px',
                              fontSize: 12.5,
                              background: 'rgba(239, 68, 68, 0.10)',
                              color: '#DC2626',
                              fontWeight: 700,
                            }}
                            onClick={async () => {
                              setShowChatRoomMenu(false);
                              await fetch(`${API_BASE}/ipc/chat.delete_conversation`, {
                                method: 'POST',
                                headers: { 'Content-Type': 'application/json' },
                                body: JSON.stringify({ chat_id: activeConv.chat_id }),
                              });
                              setActiveChatId('');
                              await loadAll();
                            }}
                          >
                            <SvgTrash size={14} />
                            <span>删除对话</span>
                          </button>
                        </div>
                      )}
                    </div>
                  </div>

                  <div className="chat-messages" ref={chatMessagesRef} onClick={() => setShowChatRoomMenu(false)}>
                    {convMessages.map((m) => {
                      const needTapReveal = m.burn_after_read && !m.outgoing && !m.revealed_at_ms && !m.burned;
                      const remainSecs =
                        m.burn_after_read && m.revealed_at_ms && !m.burned
                          ? Math.max(0, m.burn_seconds - Math.floor((nowTickMs - m.revealed_at_ms) / 1000))
                          : null;
                      return (
                        <div key={m.msg_id} className={`chat-msg-row ${m.outgoing ? 'outgoing' : ''}`}>
                          <span className="avatar-circle" style={{ width: 34, height: 34, background: m.sender_avatar_color }}>
                            <img className="avatar-img" src={resolveAvatarSrc(m.sender_avatar)} alt={m.sender_nickname} />
                          </span>
                          <div className="chat-msg-col">
                            <div style={{ fontSize: 11, color: 'var(--muted)', marginBottom: 2 }}>
                              {m.sender_nickname}
                            </div>
                            {m.burned ? (
                              <div className="chat-bubble" style={{ background: '#e2e8f0', color: '#475569', fontStyle: 'italic', display: 'inline-flex', alignItems: 'center', gap: 5 }}>
                                <SvgFlame size={13} />
                                <span>消息已阅后自焚销毁</span>
                              </div>
                            ) : needTapReveal ? (
                              <button
                                type="button"
                                className="burn-sealed-btn"
                                style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}
                                onClick={async () => {
                                  await fetch(`${API_BASE}/ipc/chat.reveal_burn`, {
                                    method: 'POST',
                                    headers: { 'Content-Type': 'application/json' },
                                    body: JSON.stringify({ msg_id: m.msg_id }),
                                  });
                                  await loadAll();
                                }}
                              >
                                <SvgFlame size={14} />
                                <span>阅后自焚消息 · 点击查看（查看后 {m.burn_seconds}s 销毁）</span>
                              </button>
                            ) : (
                              <div className="chat-bubble selectable-text">
                                {m.attachment && (
                                  <div className="chat-attachment-card">
                                    <SvgFile size={18} />
                                    <div style={{ minWidth: 0, flex: 1 }}>
                                      <div style={{ fontWeight: 700, fontSize: 13, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                        {m.attachment.file_name}
                                      </div>
                                      <div style={{ fontSize: 11, opacity: 0.8 }}>
                                        {formatBytes(m.attachment.file_size)}
                                      </div>
                                    </div>
                                    <div style={{ display: 'flex', gap: 5, flexShrink: 0 }}>
                                      {m.attachment.saved_path ? (
                                        <>
                                          <button
                                            type="button"
                                            className="pill-btn"
                                            style={{
                                              padding: '4px 9px',
                                              fontSize: 11,
                                              background: m.outgoing ? 'rgba(255,255,255,0.28)' : '#fff',
                                              color: m.outgoing ? '#fff' : 'var(--accent)',
                                            }}
                                            onClick={() => void openNativePath(m.attachment?.saved_path)}
                                          >
                                            打开
                                          </button>
                                          <button
                                            type="button"
                                            className="pill-btn"
                                            style={{
                                              padding: '4px 9px',
                                              fontSize: 11,
                                              background: m.outgoing ? 'rgba(255,255,255,0.20)' : '#fff',
                                              color: m.outgoing ? '#fff' : 'var(--ink)',
                                            }}
                                            onClick={() => void revealNativePath(m.attachment?.saved_path)}
                                          >
                                            查看位置
                                          </button>
                                        </>
                                      ) : (
                                        <span style={{ fontSize: 11, opacity: 0.72 }}>无本地副本</span>
                                      )}
                                    </div>
                                  </div>
                                )}
                                {(!m.attachment || (m.text && m.text !== `[文件] ${m.attachment.file_name}`)) && (
                                  <div>{m.text}</div>
                                )}
                                {m.burn_after_read && (
                                  <div style={{ fontSize: 11, marginTop: 4, opacity: 0.85, display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                                    <SvgFlame size={12} />
                                    <span>
                                      {remainSecs !== null
                                        ? `正在倒计时销毁：${remainSecs}s`
                                        : `阅后 ${m.burn_seconds}s 自焚`}
                                    </span>
                                  </div>
                                )}
                              </div>
                            )}
                            {m.outgoing && (
                              <div
                                style={{
                                  display: 'inline-flex',
                                  alignItems: 'center',
                                  gap: 4,
                                  fontSize: 10,
                                  color: 'var(--muted)',
                                  marginTop: 3,
                                }}
                              >
                                <span>
                                  {new Date(m.sent_at_ms).toLocaleTimeString([], {
                                    hour: '2-digit',
                                    minute: '2-digit',
                                  })}
                                </span>
                                {m.send_status === 'failed' ? (
                                  <button
                                    type="button"
                                    data-testid="desk-msg-failed"
                                    title="点击重新发送"
                                    onClick={() => void retryDesktopChatMessage(m)}
                                    style={{
                                      display: 'inline-flex',
                                      alignItems: 'center',
                                      gap: 4,
                                      padding: '2px 7px',
                                      borderRadius: 9999,
                                      border: 'none',
                                      background: 'rgba(239, 68, 68, 0.14)',
                                      color: '#DC2626',
                                      fontSize: 10,
                                      fontWeight: 700,
                                      cursor: 'pointer',
                                    }}
                                  >
                                    <SvgAlertCircle size={11} />
                                    <span>发送失败 · 重发</span>
                                    <SvgRetry size={10} />
                                  </button>
                                ) : (
                                  <span
                                    data-testid="desk-msg-tick"
                                    title={m.read_at_ms ? '对方已阅读' : '已发送'}
                                    style={{
                                      display: 'inline-flex',
                                      alignItems: 'center',
                                      gap: 3,
                                      fontSize: 10.5,
                                      fontWeight: m.read_at_ms ? 700 : 600,
                                      color: m.read_at_ms ? '#6C5CE7' : '#64748B',
                                    }}
                                  >
                                    {m.read_at_ms ? (
                                      <>
                                        <svg width="14" height="11" viewBox="0 0 20 14" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
                                          <polyline points="1 7.5 4.8 11.2 11.5 3.2" />
                                          <polyline points="7.5 7.5 11.3 11.2 18.5 3.2" />
                                        </svg>
                                        <span>已阅读</span>
                                      </>
                                    ) : (
                                      <>
                                        <svg width="11" height="11" viewBox="0 0 14 14" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round">
                                          <polyline points="2 7.5 5.5 11 12 3.2" />
                                        </svg>
                                        <span>已发送</span>
                                      </>
                                    )}
                                  </span>
                                )}
                              </div>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>

                  <div style={{ paddingTop: 10, borderTop: '1px solid rgba(30,36,56,0.08)', position: 'relative' }}>
                    {showEmojiPicker && (
                      <div className="emoji-popover" data-testid="desk-chat-emoji-popover">
                        {CHAT_PICK_EMOJIS.map((em) => (
                          <button
                            key={em}
                            type="button"
                            className="emoji-cell"
                            onClick={() => {
                              setChatInput((prev) => `${prev}${em}`);
                              setShowEmojiPicker(false);
                            }}
                          >
                            {em}
                          </button>
                        ))}
                      </div>
                    )}
                    <input
                      ref={chatFileInputRef}
                      type="file"
                      style={{ display: 'none' }}
                      onChange={(e) => {
                        const file = e.target.files?.[0];
                        e.target.value = '';
                        if (file) void sendChatFileAttachment(file);
                      }}
                    />
                    <div className="quick-text-row" style={{ marginBottom: 0 }}>
                      <button
                        type="button"
                        className="pill-btn"
                        title="发送表情"
                        aria-label="选择表情"
                        style={{ padding: '9px 11px', background: showEmojiPicker ? 'var(--bg-band)' : '#fff', color: 'var(--accent)' }}
                        onClick={() => setShowEmojiPicker((v) => !v)}
                      >
                        <SvgSmile size={18} />
                      </button>
                      <button
                        type="button"
                        className="pill-btn"
                        title="发送文件"
                        aria-label="发送文件"
                        style={{ padding: '9px 11px', background: '#fff', color: 'var(--accent)' }}
                        onClick={() => chatFileInputRef.current?.click()}
                      >
                        <SvgPaperclip size={18} />
                      </button>
                      <input
                        className="desk-input"
                        data-testid="desk-chat-input"
                        value={chatInput}
                        onChange={(e) => setChatInput(e.target.value)}
                        placeholder={burnMode ? '输入阅后自焚加密消息…' : '输入端到端加密消息…'}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') void sendCurrentChat();
                        }}
                      />
                      <button
                        type="button"
                        className="pill-btn primary"
                        data-testid="desk-chat-send-btn"
                        onClick={() => void sendCurrentChat()}
                      >
                        发送
                      </button>
                    </div>
                  </div>
                </>
              );
            })()}
          </section>
        </div>
      )}

      {showProfileModal && (
        <div className="modal-backdrop" onClick={() => setShowProfileModal(false)}>
          <div className="modal-panel" onClick={(e) => e.stopPropagation()}>
            <h3 style={{ margin: '0 0 10px' }}>设置聊天昵称与头像</h3>
            <label style={{ display: 'block', marginBottom: 10, fontSize: 13 }}>
              聊天昵称：
              <input
                className="desk-input"
                value={profileNickInput}
                onChange={(e) => setProfileNickInput(e.target.value)}
                style={{ marginTop: 4 }}
              />
            </label>
            <div style={{ fontSize: 12, color: 'var(--muted)', marginBottom: 6 }}>选择精选头像或上传图片：</div>
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginBottom: 12, alignItems: 'center' }}>
              {AVATAR_PRESETS.map((preset) => (
                <button
                  key={preset}
                  type="button"
                  onClick={() => setProfileAvatarInput(preset)}
                  style={{
                    width: 44,
                    height: 44,
                    padding: 0,
                    overflow: 'hidden',
                    borderRadius: 9999,
                    border: profileAvatarInput === preset ? '2.5px solid var(--accent)' : '1.5px solid #e2e8f0',
                    background: '#fff',
                    cursor: 'pointer',
                  }}
                >
                  <img className="avatar-img" src={resolveAvatarSrc(preset)} alt={preset} />
                </button>
              ))}
              {profileAvatarInput.startsWith('data:image/') && (
                <div
                  style={{
                    width: 44,
                    height: 44,
                    borderRadius: 9999,
                    overflow: 'hidden',
                    border: '2.5px solid var(--accent)',
                  }}
                >
                  <img className="avatar-img" src={profileAvatarInput} alt="自定义头像" />
                </div>
              )}
              <input
                ref={avatarUploadRef}
                type="file"
                accept="image/*"
                style={{ display: 'none' }}
                onChange={(e) => {
                  const file = e.target.files?.[0];
                  e.target.value = '';
                  if (!file) return;
                  const reader = new FileReader();
                  reader.onload = () => {
                    const img = new Image();
                    img.onload = () => {
                      const canvas = document.createElement('canvas');
                      canvas.width = 96;
                      canvas.height = 96;
                      const ctx = canvas.getContext('2d');
                      if (ctx) {
                        const side = Math.min(img.width, img.height);
                        const sx = (img.width - side) / 2;
                        const sy = (img.height - side) / 2;
                        ctx.drawImage(img, sx, sy, side, side, 0, 0, 96, 96);
                        setProfileAvatarInput(canvas.toDataURL('image/jpeg', 0.82));
                      }
                    };
                    if (typeof reader.result === 'string') img.src = reader.result;
                  };
                  reader.readAsDataURL(file);
                }}
              />
              <button
                type="button"
                className="pill-btn"
                style={{ padding: '7px 12px', fontSize: 12 }}
                onClick={() => avatarUploadRef.current?.click()}
              >
                上传图片头像
              </button>
            </div>
            <div style={{ fontSize: 12, color: 'var(--muted)', marginBottom: 6 }}>选择头像底色：</div>
            <div style={{ display: 'flex', gap: 8, marginBottom: 14 }}>
              {AVATAR_COLORS.map((col) => (
                <button
                  key={col}
                  type="button"
                  onClick={() => setProfileColorInput(col)}
                  style={{
                    width: 26,
                    height: 26,
                    borderRadius: 9999,
                    background: col,
                    border: profileColorInput === col ? '3px solid var(--ink)' : 'none',
                    cursor: 'pointer',
                  }}
                />
              ))}
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button className="pill-btn" onClick={() => setShowProfileModal(false)}>
                取消
              </button>
              <button
                className="pill-btn primary"
                onClick={async () => {
                  await fetch(`${API_BASE}/ipc/chat.update_profile`, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({
                      nickname: profileNickInput,
                      avatar: profileAvatarInput,
                      avatar_color: profileColorInput,
                    }),
                  });
                  setShowProfileModal(false);
                  await loadAll();
                }}
              >
                保存资料
              </button>
            </div>
          </div>
        </div>
      )}

      {showNewDirectModal && (
        <div className="modal-backdrop" onClick={() => setShowNewDirectModal(false)}>
          <div className="modal-panel" onClick={(e) => e.stopPropagation()}>
            <h3 style={{ margin: '0 0 10px' }}>发起单人加密聊天</h3>
            {peers.length === 0 && trustedPeers.length === 0 ? (
              <p style={{ color: 'var(--muted)', fontSize: 13 }}>当前暂无在线或已信任设备</p>
            ) : (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8, maxHeight: 260, overflowY: 'auto' }}>
                {[...peers, ...trustedPeers.filter((tp) => !peers.some((p) => p.peer_id === tp.peer_id))].map((p) => (
                  <button
                    key={p.peer_id}
                    type="button"
                    className="pill-btn"
                    style={{ textAlign: 'left', display: 'flex', justifyContent: 'space-between' }}
                    onClick={async () => {
                      setShowNewDirectModal(false);
                      await openDirectChatForPeer(p.peer_id);
                    }}
                  >
                    <span>{getPeerDisplayTitle(p)}</span>
                    <span style={{ fontSize: 11, color: 'var(--muted)' }}>{p.peer_id}</span>
                  </button>
                ))}
              </div>
            )}
          </div>
        </div>
      )}

      {showNewGroupModal && (
        <div className="modal-backdrop" onClick={() => setShowNewGroupModal(false)}>
          <div className="modal-panel" onClick={(e) => e.stopPropagation()}>
            <h3 style={{ margin: '0 0 10px' }}>创建多人加密聊天组</h3>
            <input
              className="desk-input"
              value={groupTitleInput}
              onChange={(e) => setGroupTitleInput(e.target.value)}
              placeholder="群组名称（例如：传输协作组）"
              style={{ marginBottom: 10 }}
            />
            <div style={{ fontSize: 12, color: 'var(--muted)', marginBottom: 6 }}>选择群聊成员：</div>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6, maxHeight: 220, overflowY: 'auto', marginBottom: 14 }}>
              {[...peers, ...trustedPeers.filter((tp) => !peers.some((p) => p.peer_id === tp.peer_id))].map((p) => {
                const checked = groupMemberSelection.includes(p.peer_id);
                return (
                  <label key={p.peer_id} style={{ display: 'flex', alignItems: 'center', gap: 8, background: 'var(--bg-soft)', padding: '8px 12px', borderRadius: 12, cursor: 'pointer' }}>
                    <input
                      type="checkbox"
                      checked={checked}
                      onChange={() =>
                        setGroupMemberSelection((prev) =>
                          checked ? prev.filter((id) => id !== p.peer_id) : [...prev, p.peer_id],
                        )
                      }
                    />
                    <span>{getPeerDisplayTitle(p)}</span>
                    <span style={{ marginLeft: 'auto', fontSize: 11, color: 'var(--muted)' }}>{p.peer_id.slice(0, 12)}</span>
                  </label>
                );
              })}
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button className="pill-btn" onClick={() => setShowNewGroupModal(false)}>
                取消
              </button>
              <button
                className="pill-btn primary"
                disabled={groupMemberSelection.length === 0}
                onClick={async () => {
                  const res = await fetch(`${API_BASE}/ipc/chat.create_group`, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({
                      title: groupTitleInput,
                      member_peer_ids: groupMemberSelection,
                    }),
                  }).then((r) => r.json());
                  setShowNewGroupModal(false);
                  if (res?.success && res.data?.conversation) {
                    setActiveChatId(res.data.conversation.chat_id);
                  }
                  await loadAll();
                }}
              >
                创建群组
              </button>
            </div>
          </div>
        </div>
      )}

      {tab === 'settings' && (
        <div className="desk-scroll-page">
        <div className="soft-card">
          <label style={{ display: 'block', marginBottom: 10 }}>
            本机局域网显示名称：
            <input
              className="desk-input"
              value={deviceName}
              onChange={(e) => setDeviceName(e.target.value)}
            />
          </label>
          <label style={{ display: 'block', marginBottom: 12 }}>
            默认接收目录：
            <div style={{ display: 'flex', gap: 8 }}>
              <input
                className="desk-input"
                value={saveDir}
                onChange={(e) => setSaveDir(e.target.value)}
              />
              <button
                className="pill-btn"
                onClick={async () => {
                  const res = await fetch('/desktop/pick-folder').then((r) => r.json());
                  if (res.path) setSaveDir(res.path);
                }}
              >
                选择目录
              </button>
            </div>
          </label>
          <button
            className="pill-btn primary"
            onClick={async () => {
              await fetch(`${API_BASE}/ipc/cmd_update_desktop_prefs`, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                  device_name: deviceName,
                  save_dir: saveDir,
                  encrypt_file_transfer: encryptFileTransfer,
                  lan_discoverable: lanDiscoverable,
                  notify_on_incoming_file: notifyOnIncomingFile,
                  auto_focus_on_incoming_file: autoFocusOnIncomingFile,
                }),
              });
              setToast('设置已保存');
            }}
          >
            保存本机偏好
          </button>

          <div
            style={{
              marginTop: 14,
              background: '#fff',
              borderRadius: 16,
              padding: '12px 14px',
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              gap: 12,
            }}
          >
            <div style={{ minWidth: 0 }}>
              <div style={{ fontWeight: 700, fontSize: 14 }}>文件发送加密传输（ChaCha20-Poly1305）</div>
              <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>
                加密发送要求发送方与接收方同时开启（或同时关闭），状态不一致时将拦截并提醒
              </div>
            </div>
            <button
              type="button"
              data-testid="desk-encrypt-transfer-toggle"
              className={`usb-switch-pill ${encryptFileTransfer ? 'active' : ''}`}
              onClick={async () => {
                const next = !encryptFileTransfer;
                setEncryptFileTransfer(next);
                await fetch(`${API_BASE}/ipc/cmd_update_desktop_prefs`, {
                  method: 'POST',
                  headers: { 'Content-Type': 'application/json' },
                  body: JSON.stringify({ encrypt_file_transfer: next }),
                });
                showToast(
                  next ? '已开启文件发送加密传输' : '已关闭文件发送加密传输（需与接收方保持一致）',
                  'info',
                );
              }}
            >
              <span>{encryptFileTransfer ? '已开启' : '已关闭'}</span>
              <span className="usb-switch-track">
                <span className="usb-switch-thumb" />
              </span>
            </button>
          </div>

          <div
            style={{
              marginTop: 10,
              background: '#fff',
              borderRadius: 16,
              padding: '12px 14px',
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              gap: 12,
            }}
          >
            <div style={{ minWidth: 0 }}>
              <div style={{ fontWeight: 700, fontSize: 14 }}>允许被局域网发现</div>
              <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>
                关闭后将隐藏本机局域网广播且不自动发现附近设备，仅可通过二维码或邀请链接查看和连接设备
              </div>
            </div>
            <button
              type="button"
              data-testid="desk-lan-discoverable-toggle"
              className={`usb-switch-pill ${lanDiscoverable ? 'active' : ''}`}
              onClick={async () => {
                const next = !lanDiscoverable;
                setLanDiscoverable(next);
                await fetch(`${API_BASE}/ipc/cmd_update_desktop_prefs`, {
                  method: 'POST',
                  headers: { 'Content-Type': 'application/json' },
                  body: JSON.stringify({ lan_discoverable: next }),
                });
                await loadAll();
                showToast(
                  next
                    ? '已开启局域网发现，附近设备可正常互相发现'
                    : '已关闭局域网发现，仅可通过邀请链接或扫码连接设备',
                  'info',
                );
              }}
            >
              <span>{lanDiscoverable ? '已开启' : '已关闭'}</span>
              <span className="usb-switch-track">
                <span className="usb-switch-thumb" />
              </span>
            </button>
          </div>

          <div
            style={{
              marginTop: 10,
              background: '#fff',
              borderRadius: 16,
              padding: '12px 14px',
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              gap: 12,
            }}
          >
            <div style={{ minWidth: 0 }}>
              <div style={{ fontWeight: 700, fontSize: 14 }}>收到文件时发送消息通知</div>
              <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>
                当收到附近设备发来的文件或剪切板时，发送系统桌面通知提醒
              </div>
            </div>
            <button
              type="button"
              data-testid="desk-incoming-notify-toggle"
              className={`usb-switch-pill ${notifyOnIncomingFile ? 'active' : ''}`}
              onClick={async () => {
                const next = !notifyOnIncomingFile;
                setNotifyOnIncomingFile(next);
                await fetch(`${API_BASE}/ipc/cmd_update_desktop_prefs`, {
                  method: 'POST',
                  headers: { 'Content-Type': 'application/json' },
                  body: JSON.stringify({ notify_on_incoming_file: next }),
                });
                await loadAll();
                showToast(
                  next ? '已开启收到文件消息通知' : '已关闭收到文件消息通知',
                  'info',
                );
              }}
            >
              <span>{notifyOnIncomingFile ? '已开启' : '已关闭'}</span>
              <span className="usb-switch-track">
                <span className="usb-switch-thumb" />
              </span>
            </button>
          </div>

          <div
            style={{
              marginTop: 10,
              background: '#fff',
              borderRadius: 16,
              padding: '12px 14px',
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              gap: 12,
            }}
          >
            <div style={{ minWidth: 0 }}>
              <div style={{ fontWeight: 700, fontSize: 14 }}>收到文件时自动窗口置顶</div>
              <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>
                收到对端发送请求时自动唤起并置顶 Whoosh! 窗口方便点击接收（可在关闭后保持后台静默）
              </div>
            </div>
            <button
              type="button"
              data-testid="desk-incoming-autofocus-toggle"
              className={`usb-switch-pill ${autoFocusOnIncomingFile ? 'active' : ''}`}
              onClick={async () => {
                const next = !autoFocusOnIncomingFile;
                setAutoFocusOnIncomingFile(next);
                await fetch(`${API_BASE}/ipc/cmd_update_desktop_prefs`, {
                  method: 'POST',
                  headers: { 'Content-Type': 'application/json' },
                  body: JSON.stringify({ auto_focus_on_incoming_file: next }),
                });
                await loadAll();
                showToast(
                  next ? '已开启收到文件自动窗口置顶' : '已关闭收到文件自动窗口置顶',
                  'info',
                );
              }}
            >
              <span>{autoFocusOnIncomingFile ? '已开启' : '已关闭'}</span>
              <span className="usb-switch-track">
                <span className="usb-switch-thumb" />
              </span>
            </button>
          </div>

          <hr style={{ border: 'none', borderTop: '1px solid rgba(30,36,56,0.08)', margin: '18px 0' }} />
          <h3 style={{ marginTop: 0 }}>已信任设备与唯一标识备注 ({trustedPeers.length})</h3>
          <p style={{ fontSize: 12, color: 'var(--muted)', marginTop: 0 }}>
            每台设备由本地 Ed25519 公钥生成全局唯一编号与 SHA-256 指纹，即使改名或切换网络也能准确识别并保留备注。
          </p>
          {trustedPeers.length === 0 ? (
            <p style={{ color: 'var(--muted)', fontSize: 13 }}>暂无已永久信任的设备</p>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {trustedPeers.map((tp) => {
                const liveMatch = peers.find((p) => p.peer_id === tp.peer_id);
                const isTpOnline = Boolean(liveMatch);
                const stateMeta = getPeerStateMeta(liveMatch || tp, isTpOnline);
                return (
                <div
                  key={tp.peer_id}
                  className={stateMeta.stateClass}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    e.stopPropagation();
                    setPeerContextMenu({
                      peer: liveMatch || tp,
                      isOnline: isTpOnline,
                      x: Math.min(e.clientX, window.innerWidth - 205),
                      y: Math.min(e.clientY, window.innerHeight - 135),
                    });
                  }}
                  style={{
                    background: isTpOnline ? '#fff' : '#f1f5f9',
                    borderRadius: 16,
                    padding: '10px 14px',
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 10,
                  }}
                >
                  <div style={{ display: 'flex', alignItems: 'center', gap: 10, minWidth: 0 }}>
                    <span className="peer-3d-box" style={{ width: 38, height: 38, borderRadius: 12 }}>
                      <img className="peer-3d-thumb" src={getPeerImageSrc(tp.device_type, tp.display_name)} alt={tp.display_name} />
                      <span className="peer-dot" />
                    </span>
                    <div style={{ minWidth: 0 }}>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                        <strong className="peer-title">{getPeerDisplayTitle(tp)}</strong>
                        <span
                          style={{
                            fontSize: 10,
                            fontWeight: 700,
                            padding: '2px 7px',
                            borderRadius: 9999,
                            background: stateMeta.badgeBg,
                            color: stateMeta.badgeColor,
                          }}
                        >
                          {stateMeta.label}
                        </span>
                        {tp.remark?.trim() && (
                          <span style={{ fontSize: 12, color: 'var(--muted)' }}>
                            (原名: {tp.display_name})
                          </span>
                        )}
                      </div>
                      <div style={{ fontSize: 11, color: 'var(--muted)', marginTop: 2 }}>
                        唯一编号：<code className="selectable-text">{tp.peer_id}</code> · 指纹：
                        <code className="selectable-text">{tp.fingerprint}</code>
                      </div>
                    </div>
                  </div>
                  <div style={{ display: 'flex', gap: 6, flexShrink: 0 }}>
                    <button
                      type="button"
                      className="pill-btn"
                      style={{ padding: '6px 12px', fontSize: 12 }}
                      onClick={() => {
                        setRemarkModalPeer(tp);
                        setRemarkInput(tp.remark || '');
                      }}
                    >
                      设置备注
                    </button>
                    <button
                      type="button"
                      className="pill-btn danger"
                      style={{ padding: '6px 12px', fontSize: 12 }}
                      onClick={async () => {
                        await fetch(`${API_BASE}/ipc/trust.revoke_peer`, {
                          method: 'POST',
                          headers: { 'Content-Type': 'application/json' },
                          body: JSON.stringify({ peer_id: tp.peer_id }),
                        });
                        await loadAll();
                      }}
                    >
                      吊销信任
                    </button>
                    <button
                      type="button"
                      className="pill-btn danger"
                      data-testid={`desk-settings-delete-${tp.peer_id}`}
                      style={{ padding: '6px 12px', fontSize: 12 }}
                      onClick={() => void deletePeerById(tp)}
                    >
                      删除设备
                    </button>
                  </div>
                </div>
                );
              })}
            </div>
          )}
        </div>
        </div>
      )}
      </main>

      {/* Dock strictly hidden on Push Settings page (`CR-20261130-05`) */}
      {tab !== 'settings' && (
        <nav className="desk-dock">
          <button className={`dock-tab ${tab === 'home' ? 'active' : ''}`} onClick={() => setTab('home')}>
            <span className="dock-tab-inner"><SvgBoltSend size={15} /><span>快传</span></span>
          </button>
          <button
            className={`dock-tab ${tab === 'qr' ? 'active' : ''}`}
            onClick={() => {
              setTab('qr');
              if (rtcState === 'idle' && !pairingUrl && !qrManuallyClosedRef.current) {
                void generateQr();
              }
            }}
          >
            <span className="dock-tab-inner"><SvgQrViewfinder size={15} /><span>扫码</span></span>
          </button>
          <button
            type="button"
            className="dock-fab"
            data-testid="desk-dock-fab"
            aria-label="发送操作"
            onClick={() =>
              setActionBubble((prev) =>
                prev?.source === 'fab'
                  ? null
                  : {
                      source: 'fab',
                      x: window.innerWidth / 2 - 159,
                      y: window.innerHeight - 196,
                    },
              )
            }
          >
            <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.8" strokeLinecap="round">
              <path d="M12 5v14M5 12h14" />
            </svg>
          </button>
          <button className={`dock-tab ${tab === 'kvm' ? 'active' : ''}`} onClick={() => setTab('kvm')}>
            <span className="dock-tab-inner"><SvgDisplays size={15} /><span>跨屏</span></span>
          </button>
          <button className={`dock-tab ${tab === 'chat' ? 'active' : ''}`} onClick={() => setTab('chat')}>
            <span className="dock-tab-inner"><SvgChatBubble size={15} /><span>聊天</span></span>
            {totalUnread > 0 && <span className="unread-badge">{totalUnread}</span>}
          </button>
        </nav>
      )}
    </div>
  );
}

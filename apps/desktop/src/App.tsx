import { useEffect, useRef, useState } from 'react';
import QRCode from 'qrcode';
import { generateRoomKeyBase64Url, openSignalJson, sealSignalJson } from './crypto';

const API_BASE = 'http://127.0.0.1:8080/v1';
const WS_URL = 'ws://127.0.0.1:8080/v1/ws';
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

function getPeerImageSrc(deviceType: string): string {
  return deviceType === 'mobile' ? '/assets/peer-iphone-3d.png' : '/assets/peer-macbook-3d.png';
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

interface TransferItem {
  transfer_id: string;
  peer_name: string;
  direction: string;
  file_name: string;
  file_size_bytes?: number;
  received_bytes?: number;
  speed_label: string;
  progress_pct: number;
  status: string;
  saved_path?: string;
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
  peerName: string;
  fileSummary: string;
  progressPct: number;
  receivedBytes: number;
  totalBytes: number;
  speedLabel: string;
  status: 'receiving' | 'completed' | 'failed';
  savedPath?: string;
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

function uint8ToBase64(bytes: Uint8Array): string {
  let binary = '';
  const sliceSize = 0x8000;
  for (let i = 0; i < bytes.length; i += sliceSize) {
    const sub = bytes.subarray(i, Math.min(i + sliceSize, bytes.length));
    binary += String.fromCharCode(...sub);
  }
  return btoa(binary);
}

function parsePairingLink(raw: string): { roomId: string; secretKey: string } | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    const roomId = parsed.searchParams.get('r') || '';
    const keyMatch = parsed.hash.match(/key=([^&]+)/);
    const secretKey = keyMatch ? keyMatch[1] : '';
    if (!roomId || !secretKey) return null;
    return { roomId, secretKey };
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
  const [peerViewMode, setPeerViewMode] = useState<'grid' | 'list'>(() => {
    try {
      return localStorage.getItem('whoosh.desktop.peer_view_mode') === 'list' ? 'list' : 'grid';
    } catch {
      return 'grid';
    }
  });
  const togglePeerViewMode = (mode: 'grid' | 'list') => {
    setPeerViewMode(mode);
    try {
      localStorage.setItem('whoosh.desktop.peer_view_mode', mode);
    } catch {
      // ignore
    }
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
  const [historySelectMode, setHistorySelectMode] = useState(false);
  const [selectedHistoryIds, setSelectedHistoryIds] = useState<string[]>([]);
  const [swipedChatId, setSwipedChatId] = useState('');
  const [kvmMaster, setKvmMaster] = useState(false);
  const [usbActive, setUsbActive] = useState(false);
  const [qrUrl, setQrUrl] = useState('');
  const [pairingUrl, setPairingUrl] = useState('');
  const [activeRoomId, setActiveRoomId] = useState('');
  const [activeRoomKey, setActiveRoomKey] = useState('');
  const [qrBundleMeta, setQrBundleMeta] = useState<{
    endpointCount: number;
    hasLan: boolean;
    hasPublic: boolean;
  } | null>(null);
  const [generatingQr, setGeneratingQr] = useState(false);
  const [externalUrl, setExternalUrl] = useState('');
  const [rtcState, setRtcState] = useState<'idle' | 'connecting' | 'connected'>('idle');
  const [rtcStatusLabel, setRtcStatusLabel] = useState('未连接 WebRTC');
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
  const [pendingRtcOffer, setPendingRtcOffer] = useState<PendingRtcOffer | null>(null);
  const [activeReceive, setActiveReceive] = useState<ActiveReceiveState | null>(null);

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
    startedAt: number;
  } | null>(null);
  const rxFileRef = useRef<{
    name: string;
    size: number;
    received: number;
    startedAt: number;
    chunks: Uint8Array[];
  } | null>(null);

  const loadAll = async () => {
    try {
      const [pRes, hRes, hwRes, kvmRes, chatRes] = await Promise.all([
        fetch(`${API_BASE}/ipc/discovery.list_peers`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/cmd_get_transfer_history`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/hw.list_links`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/kvm.list`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/chat.state`).then((r) => r.json()).catch(() => ({ success: false })),
      ]);
      if (pRes.success) {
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
        const activeRx: TransferItem | null = hRes.data.active_receive || null;
        setActiveReceive((prev) => {
          if (activeRx && activeRx.direction === 'receive') {
            return {
              id: activeRx.transfer_id,
              source: 'lan',
              peerName: activeRx.peer_name,
              fileSummary: activeRx.file_name,
              progressPct: activeRx.progress_pct,
              receivedBytes: activeRx.received_bytes ?? 0,
              totalBytes: activeRx.file_size_bytes ?? prev?.totalBytes ?? 0,
              speedLabel: activeRx.speed_label,
              status: 'receiving',
              savedPath: prev?.savedPath,
            };
          }
          if (prev && prev.source === 'lan' && prev.status === 'receiving') {
            const doneRec =
              list.find((t) => t.transfer_id === prev.id || t.transfer_id.startsWith(`${prev.id}_`)) ||
              (list[0]?.direction === 'receive' ? list[0] : undefined);
            if (doneRec) {
              return {
                ...prev,
                progressPct: 100,
                receivedBytes: prev.totalBytes || doneRec.file_size_bytes || prev.receivedBytes,
                speedLabel: doneRec.speed_label,
                status: doneRec.status === 'failed' ? 'failed' : 'completed',
                savedPath: doneRec.saved_path,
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
      if (kvmRes.success && kvmRes.data.layout) {
        setKvmMaster(Boolean(kvmRes.data.layout.master_enabled));
      }
    } catch {
      // Backend might still be starting up
    }
  };

  const cleanupWebRtc = () => {
    dcRef.current?.close();
    dcRef.current = null;
    pcRef.current?.close();
    pcRef.current = null;
    pendingCandidatesRef.current = [];
    rxFileRef.current = null;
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
    const id = window.setInterval(() => setNowTickMs(Date.now()), 1000);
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

  // Fast polling while a LAN file reception is actively streaming
  useEffect(() => {
    if (activeReceive?.source !== 'lan' || activeReceive.status !== 'receiving') return;
    const fast = window.setInterval(() => void loadAll(), 220);
    return () => window.clearInterval(fast);
  }, [activeReceive?.source, activeReceive?.status]);

  // Seeing the Chat tab clears unread badges immediately without clicking each conversation
  useEffect(() => {
    if (tab !== 'chat' || totalUnread <= 0) return;
    void fetch(`${API_BASE}/ipc/chat.mark_read`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ all: true }),
    }).then(() => loadAll());
  }, [tab, totalUnread]);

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
  }, [tab, rtcState, pairingUrl, incomingPinModal, outgoingPairModal, pendingTofu, pendingRtcOffer]);

  const setupDataChannel = (dc: RTCDataChannel) => {
    dcRef.current = dc;
    dc.binaryType = 'arraybuffer';
    dc.bufferedAmountLowThreshold = LOW_WATERMARK;
    dc.onopen = () => {
      setRtcState('connected');
      setRtcStatusLabel('WebRTC DataChannel 已就绪');
      setToast('WebRTC 端到端数据通道已打通');
    };
    dc.onclose = () => {
      setRtcState('idle');
      setRtcStatusLabel('WebRTC 连接已断开');
    };
    dc.onmessage = async (evt) => {
      if (typeof evt.data === 'string') {
        const msg = JSON.parse(evt.data) as {
          type: string;
          offerId?: string;
          accepted?: boolean;
          reason?: string;
          encrypted?: boolean;
          senderName?: string;
          files?: { name: string; size: number }[];
          name?: string;
          size?: number;
          text?: string;
        };
        if (msg.type === 'text' && msg.text) {
          setToast(`收到对端 WebRTC 文本：${msg.text}`);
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
        } else if (msg.type === 'file_accept' && msg.offerId) {
          if (!msg.accepted && msg.reason === 'encryption_mismatch') {
            showToast('文件加密状态不一致：发送方与接收方需同时开启（或关闭）文件加密', 'error');
          }
          const resolver = rtcAcceptWaitersRef.current.get(msg.offerId);
          if (resolver) {
            rtcAcceptWaitersRef.current.delete(msg.offerId);
            resolver(Boolean(msg.accepted));
          }
        } else if (msg.type === 'file_meta' && msg.name) {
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
              startedAt: performance.now(),
            };
          }
          setActiveReceive((prev) => ({
            id: prev?.id || rxBatchRef.current!.offerId,
            source: 'webrtc',
            peerName: prev?.peerName || 'WebRTC Peer',
            fileSummary: msg.name!,
            progressPct: prev?.progressPct ?? 0,
            receivedBytes: prev?.receivedBytes ?? 0,
            totalBytes: prev?.totalBytes || msg.size || 0,
            speedLabel: prev?.speedLabel || '0.0 MB/s',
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
          const batchDone =
            !rxBatchRef.current ||
            rxBatchRef.current.receivedTotal >= rxBatchRef.current.totalBytes;
          if (batchDone) {
            rxBatchRef.current = null;
          }
          setActiveReceive((prev) =>
            prev
              ? {
                  ...prev,
                  progressPct: batchDone ? 100 : prev.progressPct,
                  speedLabel: `${speedMbps.toFixed(1)} MB/s`,
                  status: batchDone ? 'completed' : 'receiving',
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
                  speedLabel: `${mbps.toFixed(1)} MB/s`,
                  status: 'receiving',
                }
              : null,
          );
        }
      }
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

  const connectWebRtcRoom = (existingRoom?: string, existingKey?: string) => {
    wsRef.current?.close();
    cleanupWebRtc();

    const creator = !existingRoom;
    isCreatorRef.current = creator;
    const secretKey = existingKey || generateRoomKeyBase64Url();

    setRtcState('connecting');
    setRtcStatusLabel(creator ? '等待对端扫码接入...' : '正在加入加密信令房间...');

    const ws = new WebSocket(WS_URL);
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
        setGeneratingQr(true);
        let finalLink = `whoosh://pair?r=${pkt.room_id}#key=${secretKey}`;
        let nextMeta: { endpointCount: number; hasLan: boolean; hasPublic: boolean } | null = null;
        try {
          const bundleRes = await fetch(`${API_BASE}/network/qr_bundle`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              room_id: pkt.room_id,
              secret_key: secretKey,
              include_public: true,
            }),
          }).then((r) => r.json());
          if (bundleRes?.success && bundleRes.data?.pairing_url) {
            finalLink = String(bundleRes.data.pairing_url);
            nextMeta = {
              endpointCount: Number(bundleRes.data.endpoint_count || 1),
              hasLan: Boolean(bundleRes.data.has_lan),
              hasPublic: Boolean(bundleRes.data.has_public),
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
          width: 200,
          margin: 1,
          errorCorrectionLevel: 'L',
        });
        setQrUrl(qr);
        setGeneratingQr(false);
        setRtcStatusLabel(`加密配对码已就绪（房间 ${pkt.room_id}），等待扫码接入`);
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
      setToast(`无法连接本地信令服务 ${WS_URL}`);
      setRtcState('idle');
      setRtcStatusLabel('信令连接失败');
    };
  };

  const generateQr = async () => {
    qrManuallyClosedRef.current = false;
    connectWebRtcRoom();
  };

  const joinExternalUrl = async () => {
    const trimmed = externalUrl.trim();
    if (!trimmed) {
      setToast('请先粘贴配对链接');
      return;
    }
    try {
      const res = await fetch(`${API_BASE}/ipc/cmd_scan_or_join_room`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ url: trimmed }),
      }).then((r) => r.json());
      if (res?.success && res.data?.direct_peer) {
        const dp = res.data.direct_peer as {
          peer_id: string;
          display_name: string;
          ip_addr: string;
          tcp_port: number;
        };
        setTargetPeer(dp.peer_id);
        setSendMode('lan');
        setTab('home');
        await loadAll();
        setToast(
          `已通过加密通道优选连接 ${dp.display_name}，点击设备即可核对并发送文件`,
        );
        return;
      }
      if (!res?.success && trimmed.includes('ep=')) {
        setToast(res?.message || '解密或测试候选地址失败，请确认双方在同一网络或公网可达');
        return;
      }
    } catch {
      if (trimmed.includes('ep=')) {
        setToast('接入加密配对链接失败，请确认本地服务正常运行');
        return;
      }
      // fall through to WebRTC room join
    }

    const parsed = parsePairingLink(trimmed);
    if (!parsed) {
      setToast('链接格式无效：需要包含 ?r=房间号 和 #key=密钥');
      return;
    }
    connectWebRtcRoom(parsed.roomId, parsed.secretKey);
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
    if (!resolvedId) {
      setToast('当前无在线目标设备，无法发送剪切板');
      return;
    }
    let clipText = '';
    try {
      const r = await fetch('/desktop/read-clipboard').then((x) => x.json());
      if (typeof r?.text === 'string') clipText = r.text;
    } catch {
      // ignore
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
    const res = await fetch(`${API_BASE}/ipc/mobile/clipboard.send_current`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ target_peer: resolvedId, text: clipText }),
    }).then((r) => r.json());
    if (res?.success && res.data?.sent !== false) {
      setToast(`已将系统剪切板投送至对端 (${clipText.length} 字符)`);
    } else {
      setToast(res?.message || '发送剪切板失败');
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
    const x = rect ? Math.min(Math.max(16, rect.left + rect.width / 2 - 124), window.innerWidth - 264) : window.innerWidth / 2 - 124;
    const y = rect ? Math.min(rect.bottom + 8, window.innerHeight - 150) : window.innerHeight / 2 - 70;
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

  const confirmSendStaged = async () => {
    if (stagedFiles.length === 0 || sendingBusy) return;

    if (sendMode === 'webrtc') {
      const dc = dcRef.current;
      if (!dc || dc.readyState !== 'open') {
        setToast('WebRTC 尚未连接，请先在「扫码」建立 P2P 连接');
        return;
      }
      setSendingBusy(true);
      const offerId = `rtc_tx_${Date.now()}`;
      const filesMeta = stagedFiles.map((s) => ({ name: s.file.name, size: s.file.size }));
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
        setToast('对端拒收或确认超时');
        return;
      }

      for (const { file } of stagedFiles) {
        dc.send(JSON.stringify({ type: 'file_meta', name: file.name, size: file.size }));
        let offset = 0;
        while (offset < file.size) {
          if (dc.bufferedAmount > HIGH_WATERMARK) {
            await new Promise<void>((resolve) => {
              const onLow = () => {
                dc.removeEventListener('bufferedamountlow', onLow);
                resolve();
              };
              dc.addEventListener('bufferedamountlow', onLow);
            });
          }
          const buf = await file.slice(offset, offset + CHUNK_SIZE).arrayBuffer();
          dc.send(buf);
          offset += buf.byteLength;
          if (file.size > CHUNK_SIZE * 2) {
            await new Promise((r) => setTimeout(r, 15));
          }
        }
        dc.send(JSON.stringify({ type: 'file_eof', name: file.name }));
      }
      setStagedFiles([]);
      setSendingBusy(false);
      setToast(`已通过 WebRTC 发送 ${filesMeta.length} 个文件`);
      setTab('home');
      return;
    }

    // LAN transfer
    const recipientId = targetPeer || peers.find(isPeerTrusted)?.peer_id || peers[0]?.peer_id;
    const recipientObj = peers.find((p) => p.peer_id === recipientId);
    if (!recipientObj) {
      setToast('当前无在线目标设备');
      return;
    }
    if (!isPeerTrusted(recipientObj)) {
      await handlePeerCardClick(recipientObj);
      return;
    }

    setSendingBusy(true);
    try {
      const encodedFiles = await Promise.all(
        stagedFiles.map(async ({ file }) => {
          const ab = await file.arrayBuffer();
          return {
            file_name: file.name,
            bytes_base64: uint8ToBase64(new Uint8Array(ab)),
          };
        }),
      );
      const res = await fetch(`${API_BASE}/ipc/transfer.offer`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          target_peer_id: recipientObj.peer_id,
          files: encodedFiles,
        }),
      }).then((r) => r.json());
      if (res.success) {
        const txList = Array.isArray(res.data?.transfers)
          ? (res.data.transfers as { status?: string }[])
          : [];
        const allRejected =
          txList.length > 0 &&
          txList.every((t) => String(t.status || '').toLowerCase() === 'rejected');
        if (allRejected) {
          showToast('对端已取消接收', 'error');
        } else {
          showToast(`已发送 ${encodedFiles.length} 项文件至 ${recipientObj.display_name}`, 'success');
        }
        setStagedFiles([]);
        setTab('home');
        await loadAll();
      } else {
        showToast(res.message || '发送失败', 'error');
        await loadAll();
      }
    } finally {
      setSendingBusy(false);
    }
  };

  // Requirement 3: Accept incoming offer -> auto-enter receiving screen; Back suspends to top bar
  const respondTofu = async (offer: PendingTofu, accept: boolean, trustPermanently: boolean) => {
    setPendingTofu(null);
    setIncomingPinModal(null);
    if (accept && !offer.pair_only) {
      setActiveReceive({
        id: offer.offer_id,
        source: 'lan',
        peerName: offer.sender_name,
        fileSummary: offer.files_summary,
        progressPct: 0,
        receivedBytes: 0,
        totalBytes: offer.total_bytes || 0,
        speedLabel: '0.0 MB/s',
        status: 'receiving',
      });
      setTab('receiving');
    }
    await fetch(`${API_BASE}/ipc/cmd_respond_incoming_offer`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        offer_id: offer.offer_id,
        accept,
        trust_permanently: trustPermanently,
      }),
    });
    if (offer.pair_only) {
      setToast(accept ? `已完成与 ${offer.sender_name} 的核对配对` : '已拒绝首次核对请求');
    }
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
      const summary =
        offer.files.length === 1
          ? offer.files[0].name
          : `${offer.files[0]?.name || '文件'} 等 ${offer.files.length} 项`;
      rxBatchRef.current = {
        offerId: offer.offerId,
        peerName: offer.senderName,
        totalBytes: offer.totalBytes,
        receivedTotal: 0,
        startedAt: performance.now(),
      };
      setActiveReceive({
        id: offer.offerId,
        source: 'webrtc',
        peerName: offer.senderName,
        fileSummary: summary,
        progressPct: 0,
        receivedBytes: 0,
        totalBytes: offer.totalBytes,
        speedLabel: '0.0 MB/s',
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
              <span className="clay-icon-badge periwinkle"><SvgFolder size={17} /></span>
              <span>文件夹</span>
            </button>
            <button type="button" className="action-bubble-btn" onClick={() => handleActionBubbleSelect('file')}>
              <span className="clay-icon-badge mint"><SvgFile size={17} /></span>
              <span>文件</span>
            </button>
            <button type="button" className="action-bubble-btn" onClick={() => handleActionBubbleSelect('text')}>
              <span className="clay-icon-badge sakura"><SvgChat size={17} /></span>
              <span>文本聊天</span>
            </button>
            <button type="button" className="action-bubble-btn" onClick={() => handleActionBubbleSelect('clipboard')}>
              <span className="clay-icon-badge butter"><SvgClipboard size={17} /></span>
              <span>剪切板</span>
            </button>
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
            <h1 style={{ margin: 0, fontSize: 22 }}>实时接收进度</h1>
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

      {/* Top suspended live receive progress bar */}
      {activeReceive && tab !== 'receiving' && (
        <div
          className="top-notify-bar"
          data-testid="desk-top-receive-bar"
          style={{ cursor: 'pointer', flexShrink: 0 }}
          onClick={() => setTab('receiving')}
        >
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12 }}>
            <div>
              <strong>
                {activeReceive.status === 'completed'
                  ? `✓ 接收完成 · ${activeReceive.fileSummary}`
                  : `正在接收来自 ${activeReceive.peerName} · ${activeReceive.fileSummary}`}
              </strong>
              <span style={{ marginLeft: 10, fontSize: 13, fontWeight: 700, color: '#166534' }}>
                {activeReceive.progressPct}% · {activeReceive.speedLabel}
              </span>
            </div>
            <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
              <span style={{ fontSize: 12, fontWeight: 700, color: 'var(--accent)' }}>查看详情 ›</span>
              {activeReceive.status !== 'receiving' && (
                <button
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
                const offlineTrusted = trustedPeers
                  .filter((tp) => !peers.some((p) => p.peer_id === tp.peer_id))
                  .map((tp) => ({ ...tp, online: false }));
                const displayPeers = [
                  ...peers.map((p) => ({ ...p, online: true })),
                  ...offlineTrusted,
                ];
                return (
                  <>
                    <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 12, gap: 8 }}>
                      <h3 style={{ margin: 0 }}>附近与已信任设备 ({peers.length} 在线)</h3>
                      <div className="view-seg" data-testid="desk-peer-view-toggle">
                        <button
                          type="button"
                          className={`view-seg-btn ${peerViewMode === 'grid' ? 'active' : ''}`}
                          onClick={() => togglePeerViewMode('grid')}
                        >
                          宫格
                        </button>
                        <button
                          type="button"
                          className={`view-seg-btn ${peerViewMode === 'list' ? 'active' : ''}`}
                          onClick={() => togglePeerViewMode('list')}
                        >
                          列表
                        </button>
                      </div>
                    </div>
                    {displayPeers.length === 0 ? (
                      <div style={{ textAlign: 'center', padding: 24, color: 'var(--muted)' }}>
                        正在监听 UDP 45888 局域网信标…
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
                                    src={getPeerImageSrc(p.device_type)}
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
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, marginBottom: 12, flexWrap: 'wrap' }}>
              <h3 style={{ margin: 0 }}>传输记录 ({history.length})</h3>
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
            {history.length === 0 ? (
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
              {sendingBusy ? '正在发送中…' : `确认发送 (${stagedFiles.length})`}
            </button>
          </div>
        </div>
        </div>
      )}

      {/* Requirement 3 View: Live Receive Progress Screen */}
      {tab === 'receiving' && activeReceive && (
        <div className="desk-scroll-page">
        <div className="soft-card" data-testid="desk-receive-screen" style={{ background: 'var(--bg-band)' }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 12 }}>
            <div>
              <div style={{ fontSize: 13, color: 'var(--muted)' }}>
                来自 {activeReceive.peerName} · {activeReceive.source === 'webrtc' ? 'WebRTC 端到端通道' : 'LAN 高速直传'}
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

          <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 14, color: 'var(--muted)', marginBottom: 18 }}>
            <span>
              {formatBytes(activeReceive.receivedBytes)} / {formatBytes(activeReceive.totalBytes)}
            </span>
            <span style={{ fontWeight: 700, color: 'var(--accent)' }}>
              {activeReceive.status === 'completed' ? `已完成 · ${activeReceive.speedLabel}` : activeReceive.speedLabel}
            </span>
          </div>

          <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap' }}>
            <button className="pill-btn" onClick={() => setTab('home')}>
              返回主页（后台继续接收）
            </button>
            {activeReceive.savedPath && (
              <button
                className="pill-btn primary"
                onClick={() =>
                  void fetch(`${API_BASE}/ipc/native.reveal_path`, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ path: activeReceive.savedPath }),
                  })
                }
              >
                在访达中查看文件
              </button>
            )}
          </div>
        </div>
        </div>
      )}

      {tab === 'qr' && (
        <div className="desk-scroll-page">
        <div style={{ maxWidth: 820, margin: '0 auto' }}>
          <div className="soft-card">
            <h3 style={{ marginTop: 0 }}>1. 扫码或分享加密配对链接</h3>
            <div className="qr-pairing-layout">
              {qrUrl ? (
                <div className="qr-code-frame">
                  <img src={qrUrl} alt="Pairing QR" style={{ width: 184, height: 184, display: 'block' }} />
                  <span style={{ fontSize: 11, fontWeight: 700, color: 'var(--accent)' }}>
                    全路径加密配对码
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

            <h3 style={{ marginTop: 18 }}>2. 接入外部配对链接（自动解密多 IP 通道并逐个直连）</h3>
            <input
              className="desk-input"
              data-testid="desk-join-input"
              value={externalUrl}
              onChange={(e) => setExternalUrl(e.target.value)}
              placeholder="粘贴加密配对链接 whoosh://pair?r=...&ep=...#key=..."
              style={{ marginBottom: 10 }}
            />
            <button
              className="pill-btn primary"
              data-testid="desk-join-btn"
              onClick={() => void joinExternalUrl()}
            >
              解密并自动测试连接
            </button>
          </div>
        </div>
        </div>
      )}

      {tab === 'kvm' && (
        <div className="desk-scroll-page">
        <div className="soft-card">
          <h3>多显示器 2D 拓扑编排与键鼠接力</h3>
          <button
            className="pill-btn primary"
            onClick={async () => {
              const next = !kvmMaster;
              setKvmMaster(next);
              await fetch(`${API_BASE}/ipc/kvm.display_layout`, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ master_enabled: next }),
              });
            }}
          >
            {kvmMaster ? '跨屏接力已开启' : '开启跨屏接力'}
          </button>
          <p style={{ color: 'var(--muted)' }}>
            防误触边缘停顿阈值：120ms · 紧急拉回光标快捷键：Ctrl+Alt+Shift+Esc
          </p>
        </div>
        </div>
      )}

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
                    if (activeChatId === c.chat_id) setActiveChatId('');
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
                  const res = await fetch(`${API_BASE}/ipc/chat.send`, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({
                      chat_id: activeConv.chat_id,
                      text: txt,
                      burn_after_read: burnMode,
                      burn_seconds: burnSeconds,
                    }),
                  }).then((r) => r.json());
                  if (!res?.success) {
                    showToast(res?.message || '发送失败，请检查对端设备连接状态', 'error');
                    return;
                  }
                  setChatInput('');
                  await loadAll();
                } catch (err) {
                  showToast(`发送失败：${err instanceof Error ? err.message : String(err)}`, 'error');
                }
              };

              const sendChatFileAttachment = async (file: File) => {
                try {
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
                    <button
                      type="button"
                      className="pill-btn danger"
                      style={{ padding: '6px 12px', fontSize: 12 }}
                      onClick={async () => {
                        await fetch(`${API_BASE}/ipc/chat.delete_conversation`, {
                          method: 'POST',
                          headers: { 'Content-Type': 'application/json' },
                          body: JSON.stringify({ chat_id: activeConv.chat_id }),
                        });
                        setActiveChatId('');
                        await loadAll();
                      }}
                    >
                      删除会话
                    </button>
                  </div>

                  <div className="chat-messages" ref={chatMessagesRef}>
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
                    <div style={{ display: 'flex', alignItems: 'center', gap: 8, marginBottom: 8, flexWrap: 'wrap' }}>
                      <button
                        type="button"
                        className="pill-btn"
                        style={{
                          padding: '5px 12px',
                          fontSize: 12,
                          background: burnMode ? '#ffedd5' : '#fff',
                          color: burnMode ? '#c2410c' : 'var(--muted)',
                        }}
                        onClick={() => setBurnMode((v) => !v)}
                      >
                        <SvgFlame size={13} />
                        <span>{burnMode ? '阅后自焚已开' : '开启阅后自焚'}</span>
                      </button>
                      {burnMode && (
                        <select
                          value={burnSeconds}
                          onChange={(e) => setBurnSeconds(Number(e.target.value))}
                          className="desk-input"
                          style={{ width: 'auto', padding: '4px 10px', fontSize: 12 }}
                        >
                          <option value={5}>5 秒后销毁</option>
                          <option value={10}>10 秒后销毁</option>
                          <option value={30}>30 秒后销毁</option>
                        </select>
                      )}
                    </div>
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
                      <img className="peer-3d-thumb" src={getPeerImageSrc(tp.device_type)} alt={tp.display_name} />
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
            快传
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
            扫码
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
                      x: window.innerWidth / 2 - 124,
                      y: window.innerHeight - 180,
                    },
              )
            }
          >
            <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.8" strokeLinecap="round">
              <path d="M12 5v14M5 12h14" />
            </svg>
          </button>
          <button className={`dock-tab ${tab === 'kvm' ? 'active' : ''}`} onClick={() => setTab('kvm')}>
            跨屏
          </button>
          <button className={`dock-tab ${tab === 'chat' ? 'active' : ''}`} onClick={() => setTab('chat')}>
            聊天
            {totalUnread > 0 && <span className="unread-badge">{totalUnread}</span>}
          </button>
        </nav>
      )}
    </div>
  );
}

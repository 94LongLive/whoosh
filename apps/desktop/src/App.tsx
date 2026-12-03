import { useEffect, useRef, useState } from 'react';
import QRCode from 'qrcode';
import { generateRoomKeyBase64Url, openSignalJson, sealSignalJson } from './crypto';

const API_BASE = 'http://127.0.0.1:8080/v1';
const WS_URL = 'ws://127.0.0.1:8080/v1/ws';
const DEFAULT_WEB_ORIGIN = 'http://127.0.0.1:5179';
const QR_ORIGIN_STORAGE_KEY = 'whoosh.desktop.qr_origin';
const CHUNK_SIZE = 256 * 1024;
const HIGH_WATERMARK = 4 * 1024 * 1024;
const LOW_WATERMARK = 1024 * 1024;

interface OriginCandidate {
  label: string;
  origin: string;
  host: string;
  kind: 'lan' | 'public' | 'loopback';
}

function normalizeQrOrigin(raw: string, fallback: string = DEFAULT_WEB_ORIGIN): string {
  const trimmed = raw.trim().replace(/\/+$/, '');
  if (!trimmed) return fallback;
  if (/^https?:\/\//i.test(trimmed)) return trimmed;
  return `http://${trimmed}`;
}

interface Peer {
  peer_id: string;
  display_name: string;
  device_type: string;
  network_hint: string;
  trust_level: string;
  accent_hex: string;
}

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
  const [tab, setTab] = useState<'home' | 'qr' | 'kvm' | 'hw' | 'settings' | 'staging' | 'receiving'>('home');
  const [peers, setPeers] = useState<Peer[]>([]);
  const [history, setHistory] = useState<TransferItem[]>([]);
  const [hwLinks, setHwLinks] = useState<HwLink[]>([]);
  const [pendingTofu, setPendingTofu] = useState<PendingTofu | null>(null);
  const [outgoingPairModal, setOutgoingPairModal] = useState<OutgoingPair | null>(null);
  const [incomingPinModal, setIncomingPinModal] = useState<PendingTofu | null>(null);
  const [deviceName, setDeviceName] = useState('');
  const [saveDir, setSaveDir] = useState('');
  const [dndEnabled, setDndEnabled] = useState(false);
  const [kvmMaster, setKvmMaster] = useState(false);
  const [usbActive, setUsbActive] = useState(false);
  const [qrUrl, setQrUrl] = useState('');
  const [pairingUrl, setPairingUrl] = useState('');
  const [activeRoomId, setActiveRoomId] = useState('');
  const [activeRoomKey, setActiveRoomKey] = useState('');
  const [originCandidates, setOriginCandidates] = useState<OriginCandidate[]>([
    {
      label: '仅本机调试 · 127.0.0.1:5179',
      origin: DEFAULT_WEB_ORIGIN,
      host: '127.0.0.1',
      kind: 'loopback',
    },
  ]);
  const [selectedOrigin, setSelectedOrigin] = useState<string>(() => {
    try {
      return localStorage.getItem(QR_ORIGIN_STORAGE_KEY) || DEFAULT_WEB_ORIGIN;
    } catch {
      return DEFAULT_WEB_ORIGIN;
    }
  });
  const [isCustomOrigin, setIsCustomOrigin] = useState<boolean>(false);
  const [customOriginInput, setCustomOriginInput] = useState<string>('');
  const [externalUrl, setExternalUrl] = useState('');
  const [rtcState, setRtcState] = useState<'idle' | 'connecting' | 'connected'>('idle');
  const [rtcStatusLabel, setRtcStatusLabel] = useState('未连接 WebRTC');
  const [quickText, setQuickText] = useState('');
  const [receivedTexts, setReceivedTexts] = useState<string[]>([]);
  const [toast, setToast] = useState('');
  const [targetPeer, setTargetPeer] = useState('');
  const [stagedFiles, setStagedFiles] = useState<StagedFile[]>([]);
  const [sendMode, setSendMode] = useState<'lan' | 'webrtc'>('lan');
  const [sendingBusy, setSendingBusy] = useState(false);
  const [pendingRtcOffer, setPendingRtcOffer] = useState<PendingRtcOffer | null>(null);
  const [activeReceive, setActiveReceive] = useState<ActiveReceiveState | null>(null);

  const stageFileRef = useRef<HTMLInputElement | null>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const pcRef = useRef<RTCPeerConnection | null>(null);
  const dcRef = useRef<RTCDataChannel | null>(null);
  const isCreatorRef = useRef<boolean>(true);
  const selectedOriginRef = useRef<string>(DEFAULT_WEB_ORIGIN);
  const originInitializedRef = useRef<boolean>(false);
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
      const [pRes, hRes, hwRes, kvmRes, netRes] = await Promise.all([
        fetch(`${API_BASE}/ipc/discovery.list_peers`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/cmd_get_transfer_history`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/hw.list_links`).then((r) => r.json()),
        fetch(`${API_BASE}/ipc/kvm.list`).then((r) => r.json()),
        fetch(`${API_BASE}/network/addresses`).then((r) => r.json()).catch(() => ({ success: false })),
      ]);
      if (netRes?.success && Array.isArray(netRes.data?.candidates) && netRes.data.candidates.length > 0) {
        const list = netRes.data.candidates as OriginCandidate[];
        setOriginCandidates(list);
        if (!originInitializedRef.current) {
          originInitializedRef.current = true;
          let stored = '';
          try {
            stored = localStorage.getItem(QR_ORIGIN_STORAGE_KEY) || '';
          } catch {
            // ignore storage errors
          }
          if (stored) {
            const matched = list.some((c) => c.origin === stored);
            if (matched) {
              setSelectedOrigin(stored);
              setIsCustomOrigin(false);
            } else {
              setIsCustomOrigin(true);
              setCustomOriginInput(stored);
            }
          } else if (netRes.data.default_origin) {
            setSelectedOrigin(netRes.data.default_origin);
            setIsCustomOrigin(false);
          }
        }
      }
      if (pRes.success) {
        const nextPeers: Peer[] = pRes.data.peers || [];
        setPeers(nextPeers);
        const tofu: PendingTofu | null =
          pRes.data.pending_tofu || (pRes.data.pending_offers && pRes.data.pending_offers[0]) || null;
        setPendingTofu(tofu);
        const outPairs: OutgoingPair[] = pRes.data.outgoing_pairs || [];
        setOutgoingPairModal((prev) => {
          if (!prev) return prev;
          const updated = outPairs.find((o) => o.offer_id === prev.offer_id);
          return updated ? updated : prev;
        });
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

  const effectiveOrigin = normalizeQrOrigin(
    isCustomOrigin ? customOriginInput : selectedOrigin,
    DEFAULT_WEB_ORIGIN,
  );
  selectedOriginRef.current = effectiveOrigin;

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
    if (wsRef.current) {
      wsRef.current.onclose = null;
      wsRef.current.onerror = null;
      wsRef.current.close();
      wsRef.current = null;
    }
    cleanupWebRtc();
    setQrUrl('');
    setPairingUrl('');
    setActiveRoomId('');
    setActiveRoomKey('');
  };

  useEffect(() => {
    try {
      const toSave = isCustomOrigin ? customOriginInput.trim() : selectedOrigin;
      if (toSave) {
        localStorage.setItem(QR_ORIGIN_STORAGE_KEY, normalizeQrOrigin(toSave));
      }
    } catch {
      // ignore storage errors
    }
  }, [selectedOrigin, isCustomOrigin, customOriginInput]);

  useEffect(() => {
    if (!activeRoomId || !activeRoomKey) return;
    let cancelled = false;
    const nextLink = `${effectiveOrigin}/?r=${activeRoomId}#key=${activeRoomKey}`;
    setPairingUrl(nextLink);
    void QRCode.toDataURL(nextLink, { width: 200, margin: 1 }).then((qr) => {
      if (!cancelled) {
        setQrUrl(qr);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [activeRoomId, activeRoomKey, effectiveOrigin]);

  useEffect(() => {
    void loadAll();
    const id = window.setInterval(() => void loadAll(), 2500);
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
          if (rtcState === 'idle' && !pairingUrl) {
            void generateQr();
          }
          break;
        case 'tab-kvm':
          setTab('kvm');
          break;
        case 'tab-hw':
          setTab('hw');
          break;
      }
    };

    const onNativeShortcut = (evt: Event) => {
      const detail = (evt as CustomEvent<string>).detail;
      if (detail) handleAction(detail);
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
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
        handleAction('tab-hw');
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
          senderName?: string;
          files?: { name: string; size: number }[];
          name?: string;
          size?: number;
          text?: string;
        };
        if (msg.type === 'text' && msg.text) {
          setReceivedTexts((prev) => [msg.text!, ...prev]);
          setToast('收到对端 WebRTC 文本片段');
        } else if (msg.type === 'file_offer' && msg.offerId && msg.files) {
          const totalBytes = msg.files.reduce((sum, f) => sum + (f.size || 0), 0);
          setPendingRtcOffer({
            offerId: msg.offerId,
            senderName: msg.senderName || 'WebRTC Peer',
            files: msg.files,
            totalBytes,
          });
        } else if (msg.type === 'file_accept' && msg.offerId) {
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
        const link = `${selectedOriginRef.current}/?r=${pkt.room_id}#key=${secretKey}`;
        setPairingUrl(link);
        const qr = await QRCode.toDataURL(link, { width: 200, margin: 1 });
        setQrUrl(qr);
        setRtcStatusLabel(`房间 ${pkt.room_id} 已就绪，等待对端接入`);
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
    connectWebRtcRoom();
  };

  const joinExternalUrl = async () => {
    const parsed = parsePairingLink(externalUrl);
    if (!parsed) {
      setToast('链接格式无效：需要包含 ?r=房间号 和 #key=密钥');
      return;
    }
    connectWebRtcRoom(parsed.roomId, parsed.secretKey);
    await fetch(`${API_BASE}/ipc/cmd_scan_or_join_room`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ url: externalUrl }),
    }).catch(() => {});
  };

  const sendWebRtcSnippet = () => {
    if (!quickText.trim()) return;
    const dc = dcRef.current;
    if (!dc || dc.readyState !== 'open') {
      setToast('尚未连接 WebRTC DataChannel');
      return;
    }
    dc.send(JSON.stringify({ type: 'text', text: quickText }));
    setToast('文本已通过 WebRTC 加密直传');
    setQuickText('');
  };

  // Requirement 1: Unverified peer tap MUST open 4-digit PIN verification modal instead of file picker
  const handlePeerCardClick = async (peer: Peer) => {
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
    stageFileRef.current?.click();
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
        setToast(`已发送 ${encodedFiles.length} 项文件至 ${recipientObj.display_name}`);
        setStagedFiles([]);
        setTab('home');
        await loadAll();
      } else {
        setToast(res.message || '发送失败');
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

      <header className="desk-navbar">
        {tab === 'settings' ? (
          <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
            <button className="pill-btn" onClick={() => setTab('home')}>
              ← 返回
            </button>
            <h1 style={{ margin: 0, fontSize: 22 }}>信任设备与常规设置</h1>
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
                    : '蓝牙与 USB 离线直连'}
            </h1>
            <span className={`status-chip ${rtcState}`} data-testid="desk-rtc-status">
              <span>{rtcStatusLabel}</span>
              {rtcState !== 'idle' && (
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
              )}
            </span>
          </div>
        )}
        <div style={{ display: 'flex', gap: 8 }}>
          {tab === 'home' && (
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
          )}
          <button className="pill-btn" onClick={() => void loadAll()}>
            刷新
          </button>
          {tab !== 'settings' && (
            <button className="pill-btn" aria-label="设置" onClick={() => setTab('settings')}>
              ⚙ 设置
            </button>
          )}
        </div>
      </header>

      {/* Top notification bar: suspended live receive progress OR toast notification */}
      {activeReceive && tab !== 'receiving' ? (
        <div
          className="top-notify-bar"
          data-testid="desk-top-receive-bar"
          style={{ cursor: 'pointer' }}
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
      ) : (
        toast && (
          <div
            className="top-notify-bar"
            data-testid="desk-toast-bar"
            style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12 }}
          >
            <span>{toast}</span>
            <button
              type="button"
              className="pill-btn"
              style={{ padding: '4px 10px', fontSize: 12, background: 'rgba(255,255,255,0.85)' }}
              onClick={() => setToast('')}
            >
              关闭
            </button>
          </div>
        )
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

      {/* Incoming LAN offer banner */}
      {pendingTofu && !incomingPinModal && (
        <div className="soft-card" style={{ marginBottom: 18, background: 'var(--bg-band)' }}>
          {pendingTofu.pair_only ? (
            <>
              <strong>收到首次连接核对请求：{pendingTofu.sender_name}</strong>
              <div style={{ fontSize: 24, fontWeight: 800, margin: '8px 0', color: 'var(--accent)' }}>
                核对码：{pendingTofu.pin_digits.join(' ')}
              </div>
              <div style={{ display: 'flex', gap: 8 }}>
                <button className="pill-btn primary" onClick={() => void respondTofu(pendingTofu, true, true)}>
                  核对一致并永久信任
                </button>
                <button className="pill-btn" onClick={() => void respondTofu(pendingTofu, true, false)}>
                  仅本次会话允许
                </button>
                <button className="pill-btn danger" onClick={() => void respondTofu(pendingTofu, false, false)}>
                  拒绝
                </button>
              </div>
            </>
          ) : (
            <>
              <strong>
                收到{pendingTofu.already_trusted ? '已信任设备' : '陌生设备'}文件请求：{pendingTofu.sender_name}
              </strong>{' '}
              ({pendingTofu.files_summary})
              {!pendingTofu.already_trusted && (
                <div style={{ fontSize: 24, fontWeight: 800, margin: '8px 0', color: 'var(--accent)' }}>
                  核对码：{pendingTofu.pin_digits.join(' ')}
                </div>
              )}
              <div style={{ display: 'flex', gap: 8, marginTop: 10 }}>
                <button
                  className="pill-btn primary"
                  data-testid="desk-accept-receive-btn"
                  onClick={() => void respondTofu(pendingTofu, true, true)}
                >
                  {pendingTofu.already_trusted ? '接收' : '核对一致并接收'}
                </button>
                {!pendingTofu.already_trusted && (
                  <button className="pill-btn" onClick={() => void respondTofu(pendingTofu, true, false)}>
                    仅本次接收
                  </button>
                )}
                <button className="pill-btn danger" onClick={() => void respondTofu(pendingTofu, false, false)}>
                  拒收
                </button>
              </div>
            </>
          )}
        </div>
      )}

      {/* Incoming WebRTC File Offer */}
      {pendingRtcOffer && (
        <div className="soft-card" style={{ marginBottom: 18, background: 'var(--bg-band)' }}>
          <strong>
            收到 WebRTC 文件传输请求：{pendingRtcOffer.senderName}（{pendingRtcOffer.files.length} 个文件 ·{' '}
            {formatBytes(pendingRtcOffer.totalBytes)}）
          </strong>
          <div style={{ fontSize: 13, color: 'var(--muted)', margin: '6px 0 10px' }}>
            {pendingRtcOffer.files.map((f) => f.name).join('、')}
          </div>
          <div style={{ display: 'flex', gap: 8 }}>
            <button
              className="pill-btn primary"
              data-testid="desk-accept-rtc-receive-btn"
              onClick={() => respondRtcOffer(true)}
            >
              接收
            </button>
            <button className="pill-btn danger" onClick={() => respondRtcOffer(false)}>
              拒收
            </button>
          </div>
        </div>
      )}

      {tab === 'home' && (
        <div className="desk-split">
          <div style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
            <div className="soft-card" style={{ background: 'var(--bg-band)' }}>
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

            <div className="soft-card">
              <h3 style={{ marginTop: 0 }}>附近在线设备 ({peers.length})</h3>
              {peers.length === 0 ? (
                <div style={{ textAlign: 'center', padding: 24, color: 'var(--muted)' }}>
                  正在监听 UDP 45888 局域网信标…
                </div>
              ) : (
                <div style={{ display: 'grid', gridTemplateColumns: 'repeat(2, 1fr)', gap: 12 }}>
                  {peers.map((p) => {
                    const trusted = isPeerTrusted(p);
                    return (
                      <button
                        key={p.peer_id}
                        data-testid={`desk-peer-card-${p.peer_id}`}
                        className="soft-card"
                        style={{
                          border: targetPeer === p.peer_id ? '2px solid var(--accent)' : 'none',
                          background: '#fff',
                          textAlign: 'left',
                          cursor: 'pointer',
                        }}
                        onClick={() => void handlePeerCardClick(p)}
                      >
                        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 6 }}>
                          <strong>{p.display_name}</strong>
                          <span
                            style={{
                              fontSize: 11,
                              fontWeight: 700,
                              padding: '3px 8px',
                              borderRadius: 9999,
                              background: trusted ? '#e4e8fc' : '#fef3c7',
                              color: trusted ? 'var(--accent)' : '#92400e',
                            }}
                          >
                            {trusted ? '已信任直连' : '需核对码'}
                          </span>
                        </div>
                        <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 4 }}>
                          {trusted ? '点击选取文件进入发送清单' : '点击弹出 4 位安全核对码'}
                        </div>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          </div>

          <div className="soft-card">
            <h3 style={{ marginTop: 0 }}>传输记录 ({history.length})</h3>
            {history.length === 0 ? (
              <p style={{ color: 'var(--muted)' }}>暂无历史传输记录</p>
            ) : (
              history.map((item) => (
                <div
                  key={item.transfer_id}
                  style={{
                    background: '#fff',
                    padding: 12,
                    borderRadius: 18,
                    marginBottom: 8,
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                  }}
                >
                  <div>
                    <strong>{item.file_name}</strong>
                    <div style={{ fontSize: 12, color: 'var(--muted)' }}>
                      {item.peer_name} · {item.direction} · {item.status}
                    </div>
                  </div>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                    <span style={{ fontWeight: 700, color: 'var(--accent)' }}>{item.speed_label}</span>
                    {item.saved_path && (
                      <button
                        className="pill-btn"
                        style={{ padding: '6px 10px', fontSize: 12 }}
                        onClick={() =>
                          void fetch(`${API_BASE}/ipc/native.reveal_path`, {
                            method: 'POST',
                            headers: { 'Content-Type': 'application/json' },
                            body: JSON.stringify({ path: item.saved_path }),
                          })
                        }
                      >
                        打开目录
                      </button>
                    )}
                  </div>
                </div>
              ))
            )}
          </div>
        </div>
      )}

      {/* Requirement 2 View: Staged Files List Page */}
      {tab === 'staging' && (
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
      )}

      {/* Requirement 3 View: Live Receive Progress Screen */}
      {tab === 'receiving' && activeReceive && (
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
      )}

      {tab === 'qr' && (
        <div className="desk-split">
          <div className="soft-card">
            <h3 style={{ marginTop: 0 }}>1. 扫码或分享配对链接给网页 / 手机端</h3>
            <div style={{ display: 'flex', gap: 18, alignItems: 'center', marginBottom: 14 }}>
              {qrUrl ? (
                <img src={qrUrl} alt="Pairing QR" style={{ borderRadius: 18, background: '#fff', padding: 8 }} />
              ) : (
                <button className="pill-btn primary" onClick={() => void generateQr()}>
                  生成安全房间二维码
                </button>
              )}
              <div style={{ flex: 1 }}>
                <div style={{ marginBottom: 10 }}>
                  <label
                    htmlFor="desk-origin-select"
                    style={{ display: 'block', fontSize: 12, fontWeight: 700, color: 'var(--muted)', marginBottom: 4 }}
                  >
                    二维码地址（局域网 / 公网 IP）
                  </label>
                  <select
                    id="desk-origin-select"
                    className="desk-input"
                    data-testid="desk-origin-select"
                    value={isCustomOrigin ? '__custom__' : selectedOrigin}
                    onChange={(e) => {
                      const val = e.target.value;
                      if (val === '__custom__') {
                        setIsCustomOrigin(true);
                        if (!customOriginInput.trim()) {
                          setCustomOriginInput(selectedOrigin || effectiveOrigin);
                        }
                      } else {
                        setIsCustomOrigin(false);
                        setSelectedOrigin(val);
                      }
                    }}
                    style={{ padding: '8px 12px', fontSize: 13 }}
                  >
                    {originCandidates.map((c) => (
                      <option key={`${c.kind}:${c.origin}`} value={c.origin}>
                        {c.label}
                      </option>
                    ))}
                    <option value="__custom__">自定义公网 IP / 域名…</option>
                  </select>
                  {isCustomOrigin && (
                    <input
                      className="desk-input"
                      data-testid="desk-custom-origin-input"
                      value={customOriginInput}
                      onChange={(e) => setCustomOriginInput(e.target.value)}
                      placeholder="例如 https://whoosh.example.com 或 http://公网IP:5179"
                      style={{ marginTop: 6, padding: '8px 12px', fontSize: 13 }}
                    />
                  )}
                </div>
                {pairingUrl && (
                  <div
                    data-testid="desk-pairing-url"
                    style={{
                      fontSize: 12,
                      background: '#fff',
                      padding: 10,
                      borderRadius: 12,
                      wordBreak: 'break-all',
                      marginBottom: 8,
                    }}
                  >
                    {pairingUrl}
                  </div>
                )}
                <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
                  <button className="pill-btn" onClick={() => void generateQr()}>
                    重新生成房间
                  </button>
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

            <h3 style={{ marginTop: 18 }}>2. 接入外部配对链接（Web ↔ Desktop 直连）</h3>
            <input
              className="desk-input"
              data-testid="desk-join-input"
              value={externalUrl}
              onChange={(e) => setExternalUrl(e.target.value)}
              placeholder={`粘贴 ${effectiveOrigin}/?r=...#key=...`}
              style={{ marginBottom: 10 }}
            />
            <button
              className="pill-btn primary"
              data-testid="desk-join-btn"
              onClick={() => void joinExternalUrl()}
            >
              接入外部链接并建立 WebRTC
            </button>
          </div>

          <div className="soft-card">
            <h3 style={{ marginTop: 0 }}>实时文字与文件互通 (WebRTC DataChannel)</h3>
            <p style={{ margin: '0 0 10px', color: 'var(--muted)', fontSize: 13 }}>
              状态：{rtcStatusLabel}
            </p>
            <div style={{ display: 'flex', gap: 8, marginBottom: 12 }}>
              <input
                className="desk-input"
                data-testid="desk-quick-text-input"
                value={quickText}
                onChange={(e) => setQuickText(e.target.value)}
                placeholder="输入要直传给 Web / 对端的文本..."
                onKeyDown={(e) => {
                  if (e.key === 'Enter') sendWebRtcSnippet();
                }}
              />
              <button
                className="pill-btn primary"
                data-testid="desk-send-text-btn"
                onClick={sendWebRtcSnippet}
              >
                发送文本
              </button>
            </div>
            <button
              className="pill-btn"
              style={{ marginBottom: 14 }}
              disabled={rtcState !== 'connected'}
              onClick={() => {
                setSendMode('webrtc');
                stageFileRef.current?.click();
              }}
            >
              选取文件加入发送清单
            </button>

            <div data-testid="desk-received-text-list">
              {receivedTexts.length === 0 ? (
                <p style={{ color: 'var(--muted)', fontSize: 13 }}>尚未收到对端实时文本片段</p>
              ) : (
                receivedTexts.map((txt, idx) => (
                  <div
                    key={idx}
                    style={{
                      background: '#fff',
                      padding: '10px 12px',
                      borderRadius: 14,
                      marginBottom: 8,
                      fontSize: 14,
                    }}
                  >
                    {txt}
                  </div>
                ))
              )}
            </div>
          </div>
        </div>
      )}

      {tab === 'kvm' && (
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
      )}

      {tab === 'hw' && (
        <div className="soft-card">
          <h3>真实探测到的硬件直连链路 ({hwLinks.length})</h3>
          {hwLinks.length === 0 ? (
            <p style={{ color: 'var(--muted)' }}>未检测到已接入的物理 USB 数据线或可用蓝牙通道</p>
          ) : (
            hwLinks.map((l) => (
              <div key={l.link_id} style={{ background: '#fff', padding: 12, borderRadius: 18, marginBottom: 8 }}>
                <strong>{l.peer_name}</strong> · {l.bandwidth_label} — {l.status_text}
              </div>
            ))
          )}
          <button
            className="pill-btn primary"
            onClick={async () => {
              const res = await fetch(`${API_BASE}/ipc/hw.open_usb_tunnel`, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ enable_usb: !usbActive, strict: !usbActive }),
              }).then((r) => r.json());
              setToast(res.success ? '已更新硬件直连隧道状态' : res.message);
              await loadAll();
            }}
          >
            {usbActive ? '关闭 USB 隧道' : '检测并激活 USB 隧道'}
          </button>
        </div>
      )}

      {tab === 'settings' && (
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
                body: JSON.stringify({ device_name: deviceName, save_dir: saveDir }),
              });
              setToast('设置已保存');
            }}
          >
            保存本机偏好
          </button>
        </div>
      )}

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
              if (rtcState === 'idle' && !pairingUrl) {
                void generateQr();
              }
            }}
          >
            扫码
          </button>
          <button
            className="dock-fab"
            onClick={() => {
              if (rtcState === 'connected' && !peers.some(isPeerTrusted)) setSendMode('webrtc');
              stageFileRef.current?.click();
            }}
          >
            +
          </button>
          <button className={`dock-tab ${tab === 'kvm' ? 'active' : ''}`} onClick={() => setTab('kvm')}>
            跨屏
          </button>
          <button className={`dock-tab ${tab === 'hw' ? 'active' : ''}`} onClick={() => setTab('hw')}>
            直连
          </button>
        </nav>
      )}
    </div>
  );
}

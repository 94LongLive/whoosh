import { useEffect, useRef, useState } from 'react';
import QRCode from 'qrcode';
import { generateRoomKeyBase64Url, openSignalJson, sealSignalJson } from './crypto';

const CHUNK_SIZE = 256 * 1024;
const HIGH_WATERMARK = 4 * 1024 * 1024;
const LOW_WATERMARK = 1024 * 1024;
const ICE_TIMEOUT_MS = 8000;

interface TransferItemState {
  id: string;
  name: string;
  size: number;
  direction: 'send' | 'receive';
  progress: number;
  speedMbps: number;
  status: 'transferring' | 'completed' | 'failed';
}

interface NetConfig {
  signal_wss_url: string;
  stun_url: string;
  custom_turn_url: string;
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
  peerName: string;
  fileSummary: string;
  progressPct: number;
  receivedBytes: number;
  totalBytes: number;
  speedLabel: string;
  status: 'receiving' | 'completed' | 'failed';
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

const NET_STORAGE_KEY = 'whoosh.web.net_config.v1';

function defaultSignalWsUrl(): string {
  if (typeof window === 'undefined') return 'ws://127.0.0.1:8080/v1/ws';
  if (window.location.protocol === 'https:') {
    return `wss://${window.location.host}/v1/ws`;
  }
  const host = window.location.hostname || '127.0.0.1';
  return `ws://${host}:8080/v1/ws`;
}

function loadNetConfig(): NetConfig {
  const dynamicWsUrl = defaultSignalWsUrl();
  try {
    const raw = localStorage.getItem(NET_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as NetConfig;
      const host = typeof window !== 'undefined' ? window.location.hostname : '127.0.0.1';
      if (
        parsed.signal_wss_url === 'ws://127.0.0.1:8080/v1/ws' &&
        host &&
        host !== '127.0.0.1' &&
        host !== 'localhost'
      ) {
        return { ...parsed, signal_wss_url: dynamicWsUrl };
      }
      return parsed;
    }
  } catch {
    // ignore storage errors
  }
  return {
    signal_wss_url: dynamicWsUrl,
    stun_url: 'stun:stun.cloudflare.com:3478',
    custom_turn_url: '',
  };
}

export default function App() {
  const [netConfig, setNetConfig] = useState<NetConfig>(loadNetConfig);
  const [roomId, setRoomId] = useState<string>('');
  const [roomKey, setRoomKey] = useState<string>('');
  const [qrDataUrl, setQrDataUrl] = useState<string>('');
  const [ttlSecs, setTtlSecs] = useState<number>(300);
  const [peerLocked, setPeerLocked] = useState<boolean>(false);
  const [rtcConnected, setRtcConnected] = useState<boolean>(false);
  const [antiPeekBlur, setAntiPeekBlur] = useState<boolean>(false);
  const [quickText, setQuickText] = useState<string>('');
  const [receivedTexts, setReceivedTexts] = useState<string[]>([]);
  const [queue, setQueue] = useState<TransferItemState[]>([]);
  const [toast, setToast] = useState<string>('');
  const [modal, setModal] = useState<'none' | 'ice' | 'queue' | 'net' | 'staging' | 'receiving'>('none');
  const [iceReason, setIceReason] = useState<string>('');
  const [stagedFiles, setStagedFiles] = useState<StagedFile[]>([]);
  const [sendingBusy, setSendingBusy] = useState<boolean>(false);
  const [pendingRtcOffer, setPendingRtcOffer] = useState<PendingRtcOffer | null>(null);
  const [activeReceive, setActiveReceive] = useState<ActiveReceiveState | null>(null);

  const wsRef = useRef<WebSocket | null>(null);
  const pcRef = useRef<RTCPeerConnection | null>(null);
  const dcRef = useRef<RTCDataChannel | null>(null);
  const isCreatorRef = useRef<boolean>(true);
  const pendingCandidatesRef = useRef<RTCIceCandidateInit[]>([]);
  const iceTimerRef = useRef<number | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const rtcAcceptWaitersRef = useRef<Map<string, (accepted: boolean) => void>>(new Map());
  const rxBatchRef = useRef<{
    offerId: string;
    peerName: string;
    totalBytes: number;
    receivedTotal: number;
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

  const cleanupPeer = () => {
    if (iceTimerRef.current !== null) {
      window.clearTimeout(iceTimerRef.current);
      iceTimerRef.current = null;
    }
    dcRef.current?.close();
    pcRef.current?.close();
    dcRef.current = null;
    pcRef.current = null;
    pendingCandidatesRef.current = [];
    setRtcConnected(false);
  };

  const setupDataChannel = (dc: RTCDataChannel) => {
    dc.binaryType = 'arraybuffer';
    dc.bufferedAmountLowThreshold = LOW_WATERMARK;
    dcRef.current = dc;
    dc.onopen = () => {
      if (iceTimerRef.current !== null) {
        window.clearTimeout(iceTimerRef.current);
        iceTimerRef.current = null;
      }
      setRtcConnected(true);
      setToast('P2P 直连数据通道已打通（端到端加密）');
    };
    dc.onclose = () => setRtcConnected(false);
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
          setToast('收到对端实时文本片段');
        } else if (msg.type === 'file_offer' && msg.offerId && msg.files) {
          const totalBytes = msg.files.reduce((sum, f) => sum + (f.size || 0), 0);
          setPendingRtcOffer({
            offerId: msg.offerId,
            senderName: msg.senderName || 'whoosh! 对端',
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
            streamId = crypto.randomUUID();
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
              peerName: 'WebRTC 对端',
              totalBytes: msg.size ?? 0,
              receivedTotal: 0,
              startedAt: performance.now(),
            };
          }
          setActiveReceive((prev) => ({
            id: prev?.id || rxBatchRef.current!.offerId,
            peerName: prev?.peerName || 'WebRTC 对端',
            fileSummary: msg.name!,
            progressPct: prev?.progressPct ?? 0,
            receivedBytes: prev?.receivedBytes ?? 0,
            totalBytes: prev?.totalBytes || msg.size || 0,
            speedLabel: prev?.speedLabel || '0.0 MB/s',
            status: 'receiving',
          }));
          setQueue((q) => [
            {
              id: msg.name!,
              name: msg.name!,
              size: msg.size ?? 0,
              direction: 'receive',
              progress: 0,
              speedMbps: 0,
              status: 'transferring',
            },
            ...q,
          ]);
        } else if (msg.type === 'file_eof' && rxStateRef.current) {
          const rx = rxStateRef.current;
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
            const url = URL.createObjectURL(blob);
            const a = document.createElement('a');
            a.href = url;
            a.download = rx.name;
            a.click();
            URL.revokeObjectURL(url);
          }
          setQueue((q) =>
            q.map((it) => (it.name === rx.name ? { ...it, progress: 100, status: 'completed' } : it)),
          );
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
                  status: batchDone ? 'completed' : 'receiving',
                }
              : null,
          );
          rxStateRef.current = null;
          setToast(`已接收并保存 ${rx.name}`);
        }
      } else if (evt.data instanceof ArrayBuffer && rxStateRef.current) {
        const rx = rxStateRef.current;
        const chunk = new Uint8Array(evt.data);
        rx.received += chunk.byteLength;
        if (rx.writer) {
          await rx.writer.write(chunk);
        } else if (rx.streamId && navigator.serviceWorker?.controller) {
          navigator.serviceWorker.controller.postMessage(
            { type: 'PUSH_CHUNK', streamId: rx.streamId, chunk: evt.data, done: false },
            [evt.data],
          );
        } else {
          rx.chunks.push(chunk);
        }
        const secs = Math.max((performance.now() - rx.startedAt) / 1000, 0.001);
        const speed = rx.received / (1024 * 1024) / secs;
        const pct = rx.size > 0 ? Math.min(100, Math.round((rx.received * 100) / rx.size)) : 100;
        setQueue((q) =>
          q.map((it) =>
            it.name === rx.name ? { ...it, progress: pct, speedMbps: speed } : it,
          ),
        );
        if (rxBatchRef.current) {
          rxBatchRef.current.receivedTotal += chunk.byteLength;
          const b = rxBatchRef.current;
          const bSecs = Math.max((performance.now() - b.startedAt) / 1000, 0.001);
          const bSpeed = b.receivedTotal / (1024 * 1024) / bSecs;
          const bPct = b.totalBytes > 0 ? Math.min(100, Math.round((b.receivedTotal * 100) / b.totalBytes)) : 100;
          setActiveReceive((prev) =>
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
  };

  const createPeerConnection = (activeRoomId: string, secretKey: string, isInitiator: boolean) => {
    cleanupPeer();
    const iceServers: RTCIceServer[] = [{ urls: netConfig.stun_url }];
    if (netConfig.custom_turn_url.trim()) {
      iceServers.push({ urls: netConfig.custom_turn_url.trim() });
    }
    const pc = new RTCPeerConnection({ iceServers });
    pcRef.current = pc;

    iceTimerRef.current = window.setTimeout(() => {
      if (dcRef.current?.readyState !== 'open') {
        setIceReason('8000ms 内未完成直连 ICE 穿透，可能处于对称型 NAT 或跨隔离 Wi-Fi 网段。');
        setModal('ice');
      }
    }, ICE_TIMEOUT_MS);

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

  const connectSession = (existingRoom?: string, existingKey?: string) => {
    wsRef.current?.close();
    cleanupPeer();
    setPeerLocked(false);

    isCreatorRef.current = !existingRoom;
    const key = existingKey || generateRoomKeyBase64Url();
    setRoomKey(key);

    const ws = new WebSocket(netConfig.signal_wss_url);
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
        ttl_secs?: number;
        locked?: boolean;
        payload?: { sealed?: string };
        message?: string;
      };
      if (pkt.type === 'room_created' && pkt.room_id) {
        setRoomId(pkt.room_id);
        setTtlSecs(pkt.ttl_secs ?? 300);
        const fullUrl = `${window.location.origin}/?r=${pkt.room_id}#key=${key}`;
        const qr = await QRCode.toDataURL(fullUrl, { width: 220, margin: 1 });
        setQrDataUrl(qr);
      } else if (pkt.type === 'peer_joined' && pkt.room_id) {
        setRoomId(pkt.room_id);
        setPeerLocked(Boolean(pkt.locked));
        if (!pcRef.current) {
          createPeerConnection(pkt.room_id, key, isCreatorRef.current);
        }
      } else if (pkt.type === 'signal_relay' && pkt.payload?.sealed && pcRef.current) {
        try {
          const inner = await openSignalJson<{
            kind: string;
            sdp?: RTCSessionDescriptionInit;
            candidate?: RTCIceCandidateInit;
          }>(key, pkt.payload.sealed);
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
              const sealed = await sealSignalJson(key, { kind: 'sdp', sdp: ans });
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
          // ignore unauthenticated frames
        }
      } else if (pkt.type === 'error' && pkt.message) {
        setToast(pkt.message);
      }
    };

    ws.onerror = () => {
      setToast(`无法连接信令服务 ${netConfig.signal_wss_url}`);
    };
  };

  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    const r = params.get('r') || undefined;
    const hashMatch = window.location.hash.match(/key=([^&]+)/);
    const k = hashMatch ? hashMatch[1] : undefined;
    connectSession(r, k);

    const timer = window.setInterval(() => {
      setTtlSecs((s) => (s > 0 ? s - 1 : 0));
    }, 1000);
    return () => {
      window.clearInterval(timer);
      wsRef.current?.close();
      cleanupPeer();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Requirement 2: Always stage picked files into the staging list before sending
  const stagePickedFiles = (files: FileList | null) => {
    if (!files || files.length === 0) return;
    const additions: StagedFile[] = Array.from(files).map((file, idx) => ({
      id: `${Date.now()}_${idx}_${file.name}`,
      file,
    }));
    setStagedFiles((prev) => [...prev, ...additions]);
    setModal('staging');
  };

  const confirmSendStaged = async () => {
    if (stagedFiles.length === 0 || sendingBusy) return;
    const dc = dcRef.current;
    if (!dc || dc.readyState !== 'open') {
      setToast('请先由对端扫码建立 P2P 连接后再发送文件');
      return;
    }
    setSendingBusy(true);
    const offerId = `web_tx_${Date.now()}`;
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
          senderName: 'whoosh! Web',
          files: filesMeta,
        }),
      );
      setToast('已发送接收请求，等待对端点击接收…');
    });

    if (!accepted) {
      setSendingBusy(false);
      setToast('对端拒收或确认超时');
      return;
    }

    for (const { file } of stagedFiles) {
      if (file.size > 500 * 1024 * 1024 && !('showSaveFilePicker' in window)) {
        setToast('提示：当前浏览器不支持磁盘流写 API，>500MB 文件将走 Service Worker 流通道');
      }
      dc.send(JSON.stringify({ type: 'file_meta', name: file.name, size: file.size }));
      setQueue((q) => [
        {
          id: file.name,
          name: file.name,
          size: file.size,
          direction: 'send',
          progress: 0,
          speedMbps: 0,
          status: 'transferring',
        },
        ...q,
      ]);
      const started = performance.now();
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
        const slice = file.slice(offset, offset + CHUNK_SIZE);
        const buf = await slice.arrayBuffer();
        dc.send(buf);
        offset += buf.byteLength;
        const secs = Math.max((performance.now() - started) / 1000, 0.001);
        const mbps = offset / (1024 * 1024) / secs;
        const pct = file.size > 0 ? Math.min(100, Math.round((offset * 100) / file.size)) : 100;
        setQueue((q) =>
          q.map((it) => (it.name === file.name ? { ...it, progress: pct, speedMbps: mbps } : it)),
        );
        if (file.size > CHUNK_SIZE * 2) {
          await new Promise((r) => setTimeout(r, 15));
        }
      }
      dc.send(JSON.stringify({ type: 'file_eof', name: file.name }));
      setQueue((q) =>
        q.map((it) => (it.name === file.name ? { ...it, progress: 100, status: 'completed' } : it)),
      );
    }
    setStagedFiles([]);
    setSendingBusy(false);
    setModal('none');
    setToast(`已端到端发送 ${filesMeta.length} 个文件`);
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
        peerName: offer.senderName,
        fileSummary: summary,
        progressPct: 0,
        receivedBytes: 0,
        totalBytes: offer.totalBytes,
        speedLabel: '0.0 MB/s',
        status: 'receiving',
      });
      setModal('receiving');
    } else {
      setToast('已拒收文件请求');
    }
  };

  const sendSnippet = () => {
    if (!quickText.trim()) return;
    if (dcRef.current?.readyState !== 'open') {
      setToast('尚未连接到对端 WebRTC DataChannel');
      return;
    }
    dcRef.current.send(JSON.stringify({ type: 'text', text: quickText }));
    setToast('文本片段已端到端直传');
    setQuickText('');
  };

  const saveNetSettings = () => {
    localStorage.setItem(NET_STORAGE_KEY, JSON.stringify(netConfig));
    setToast('网络与自定义服务器配置已保存到本地');
    setModal('none');
    connectSession();
  };

  const pairingUrl = roomId ? `${window.location.origin}/?r=${roomId}#key=${roomKey}` : '';

  return (
    <main className="portal-shell">
      <header className="topbar">
        <div>
          <h1 style={{ margin: 0, fontSize: 28 }}>whoosh! Web</h1>
          <small style={{ color: 'var(--text-secondary)' }}>
            零知识 P2P 直连 · `#key` 仅保留于本地浏览器 URL Fragment
          </small>
        </div>
        <div style={{ display: 'flex', gap: 10 }}>
          <button className="pill-btn" onClick={() => setModal('queue')}>
            传输队列 · {queue.length}
          </button>
          <button className="pill-btn" onClick={() => setModal('ice')}>
            ICE 诊断
          </button>
          <button className="pill-btn primary" onClick={() => setModal('net')}>
            网络与 TURN 设置
          </button>
        </div>
      </header>

      {activeReceive && modal !== 'receiving' ? (
        <div
          data-testid="web-top-receive-bar"
          onClick={() => setModal('receiving')}
          style={{
            marginBottom: 16,
            padding: '10px 16px',
            borderRadius: 16,
            background: '#d0f0dc',
            cursor: 'pointer',
          }}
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
              <span style={{ fontSize: 12, fontWeight: 700, color: '#638ceb' }}>查看接收进度 ›</span>
              {activeReceive.status !== 'receiving' && (
                <button
                  className="pill-btn"
                  style={{ padding: '4px 10px', fontSize: 12 }}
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
          <div
            style={{
              height: 6,
              borderRadius: 9999,
              background: 'rgba(255,255,255,0.75)',
              overflow: 'hidden',
              marginTop: 8,
            }}
          >
            <div
              style={{
                height: '100%',
                width: `${Math.max(4, activeReceive.progressPct)}%`,
                background: '#638ceb',
                transition: 'width 160ms ease',
              }}
            />
          </div>
        </div>
      ) : (
        toast && (
          <div
            style={{
              marginBottom: 16,
              padding: '10px 16px',
              borderRadius: 16,
              background: '#d0f0dc',
              fontWeight: 700,
            }}
          >
            {toast}
          </div>
        )
      )}

      {pendingRtcOffer && (
        <div
          className="pastel-panel"
          style={{ marginBottom: 16, padding: 18 }}
        >
          <strong>
            收到对端文件传输请求：{pendingRtcOffer.senderName}（{pendingRtcOffer.files.length} 个文件 ·{' '}
            {formatBytes(pendingRtcOffer.totalBytes)}）
          </strong>
          <div style={{ fontSize: 13, color: 'var(--text-secondary)', margin: '6px 0 10px' }}>
            {pendingRtcOffer.files.map((f) => f.name).join('、')}
          </div>
          <div style={{ display: 'flex', gap: 10 }}>
            <button
              className="pill-btn primary"
              data-testid="web-accept-receive-btn"
              onClick={() => respondRtcOffer(true)}
            >
              接收
            </button>
            <button className="pill-btn" onClick={() => respondRtcOffer(false)}>
              拒收
            </button>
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

      {modal === 'receiving' && activeReceive ? (
        <section className="pastel-panel" data-testid="web-receive-screen" style={{ padding: 24 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 14 }}>
            <button
              className="pill-btn"
              data-testid="web-receive-back-btn"
              onClick={() => setModal('none')}
            >
              ← 返回
            </button>
            <span style={{ fontSize: 28, fontWeight: 800, color: '#638ceb' }}>
              {activeReceive.progressPct}%
            </span>
          </div>
          <h2 style={{ margin: '0 0 6px' }}>{activeReceive.fileSummary}</h2>
          <div style={{ fontSize: 13, color: 'var(--text-secondary)', marginBottom: 14 }}>
            来自 {activeReceive.peerName} · {formatBytes(activeReceive.receivedBytes)} /{' '}
            {formatBytes(activeReceive.totalBytes)} · {activeReceive.speedLabel}
          </div>
          <div
            style={{
              height: 12,
              borderRadius: 9999,
              background: 'rgba(255,255,255,0.8)',
              overflow: 'hidden',
              marginBottom: 18,
            }}
          >
            <div
              style={{
                height: '100%',
                width: `${Math.max(4, activeReceive.progressPct)}%`,
                background: '#638ceb',
                transition: 'width 160ms ease',
              }}
            />
          </div>
          <button className="pill-btn" onClick={() => setModal('none')}>
            返回主界面（后台继续接收并挂起进度条）
          </button>
        </section>
      ) : modal === 'staging' ? (
        <section className="soft-panel" data-testid="web-staged-list" style={{ padding: 24 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 14, flexWrap: 'wrap', gap: 10 }}>
            <div>
              <button className="pill-btn" onClick={() => setModal('none')} style={{ marginRight: 10 }}>
                ← 返回
              </button>
              <strong style={{ fontSize: 20 }}>
                待发送文件清单（{stagedFiles.length} 项 · {formatBytes(stagedFiles.reduce((s, f) => s + f.file.size, 0))}）
              </strong>
            </div>
            <div style={{ display: 'flex', gap: 8 }}>
              <button
                className="pill-btn"
                data-testid="web-add-more-btn"
                onClick={() => fileInputRef.current?.click()}
              >
                + 继续添加文件
              </button>
              <button className="pill-btn" onClick={() => setStagedFiles([])}>
                清空列表
              </button>
            </div>
          </div>
          {stagedFiles.length === 0 ? (
            <p style={{ color: 'var(--text-secondary)' }}>暂无待发送文件</p>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8, marginBottom: 16 }}>
              {stagedFiles.map((item, idx) => (
                <div
                  key={item.id}
                  data-testid="web-staged-item"
                  style={{
                    background: '#fff',
                    padding: '12px 16px',
                    borderRadius: 16,
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                  }}
                >
                  <div>
                    <strong>{item.file.name}</strong>
                    <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                      {formatBytes(item.file.size)}
                    </div>
                  </div>
                  <button
                    className="pill-btn"
                    data-testid={`web-remove-staged-${idx}`}
                    onClick={() => setStagedFiles((prev) => prev.filter((x) => x.id !== item.id))}
                  >
                    移除
                  </button>
                </div>
              ))}
            </div>
          )}
          <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 10 }}>
            <button className="pill-btn" onClick={() => setModal('none')}>
              暂不发送
            </button>
            <button
              className="pill-btn primary"
              data-testid="web-confirm-send-btn"
              disabled={stagedFiles.length === 0 || sendingBusy}
              onClick={() => void confirmSendStaged()}
            >
              {sendingBusy ? '正在发送中…' : `确认发送 (${stagedFiles.length})`}
            </button>
          </div>
        </section>
      ) : (
        <section className="grid-asymmetric">
        <div className="pastel-panel">
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
            <strong>{peerLocked ? '房间已锁定（双端接入）' : '端到端扫码安全房'}</strong>
            <button className="pill-btn" onClick={() => setAntiPeekBlur((v) => !v)}>
              {antiPeekBlur ? '解除防窥' : '防窥锁定'}
            </button>
          </div>
          <div style={{ margin: '18px 0', textAlign: 'center' }}>
            {qrDataUrl ? (
              <img
                src={qrDataUrl}
                alt="whoosh! Pairing QR"
                style={{
                  width: 210,
                  height: 210,
                  borderRadius: 24,
                  background: '#fff',
                  padding: 10,
                  filter: antiPeekBlur || peerLocked ? 'blur(10px)' : 'none',
                  transition: 'filter 200ms ease',
                }}
              />
            ) : (
              <div style={{ padding: 48, color: 'var(--text-secondary)' }}>
                正在生成 128-bit 安全房间二维码…
              </div>
            )}
          </div>
          <div data-testid="rtc-status" style={{ fontSize: 13, fontWeight: 700 }}>
            剩余有效期 {ttlSecs}s · {rtcConnected ? 'WebRTC DataChannel 已就绪' : '等待对端扫码接入'}
          </div>
          <div
            data-testid="pairing-url"
            data-full-url={pairingUrl}
            style={{ fontSize: 12, color: 'var(--text-secondary)', wordBreak: 'break-all', marginTop: 4 }}
          >
            {pairingUrl || '未建房'}
          </div>
          <div style={{ display: 'flex', gap: 10, marginTop: 14 }}>
            <button
              className="pill-btn primary"
              onClick={() => {
                if (pairingUrl) {
                  void navigator.clipboard?.writeText(pairingUrl);
                  setToast('已复制完整零知识配对链接');
                }
              }}
            >
              复制配对链接
            </button>
            <button className="pill-btn" onClick={() => connectSession()}>
              刷新房间二维码
            </button>
          </div>
        </div>

        <div className="soft-panel">
          <h2 style={{ marginTop: 0 }}>
            {rtcConnected ? 'P2P 直连已就绪，选择文件或拖放互传' : '等待手机/电脑扫码接入房间'}
          </h2>
          <p style={{ color: 'var(--text-secondary)' }}>
            全部信令负载使用 `#key` + WebCrypto AES-GCM 端到端加密，文件直接 P2P 分块传送，不经过任何官方中转服务器。
          </p>
          <textarea
            data-testid="quick-text-input"
            value={quickText}
            onChange={(e) => setQuickText(e.target.value)}
            placeholder="输入文本片段，连接后可点对点实时直传..."
            rows={4}
            style={{
              width: '100%',
              borderRadius: 18,
              border: 'none',
              padding: 14,
              marginBottom: 12,
              fontFamily: 'inherit',
            }}
          />
          <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap' }}>
            <button className="pill-btn primary" onClick={() => fileInputRef.current?.click()}>
              选择文件加入待发清单
            </button>
            {stagedFiles.length > 0 && (
              <button className="pill-btn" onClick={() => setModal('staging')}>
                待发清单 ({stagedFiles.length})
              </button>
            )}
            <button data-testid="send-text-btn" className="pill-btn" onClick={sendSnippet}>
              发送文本片段
            </button>
          </div>
          {receivedTexts.length > 0 && (
            <div data-testid="received-text-list" style={{ marginTop: 14 }}>
              <strong>已收到对端实时文本：</strong>
              {receivedTexts.map((t, idx) => (
                <div
                  key={idx}
                  style={{
                    marginTop: 6,
                    padding: '8px 12px',
                    borderRadius: 12,
                    background: '#fff',
                  }}
                >
                  {t}
                </div>
              ))}
            </div>
          )}
        </div>
        </section>
      )}

      {modal === 'ice' && (
        <div className="modal-backdrop" onClick={() => setModal('none')}>
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <h3>8000ms ICE 穿透诊断</h3>
            <p>{iceReason || '当前网络下若无法 P2P 直连，建议两端切换同一 Wi-Fi / 个人热点，或在设置中填写自定义 TURN 服务器。'}</p>
            <button className="pill-btn primary" onClick={() => setModal('net')}>
              去配置自定义 TURN
            </button>
          </div>
        </div>
      )}

      {modal === 'queue' && (
        <div className="modal-backdrop" onClick={() => setModal('none')}>
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <h3>流式传输任务队列</h3>
            {queue.length === 0 && receivedTexts.length === 0 ? (
              <p style={{ color: 'var(--text-secondary)' }}>当前暂无收发记录</p>
            ) : (
              <>
                {queue.map((item) => (
                  <div key={item.id} style={{ padding: '8px 0', borderBottom: '1px solid #eef0f6' }}>
                    <strong>{item.name}</strong> ({item.direction}) · {item.progress}% ·{' '}
                    {item.speedMbps.toFixed(1)} MB/s
                  </div>
                ))}
                {receivedTexts.map((t, i) => (
                  <div key={i} style={{ padding: '8px 0', color: 'var(--text-secondary)' }}>
                    收到文本：{t}
                  </div>
                ))}
              </>
            )}
            <div style={{ marginTop: 12 }}>
              <button className="pill-btn" onClick={() => setModal('none')}>
                关闭抽屉
              </button>
            </div>
          </div>
        </div>
      )}

      {modal === 'net' && (
        <div className="modal-backdrop" onClick={() => setModal('none')}>
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <h3>自定义信令与 STUN / TURN</h3>
            <label style={{ display: 'block', marginBottom: 8 }}>
              WSS 信令：
              <input
                value={netConfig.signal_wss_url}
                onChange={(e) => setNetConfig({ ...netConfig, signal_wss_url: e.target.value })}
                style={{ width: '100%' }}
              />
            </label>
            <label style={{ display: 'block', marginBottom: 8 }}>
              STUN 地址：
              <input
                value={netConfig.stun_url}
                onChange={(e) => setNetConfig({ ...netConfig, stun_url: e.target.value })}
                style={{ width: '100%' }}
              />
            </label>
            <label style={{ display: 'block', marginBottom: 14 }}>
              自定义 TURN（可选）：
              <input
                value={netConfig.custom_turn_url}
                onChange={(e) => setNetConfig({ ...netConfig, custom_turn_url: e.target.value })}
                style={{ width: '100%' }}
              />
            </label>
            <button className="pill-btn primary" onClick={saveNetSettings}>
              保存网络配置并重连
            </button>
          </div>
        </div>
      )}
    </main>
  );
}

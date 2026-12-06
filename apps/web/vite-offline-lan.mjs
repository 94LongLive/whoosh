import crypto from 'node:crypto';
import dgram from 'node:dgram';
import os from 'node:os';

const WS_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';

function isPrivateLanIpv4(ip) {
  const parts = ip.split('.').map(Number);
  if (parts.length !== 4 || parts.some((n) => Number.isNaN(n))) return false;
  if (parts[0] === 10) return true;
  if (parts[0] === 172 && parts[1] >= 16 && parts[1] <= 31) return true;
  return parts[0] === 192 && parts[1] === 168;
}

function stripZoneId(ip) {
  const idx = ip.indexOf('%');
  return idx >= 0 ? ip.slice(0, idx) : ip;
}

function isUsableLocalIpv6(ip) {
  const clean = stripZoneId(ip).toLowerCase();
  if (!clean || !clean.includes(':') || clean === '::1') return false;
  if (clean.startsWith('fe80:')) return false;
  return true;
}

export function collectLocalLanIpv4s() {
  const ifaces = os.networkInterfaces();
  const preferred = [];
  const other = [];
  const seen = new Set();

  for (const [name, list] of Object.entries(ifaces)) {
    if (!Array.isArray(list)) continue;
    const lowerName = name.toLowerCase();
    for (const addr of list) {
      if (!addr || addr.internal) continue;
      if (addr.family === 'IPv4') {
        const ip = addr.address;
        if (!ip || ip.startsWith('127.') || ip.startsWith('169.254.') || seen.has(ip)) continue;
        seen.add(ip);
        const item = { ip, kind: 'lan', label: `${name} (${ip})` };
        if (
          isPrivateLanIpv4(ip) &&
          (lowerName.startsWith('en') || lowerName.startsWith('wlan') || lowerName.startsWith('eth'))
        ) {
          preferred.push(item);
        } else {
          other.push(item);
        }
      } else if (addr.family === 'IPv6') {
        const ip = stripZoneId(addr.address);
        if (!isUsableLocalIpv6(ip) || seen.has(ip)) continue;
        seen.add(ip);
        other.push({ ip, kind: 'lan', label: `${name} (${ip})` });
      }
    }
  }
  return [...preferred, ...other];
}

function probePublicIpViaStun(host = 'stun.cloudflare.com', port = 3478, timeoutMs = 1400) {
  return new Promise((resolve) => {
    let settled = false;
    const sock = dgram.createSocket('udp4');
    const finish = (ip) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        sock.close();
      } catch {
        // ignore
      }
      resolve(ip);
    };
    const timer = setTimeout(() => finish(null), timeoutMs);
    const txId = crypto.randomBytes(12);
    const req = Buffer.alloc(20);
    req.writeUInt16BE(0x0001, 0); // Binding Request
    req.writeUInt16BE(0, 2);
    req.writeUInt32BE(0x2112a442, 4); // Magic Cookie
    txId.copy(req, 8);

    sock.on('error', () => finish(null));
    sock.on('message', (msg) => {
      if (msg.length < 20 || !msg.subarray(8, 20).equals(txId)) return;
      const attrsEnd = Math.min(msg.length, 20 + msg.readUInt16BE(2));
      let pos = 20;
      while (pos + 4 <= attrsEnd) {
        const attrType = msg.readUInt16BE(pos);
        const attrLen = msg.readUInt16BE(pos + 2);
        const valStart = pos + 4;
        if (valStart + attrLen > attrsEnd) break;
        if ((attrType === 0x0020 || attrType === 0x0001) && attrLen >= 8 && msg[valStart + 1] === 0x01) {
          const xorMask = attrType === 0x0020 ? [0x21, 0x12, 0xa4, 0x42] : [0, 0, 0, 0];
          const ip = [
            msg[valStart + 4] ^ xorMask[0],
            msg[valStart + 5] ^ xorMask[1],
            msg[valStart + 6] ^ xorMask[2],
            msg[valStart + 7] ^ xorMask[3],
          ].join('.');
          if (!isPrivateLanIpv4(ip) && !ip.startsWith('127.') && !ip.startsWith('0.')) {
            finish(ip);
            return;
          }
        }
        pos = valStart + ((attrLen + 3) & ~3);
      }
      finish(null);
    });
    try {
      sock.send(req, port, host);
    } catch {
      finish(null);
    }
  });
}

async function detectPublicIp() {
  const stunTargets = [
    ['stun.cloudflare.com', 3478],
    ['stun.l.google.com', 19302],
  ];
  for (const [h, p] of stunTargets) {
    const ip = await probePublicIpViaStun(h, p, 1200);
    if (ip) return { publicIp: ip, source: `STUN (${h})` };
  }
  try {
    const ctrl = new AbortController();
    const t = setTimeout(() => ctrl.abort(), 1600);
    const res = await fetch('https://api64.ipify.org?format=json', { signal: ctrl.signal });
    clearTimeout(t);
    if (res.ok) {
      const json = await res.json();
      const ip = String(json?.ip || '').trim();
      if (ip && !isPrivateLanIpv4(ip) && !ip.startsWith('127.')) {
        return { publicIp: ip, source: 'HTTPS API (ipify)' };
      }
    }
  } catch {
    // Offline or blocked
  }
  return null;
}

function encodeWsFrame(opcode, payloadBuf) {
  const len = payloadBuf.length;
  let header;
  if (len < 126) {
    header = Buffer.alloc(2);
    header[0] = 0x80 | opcode;
    header[1] = len;
  } else if (len <= 0xffff) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | opcode;
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | opcode;
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([header, payloadBuf]);
}

function createOfflineSignalingHub() {
  const clients = new Map(); // connId -> { id, socket, peer, sendJson }
  const rooms = new Map(); // roomId -> { members: Set<string>, locked: boolean, createdAt: number }

  const genRoomId = () => crypto.randomBytes(12).toString('base64url');

  const broadcastPeers = () => {
    const peerList = [];
    for (const c of clients.values()) {
      if (c.peer && c.peer.peer_id) {
        peerList.push({
          ...c.peer,
          online: true,
        });
      }
    }
    for (const c of clients.values()) {
      const others = c.peer?.peer_id
        ? peerList.filter((p) => p.peer_id !== c.peer.peer_id)
        : peerList;
      c.sendJson({ type: 'peers_snapshot', peers: others });
    }
  };

  const leaveRoom = (connId) => {
    const c = clients.get(connId);
    if (c) c.joinedRoomId = null;
    for (const [roomId, room] of rooms.entries()) {
      if (room.members.delete(connId)) {
        room.locked = room.members.size >= 2;
        if (room.members.size === 0) {
          rooms.delete(roomId);
        }
      }
    }
  };

  const handlePacket = (client, rawText) => {
    let pkt;
    try {
      pkt = JSON.parse(rawText);
    } catch {
      return;
    }
    if (!pkt || typeof pkt.type !== 'string') return;

    if (pkt.type === 'announce_peer') {
      const pid = String(pkt.peer_id || '').trim();
      if (!pid) return;
      client.peer = {
        peer_id: pid,
        display_name: String(pkt.display_name || 'Web 设备'),
        device_type: String(pkt.device_type || 'web'),
        fingerprint: String(pkt.fingerprint || ''),
      };
      broadcastPeers();
      return;
    }

    if (pkt.type === 'create_room') {
      leaveRoom(client.id);
      const roomId = genRoomId();
      rooms.set(roomId, {
        members: new Set([client.id]),
        locked: false,
        createdAt: Date.now(),
      });
      client.joinedRoomId = roomId;
      client.sendJson({
        type: 'room_created',
        room_id: roomId,
        ttl_secs: 300,
      });
      return;
    }

    if (pkt.type === 'join_room') {
      const roomId = String(pkt.room_id || '').trim();
      const peerRole = String(pkt.peer_role || 'guest');
      const room = rooms.get(roomId);
      if (!room) {
        // Also allow deterministic join if host has not registered yet or create ad-hoc
        rooms.set(roomId, {
          members: new Set([client.id]),
          locked: false,
          createdAt: Date.now(),
        });
        client.joinedRoomId = roomId;
        client.sendJson({
          type: 'room_created',
          room_id: roomId,
          ttl_secs: 300,
        });
        return;
      }
      if (room.members.size >= 2 && !room.members.has(client.id)) {
        client.sendJson({ type: 'error', message: '该房间已双端锁定' });
        return;
      }
      leaveRoom(client.id);
      room.members.add(client.id);
      room.locked = room.members.size >= 2;
      client.joinedRoomId = roomId;
      for (const memberId of room.members) {
        clients.get(memberId)?.sendJson({
          type: 'peer_joined',
          room_id: roomId,
          locked: room.locked,
          peer_role: peerRole,
        });
      }
      return;
    }

    if (pkt.type === 'direct_pair_invite') {
      const targetPeerId = String(pkt.target_peer_id || '').trim();
      const secretKey = String(pkt.secret_key || '').trim();
      if (!targetPeerId || !secretKey) return;
      let targetClient = null;
      for (const c of clients.values()) {
        if (c.peer?.peer_id === targetPeerId) {
          targetClient = c;
          break;
        }
      }
      if (!targetClient) {
        client.sendJson({ type: 'error', message: '目标浏览器标签页已离线，请刷新后重试' });
        return;
      }
      leaveRoom(client.id);
      const roomId = genRoomId();
      rooms.set(roomId, {
        members: new Set([client.id]),
        locked: false,
        createdAt: Date.now(),
      });
      client.joinedRoomId = roomId;
      client.sendJson({
        type: 'direct_pair_ready',
        room_id: roomId,
        secret_key: secretKey,
      });
      targetClient.sendJson({
        type: 'direct_pair_invite',
        room_id: roomId,
        secret_key: secretKey,
        from_peer: client.peer || { peer_id: client.id, display_name: '局域网浏览器' },
      });
      return;
    }

    if (pkt.type === 'signal_relay') {
      const roomId = String(pkt.room_id || '').trim();
      const room = rooms.get(roomId);
      if (!room) return;
      for (const memberId of room.members) {
        if (memberId !== client.id) {
          clients.get(memberId)?.sendJson({
            type: 'signal_relay',
            room_id: roomId,
            payload: pkt.payload,
          });
        }
      }
      return;
    }

    // Room direct-bridge text frames (Mobile App <-> Web browser over /v1/ws)
    if (
      client.joinedRoomId &&
      ['web_hello', 'peer_hello', 'rtc_pair_decision', 'file_offer', 'file_accept', 'file_meta', 'file_eof', 'file_cancel'].includes(
        pkt.type,
      )
    ) {
      const room = rooms.get(client.joinedRoomId);
      if (!room) return;
      for (const memberId of room.members) {
        if (memberId !== client.id) {
          clients.get(memberId)?.sendText(rawText);
        }
      }
    }
  };

  const attachToHttpServer = (httpServer) => {
    if (!httpServer || httpServer.__whooshWsAttached) return;
    httpServer.__whooshWsAttached = true;

    httpServer.on('upgrade', (req, socket, head) => {
      let pathname = '/';
      try {
        pathname = new URL(req.url || '/', 'http://localhost').pathname;
      } catch {
        return;
      }
      if (pathname !== '/v1/ws') {
        return; // Let Vite HMR handle other WebSocket paths
      }

      const key = req.headers['sec-websocket-key'];
      if (typeof key !== 'string' || !key) {
        socket.destroy();
        return;
      }
      const accept = crypto.createHash('sha1').update(key + WS_GUID).digest('base64');
      socket.write(
        [
          'HTTP/1.1 101 Switching Protocols',
          'Upgrade: websocket',
          'Connection: Upgrade',
          `Sec-WebSocket-Accept: ${accept}`,
          '\r\n',
        ].join('\r\n'),
      );

      const connId = crypto.randomUUID();
      let closed = false;
      const sendText = (raw) => {
        if (closed || socket.destroyed) return;
        try {
          socket.write(encodeWsFrame(0x1, Buffer.from(raw, 'utf8')));
        } catch {
          // ignore broken pipe
        }
      };
      const sendJson = (obj) => sendText(JSON.stringify(obj));
      const sendBinary = (buf) => {
        if (closed || socket.destroyed) return;
        try {
          socket.write(encodeWsFrame(0x2, buf));
        } catch {
          // ignore broken pipe
        }
      };

      const client = { id: connId, socket, peer: null, joinedRoomId: null, sendJson, sendText, sendBinary };
      clients.set(connId, client);

      let recvBuf = head && head.length > 0 ? Buffer.from(head) : Buffer.alloc(0);
      let fragOpcode = 0;
      let fragParts = [];

      const cleanup = () => {
        if (closed) return;
        closed = true;
        const hadPeer = Boolean(client.peer);
        clients.delete(connId);
        leaveRoom(connId);
        if (hadPeer) broadcastPeers();
      };

      const drainFrames = () => {
        while (recvBuf.length >= 2) {
          const b0 = recvBuf[0];
          const b1 = recvBuf[1];
          const fin = (b0 & 0x80) !== 0;
          const opcode = b0 & 0x0f;
          const masked = (b1 & 0x80) !== 0;
          let payloadLen = b1 & 0x7f;
          let offset = 2;

          if (payloadLen === 126) {
            if (recvBuf.length < 4) return;
            payloadLen = recvBuf.readUInt16BE(2);
            offset = 4;
          } else if (payloadLen === 127) {
            if (recvBuf.length < 10) return;
            payloadLen = Number(recvBuf.readBigUInt64BE(2));
            offset = 10;
          }

          if (masked && recvBuf.length < offset + 4) return;
          const maskKey = masked ? recvBuf.subarray(offset, offset + 4) : null;
          if (masked) offset += 4;

          if (recvBuf.length < offset + payloadLen) return;
          const payload = Buffer.from(recvBuf.subarray(offset, offset + payloadLen));
          recvBuf = recvBuf.subarray(offset + payloadLen);

          if (maskKey) {
            for (let i = 0; i < payload.length; i++) {
              payload[i] ^= maskKey[i & 3];
            }
          }

          if (opcode === 0x8) {
            try {
              socket.write(encodeWsFrame(0x8, Buffer.alloc(0)));
              socket.end();
            } catch {
              // ignore
            }
            cleanup();
            return;
          }
          if (opcode === 0x9) {
            try {
              socket.write(encodeWsFrame(0xa, payload));
            } catch {
              // ignore
            }
            continue;
          }
          if (opcode === 0xa) {
            continue;
          }

          if (opcode === 0x1 || opcode === 0x2) {
            fragOpcode = opcode;
            fragParts = [payload];
          } else if (opcode === 0x0 && fragOpcode !== 0) {
            fragParts.push(payload);
          }

          if (fin && fragOpcode === 0x1) {
            const text = Buffer.concat(fragParts).toString('utf8');
            fragOpcode = 0;
            fragParts = [];
            handlePacket(client, text);
          } else if (fin && fragOpcode === 0x2) {
            const bin = Buffer.concat(fragParts);
            fragOpcode = 0;
            fragParts = [];
            if (client.joinedRoomId) {
              const room = rooms.get(client.joinedRoomId);
              if (room) {
                for (const memberId of room.members) {
                  if (memberId !== client.id) {
                    clients.get(memberId)?.sendBinary(bin);
                  }
                }
              }
            }
          } else if (fin) {
            fragOpcode = 0;
            fragParts = [];
          }
        }
      };

      socket.on('data', (chunk) => {
        recvBuf = recvBuf.length === 0 ? chunk : Buffer.concat([recvBuf, chunk]);
        drainFrames();
      });
      socket.on('close', cleanup);
      socket.on('error', cleanup);
      drainFrames();
    });
  };

  return { attachToHttpServer };
}

export function whooshOfflineLanPlugin() {
  const hub = createOfflineSignalingHub();

  const setCors = (res) => {
    res.setHeader('Access-Control-Allow-Origin', '*');
    res.setHeader('Access-Control-Allow-Methods', 'GET, POST, OPTIONS');
    res.setHeader('Access-Control-Allow-Headers', '*');
    res.setHeader('Access-Control-Allow-Private-Network', 'true');
  };

  const installMiddlewares = (server) => {
    server.middlewares.use('/v1/lan-info', (req, res) => {
      setCors(res);
      if (req.method === 'OPTIONS') {
        res.statusCode = 204;
        res.end();
        return;
      }
      const addr = server.httpServer?.address();
      const wsPort = addr && typeof addr === 'object' ? addr.port : 5133;
      const lanIps = collectLocalLanIpv4s();
      res.setHeader('Content-Type', 'application/json; charset=utf-8');
      res.end(
        JSON.stringify({
          success: true,
          lanIps,
          defaultLanIp: lanIps[0]?.ip || '',
          wsPort,
        }),
      );
    });
    server.middlewares.use('/v1/public-ip', async (req, res) => {
      setCors(res);
      if (req.method === 'OPTIONS') {
        res.statusCode = 204;
        res.end();
        return;
      }
      const result = await detectPublicIp();
      res.setHeader('Content-Type', 'application/json; charset=utf-8');
      res.end(
        JSON.stringify(
          result
            ? { success: true, publicIp: result.publicIp, source: result.source }
            : { success: false, publicIp: '', source: '' },
        ),
      );
    });
    server.middlewares.use('/v1/health', (req, res) => {
      setCors(res);
      if (req.method === 'OPTIONS') {
        res.statusCode = 204;
        res.end();
        return;
      }
      const addr = server.httpServer?.address();
      const wsPort = addr && typeof addr === 'object' ? addr.port : 5133;
      res.setHeader('Content-Type', 'application/json; charset=utf-8');
      res.end(
        JSON.stringify({
          code: 0,
          success: true,
          data: {
            status: 'ok',
            service: 'whoosh-web-hub',
            device_type: 'web_hub',
            ws_port: wsPort,
          },
        }),
      );
    });
    server.middlewares.use('/v1/web/hello', (req, res) => {
      setCors(res);
      if (req.method === 'OPTIONS') {
        res.statusCode = 204;
        res.end();
        return;
      }
      const addr = server.httpServer?.address();
      const wsPort = addr && typeof addr === 'object' ? addr.port : 5133;
      res.setHeader('Content-Type', 'application/json; charset=utf-8');
      res.end(
        JSON.stringify({
          success: true,
          peer_id: 'web_hub',
          display_name: 'Whoosh 网页端节点',
          device_type: 'web_hub',
          fingerprint: '',
          tcp_port: 0,
          ws_port: wsPort,
        }),
      );
    });
    hub.attachToHttpServer(server.httpServer);
  };

  return {
    name: 'whoosh-offline-lan-signaling',
    configureServer(server) {
      installMiddlewares(server);
    },
    configurePreviewServer(server) {
      installMiddlewares(server);
    },
  };
}

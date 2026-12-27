// Диагностика WS Hyperliquid: меряем реальные интервалы сообщений,
// отвечает ли сервер на прикладной ping (как делает trader-market).
// Использование: node _diag_ws_hl.js <wss_url> <dur_ms> <out_file>
const fs = require('fs');
const url = process.argv[2] || 'wss://api.hyperliquid-testnet.xyz/ws';
const durMs = parseInt(process.argv[3] || '720000', 10);
const out = process.argv[4] || 'ws_diag.log';

const ws = new WebSocket(url);
const t0 = Date.now();
let last = Date.now();
let count = 0;
const perChannel = {};
let pingsSent = 0, pongLike = 0;

function log(m) {
  const line = `${((Date.now() - t0) / 1000).toFixed(1).padStart(7)}s ${m}`;
  fs.appendFileSync(out, line + '\n');
}

ws.addEventListener('open', () => {
  log('OPEN ' + url);
  for (const kind of ['bbo', 'activeAssetCtx']) {
    ws.send(JSON.stringify({ method: 'subscribe', subscription: { type: kind, coin: 'BTC' } }));
  }
  const pingTimer = setInterval(() => {
    if (ws.readyState === 1) {
      ws.send(JSON.stringify({ method: 'ping' }));
      pingsSent++;
      log(`PING sent (всего ${pingsSent})`);
    }
  }, 30000);
  // минутная сводка
  const statsTimer = setInterval(() => {
    log(`STATS msg_total=${count} pings=${pingsSent} pong_like=${pongLike} perChannel=${JSON.stringify(perChannel)}`);
  }, 60000);
  setTimeout(() => {
    clearInterval(pingTimer); clearInterval(statsTimer);
    log(`DONE msg_total=${count} pings=${pingsSent} pong_like=${pongLike} perChannel=${JSON.stringify(perChannel)}`);
    try { ws.close(); } catch {}
    setTimeout(() => process.exit(0), 500);
  }, durMs);
});

ws.addEventListener('message', (ev) => {
  const d = ev.data;
  const s = (typeof d === 'string') ? d : Buffer.from(d).toString();
  const now = Date.now();
  const gap = (now - last) / 1000;
  last = now;
  count++;
  let ch = 'unknown';
  try { ch = JSON.parse(s).channel || 'no-channel'; } catch {}
  perChannel[ch] = (perChannel[ch] || 0) + 1;
  // pong-подобное: короткое служебное сообщение сразу после ping
  if (s.length < 60 && /pong|ping/i.test(s)) pongLike++;
  if (gap >= 2 || count <= 10 || s.length < 60) {
    log(`MSG gap=${gap.toFixed(1)}s ch=${ch} len=${s.length} ${s.slice(0, 70)}`);
  }
});

ws.addEventListener('close', (ev) => log(`CLOSE code=${ev.code} reason=${ev.reason}`));
ws.addEventListener('error', (e) => log('ERROR ' + (e.message || e.type || e)));

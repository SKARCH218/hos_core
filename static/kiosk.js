// 젯슨 모니터용 화면. 읽기만 한다 — 이 화면에서는 아무것도 조작할 수 없다.
//
// 조작을 넣지 않는 이유: 전시 중 모니터 앞은 사람이 지나다니는 자리다.
// 누가 스쳐도 기기가 움직이면 안 되고, 이 화면의 목적은 '보여주는 것'이다.

const $ = (id) => document.getElementById(id);

const ACTIVITY_MS = 800;   // 말에 바로 반응하는 것처럼 보여야 한다
const STATE_MS = 2500;     // 기기·시스템 상태
const SLOW_MS = 15000;     // 일정처럼 거의 안 바뀌는 것

async function getJson(path) {
  const r = await fetch(path, { cache: 'no-store' });
  if (!r.ok) {
    const err = new Error(`${path} → ${r.status}`);
    err.status = r.status;
    throw err;
  }
  return r.json();
}

// ===================== 닿지 않을 때 =====================
//
// 전에는 실패를 전부 삼켰다(catch { return }). 그래서 로그인이 풀리면
// 화면이 "불러오는 중…" 그대로 멈춰 선 채 2.5초마다 401 을 던지기만 했다.
// 전시장에서 이건 '고장'이 아니라 '아무 말 없음'이다 — 아무 말 없는 화면은
// 심사위원에게 "안 만들었다"로 읽힌다. 그래서 두 가지를 바꾼다:
// 무슨 일인지 적고, 계속 안 되면 두드리는 횟수를 줄인다.
const FAIL_BEFORE_TELLING = 3;   // 한두 번 튀는 건 말하지 않는다
const SLOWDOWN = 8;              // 닿지 않는 동안에는 8번에 한 번만 시도

let failStreak = 0;

function noteOk() {
  if (failStreak === 0) return;
  failStreak = 0;
  $('fault').hidden = true;
}

function noteFail(e) {
  failStreak += 1;
  if (failStreak < FAIL_BEFORE_TELLING) return;
  $('fault').textContent = (e && e.status === 401)
    ? '로그인이 풀렸습니다 — 집 안 네트워크(SKARCH-Jetson)에 연결하거나 다시 로그인하세요.'
    : '집 서버에 닿지 못했습니다. 계속 다시 걸어 보는 중입니다.';
  $('fault').hidden = false;
}

/// 폴링 한 겹 감싸기. 실패를 보고하고, 계속 실패하면 주기를 늘린다.
function polled(fn) {
  let n = 0;
  return async function () {
    if (failStreak >= FAIL_BEFORE_TELLING && (n++ % SLOWDOWN) !== 0) return;
    try {
      await fn();
      noteOk();
    } catch (e) {
      noteFail(e);
    }
  };
}

// ===================== 시계 =====================

function tickClock() {
  const d = new Date();
  $('clock').textContent =
    `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

// ===================== HOS 가 하는 일 =====================

const KIND_LABEL = {
  heard: '들었습니다',
  tool: 'AI 가 고른 도구',
  reply: 'HOS',
  proactive: 'HOS 가 먼저',
  // 모델이 보고 말을 걸지 않기로 한 것. 이게 보여야 "규칙이 아니라 판단"이라는
  // 말이 증거를 갖는다 — 아무 칸도 안 뜨면 그냥 아무 일도 없던 걸로 보인다.
  judged: 'HOS 가 판단함',
  note: '',
};

// 화면에 몇 칸까지 둘지. 넘치면 스크롤 대신 오래된 것을 버린다 —
// 키오스크에는 스크롤할 사람이 없다.
const MAX_ROWS = 7;

let lastSeq = -1;

async function refreshActivity() {
  const d = await getJson('/api/activity');
  if (d.seq === lastSeq) return;      // 바뀐 게 없으면 다시 그리지 않는다
  lastSeq = d.seq;

  const stream = $('stream');
  const items = (d.items || []).slice(-MAX_ROWS).reverse();   // 최신이 위
  if (!items.length) return;

  stream.innerHTML = '';
  for (const it of items) {
    const el = document.createElement('div');
    el.className = `row ${it.kind}` + (it.ok === false ? ' failed' : '');
    const k = document.createElement('div');
    k.className = 'row-k';
    k.textContent = (KIND_LABEL[it.kind] ?? '') + (it.kind === 'tool' && it.ok === false ? ' · 실패' : '');
    const t = document.createElement('div');
    t.className = 'row-t';
    t.textContent = it.title;
    el.append(k, t);
    if (it.detail) {
      const dd = document.createElement('div');
      dd.className = 'row-d';
      dd.textContent = it.detail;
      el.appendChild(dd);
    }
    stream.appendChild(el);
  }
}

// ===================== 집 =====================

async function refreshHome() {
  // 방에 달린 기기(조명·커튼·TV)는 상태가 /api/devices 에 없다 — 거기엔
  // '무엇이 등록돼 있는지'만 있다. 그래서 상태를 따로 받아 합친다.
  // 이게 없을 때는 조명을 어둡게 해도 화면이 그대로여서, 연계동작이
  // 일어나는 걸 눈으로 확인할 수가 없었다.
  const [devices, aircon, induction, washer, dryer, roomStates, appliances] = await Promise.all([
    getJson('/api/devices'), getJson('/api/aircon'), getJson('/api/induction'),
    getJson('/api/washer'), getJson('/api/dryer'), getJson('/api/room-states'),
    getJson('/api/appliances'),
  ]);
  const applianceState = Object.fromEntries((appliances.appliances || []).map((a) => [a.id, a]));
  const roomState = Object.fromEntries((roomStates.rooms || []).map((r) => [r.id, r]));

  const state = (id) => {
    if (id === 'aircon') {
      const u = aircon.upper && aircon.upper.action === 'on';
      const l = aircon.lower && aircon.lower.action === 'on';
      return { on: u || l, sub: u && l ? '상단·하단' : u ? '상단팬' : l ? '하단팬' : '꺼짐' };
    }
    if (id === 'induction') {
      const b = (induction.burners || []).filter((x) => x.action === 'on');
      return { on: b.length > 0, sub: b.length ? b.map((x) => `${x.index}구`).join(' · ') : '꺼짐' };
    }
    if (id === 'washer') {
      return { on: washer.power === 'on', sub: washer.power === 'on' ? `${washer.progress ?? 0}%` : '꺼짐' };
    }
    if (id === 'dryer') {
      return { on: dryer.power === 'on', sub: dryer.power === 'on' ? `${dryer.progress ?? 0}%` : '꺼짐' };
    }
    // 전원만 있는 가전(히터 · 가습기 · 밥솥 …). 기기가 열셋이라 종류마다
    // 분기를 두지 않는다. 소식이 없으면 '꺼짐'이 아니라 '확인 중'이다 —
    // 보드가 빠진 기기를 꺼진 기기처럼 보여주면 안 된다.
    const app = applianceState[id];
    if (app) {
      const known = app.action === 'on' || app.action === 'off';
      const offline = app.online === false;
      return {
        on: app.action === 'on' && !offline,
        sub: offline ? '오프라인' : known ? (app.action === 'on' ? '켜짐' : '꺼짐') : '확인 중',
      };
    }
    return { on: false, sub: '확인 중' };
  };

  // 방이 있는 기기는 방별로 묶고, 방이 없는 것은 맨 아래 따로 둔다.
  const rooms = devices.rooms || [];
  const standalone = devices.standalone_devices || [];
  const box = $('rooms');
  box.innerHTML = '';

  const groups = rooms.map((r) => ({
    id: r.id,
    name: r.name,
    devs: standalone.filter((d) => d.room === r.id),
  }));
  groups.push({ id: null, name: '그 밖', devs: standalone.filter((d) => !d.room) });

  // 방에 달린 기기를 그 방 그룹에 섞어 넣는다.
  const roomDeviceRows = (roomId) => {
    const st = roomState[roomId];
    if (!st) return [];
    const rows = [];
    // 등별로 한 줄. 거실등과 복도등이 따로 보여야 모델하우스를 보는 사람이
    // 어느 불이 들어왔는지 화면에서 맞춰볼 수 있다.
    for (const l of st.lights || []) {
      const on = l.action === 'on';
      const known = l.action === 'on' || l.action === 'off';
      const offline = l.online === false;
      rows.push({
        name: l.name,
        on: on && !offline,
        sub: offline ? '오프라인' : known ? (on ? '켜짐' : '꺼짐') : '확인 중',
      });
    }
    if (st.curtain) {
      // position 이 null 이면 아직 소식이 없는 것이다. 0 으로 보면 "닫힘"으로
      // 단정하게 되고, 보드가 빠진 커튼이 멀쩡한 것처럼 보인다.
      const p = st.curtain.position;
      const known = typeof p === 'number';
      const offline = st.curtain.online === false;
      rows.push({
        name: st.curtain.name || '커튼',
        on: known && p > 0 && !offline,
        sub: offline ? '오프라인'
          : !known ? '확인 중'
          : p === 0 ? '닫힘' : p === 100 ? '열림' : `${p}% 열림`,
      });
    }
    if (st.tv) {
      const on = st.tv.action === 'on';
      const what = { movie: '영화', news: '뉴스', text: 'HOS 안내' }[st.tv.content] || '켜짐';
      rows.push({ name: 'TV', on, sub: on ? what : '꺼짐' });
    }
    return rows;
  };

  let printed = 0;
  for (const g of groups) {
    const extra = g.id ? roomDeviceRows(g.id) : [];
    if (!g.devs.length && !extra.length) continue;
    const sec = document.createElement('div');
    const h = document.createElement('div');
    h.className = 'room-name';
    h.textContent = g.name;
    sec.appendChild(h);

    for (const r of extra) {
      const row = document.createElement('div');
      row.className = 'dev';
      const dot = document.createElement('span');
      dot.className = 'dot' + (r.on ? ' on' : '');
      const nm = document.createElement('span');
      nm.className = 'dev-name';
      nm.textContent = r.name;
      const sb = document.createElement('span');
      sb.className = 'dev-sub';
      sb.textContent = r.sub;
      row.append(dot, nm, sb);
      sec.appendChild(row);
      printed++;
    }

    for (const d of g.devs) {
      const st = state(d.id);
      const row = document.createElement('div');
      row.className = 'dev';
      const dot = document.createElement('span');
      dot.className = 'dot' + (st.on ? ' on' : '');
      const nm = document.createElement('span');
      nm.className = 'dev-name';
      nm.textContent = d.name;
      const sb = document.createElement('span');
      sb.className = 'dev-sub';
      sb.textContent = st.sub;
      row.append(dot, nm, sb);
      sec.appendChild(row);
      printed++;
    }
    box.appendChild(sec);
  }
  if (!printed) box.innerHTML = '<div class="empty">등록된 기기가 없습니다.</div>';
}

// ===================== 집 컴퓨터 =====================

async function refreshSystem() {
  const d = await getJson('/api/system');
  const num = (v, suffix) => (typeof v === 'number' ? Math.round(v) + suffix : '–');
  $('mCpu').textContent = num(d.cpu_percent, '%');
  $('mMem').textContent = num(d.mem_percent, '%');
  $('mTemp').textContent = num(d.temp_c, '°');
  $('mHost').textContent = (d.host && d.host.model) || '';

  // 어느 LLM 이 답하고 있는지. 전시의 핵심 주장("집 안에서 끝난다")이 걸린 자리라
  // 말로만 하지 않고 화면에 띄운다.
  const chip = $('llmChip');
  const label = $('llmLabel');
  const a = d.agent || {};
  const url = (a.in_use && a.in_use.base_url) || a.base_url || '';
  const local = /(^|\/\/)(127\.0\.0\.1|localhost|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(url);
  chip.className = 'llm ' + (local ? 'local' : 'cloud');
  label.textContent = local ? '집 안 네트워크' : '외부 API';
}

// ===================== 일정 =====================

async function refreshEvents() {
  const d = await getJson('/api/events');
  const box = $('events');
  const today = new Date().toISOString().slice(0, 10);
  // 지난 일정은 화면만 차지한다. 오늘부터 앞으로만, 가까운 순으로 5개.
  const list = (d.events || [])
    .filter((e) => e.date >= today)
    .sort((a, b) => (a.date + (a.time || '')).localeCompare(b.date + (b.time || '')))
    .slice(0, 5);

  if (!list.length) {
    box.innerHTML = '<div class="empty">등록된 일정이 없습니다.</div>';
    return;
  }
  box.innerHTML = '';
  for (const e of list) {
    const row = document.createElement('div');
    row.className = 'ev';
    const d1 = document.createElement('span');
    d1.className = 'ev-d';
    const md = e.date.slice(5).replace('-', '/');
    d1.textContent = e.date === today ? `오늘 ${e.time || ''}` : `${md} ${e.time || ''}`;
    const t = document.createElement('span');
    t.className = 'ev-t';
    t.textContent = e.title;
    row.append(d1, t);
    if (e.source === 'calendar') {
      const s = document.createElement('span');
      s.className = 'ev-src';
      s.textContent = '캘린더';
      row.appendChild(s);
    }
    box.appendChild(row);
  }
}

// ===================== 먼저 제안 =====================

async function refreshSuggestion() {
  const d = await getJson('/api/suggestion');
  const s = d.suggestion;
  $('suggest').hidden = !s;
  if (!s) return;
  $('suggestText').textContent = s.text || '';
  $('suggestReason').textContent = s.reason || '';
}

// ===================== 돌리기 =====================

tickClock();
setInterval(tickClock, 10000);

const pollActivity = polled(refreshActivity);
const pollHome = polled(refreshHome);
const pollSystem = polled(refreshSystem);
const pollEvents = polled(refreshEvents);
const pollSuggestion = polled(refreshSuggestion);

pollActivity(); pollHome(); pollSystem(); pollEvents(); pollSuggestion();
setInterval(pollActivity, ACTIVITY_MS);
setInterval(pollHome, STATE_MS);
setInterval(pollSystem, STATE_MS);
setInterval(pollSuggestion, STATE_MS);
setInterval(pollEvents, SLOW_MS);

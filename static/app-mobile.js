// HOS 동반 앱 — 음성 호출과 제안에 집중한 폰용 클라이언트.
//
// 관제 패널(app.js)과 별도로 둔 이유: 패널은 설정·등록·로그까지 다루는 데스크톱
// 화면이고, 이쪽은 "집에 말을 걸고 집이 먼저 챙긴다"만 한다. 한 파일에 섞으면
// 폰에서 쓰지도 않는 코드까지 내려받게 된다.

const $ = (id) => document.getElementById(id);
const tts = $('tts');

// ===================== 공통 =====================

async function getJson(path) {
  const r = await fetch(path, { cache: 'no-store' });
  if (!r.ok) throw new Error(`${path} → ${r.status}`);
  return r.json();
}

function setHome(text, bad) {
  const el = $('homeLine');
  el.textContent = text;
  el.classList.toggle('bad', !!bad);
}

// 말풍선을 쌓는다.
//
// 전에는 마지막 한 마디만 두고 덮어썼다. 쌓아 두는 이유는 전시다 — 명령
// 하나를 끝내면 그 전에 무엇을 했는지가 사라져서, "한 문장이 기기 둘을
// 움직였다"를 보여줄 방법이 없었다. 올려 보기만 하면 되는 쪽이 낫다.
//
// 폰이라 끝없이 쌓으면 느려진다. 오래된 것은 버린다.
const MAX_TURNS = 40;

function addTurn(who, text, cls) {
  const thread = $('thread');
  if ($('threadEmpty')) $('threadEmpty').remove();
  const turn = document.createElement('div');
  turn.className = `turn ${who}`;
  const bubble = document.createElement('div');
  bubble.className = 'bubble' + (cls ? ` ${cls}` : '');
  bubble.textContent = text;
  turn.appendChild(bubble);
  thread.appendChild(turn);
  while (thread.children.length > MAX_TURNS) thread.firstChild.remove();
  // 새 말이 보이게 아래로. 독에 가리지 않도록 끝까지 내린다.
  turn.scrollIntoView({ block: 'end', behavior: 'smooth' });
  return turn;
}

// AI 가 고른 도구를 답 밑에 붙인다. 이게 "리모컨이 아니다"의 증거다.
function addTools(turn, tools) {
  if (!turn || !Array.isArray(tools) || !tools.length) return;
  const box = document.createElement('div');
  box.className = 'tools';
  const label = document.createElement('p');
  label.className = 'tools-label';
  label.textContent = 'AI 가 고른 도구';
  box.appendChild(label);
  for (const t of tools) {
    const chip = document.createElement('span');
    chip.className = 'tool-chip' + (t.ok === false ? ' failed' : '');
    const name = document.createElement('b');
    name.textContent = t.name || '';
    chip.appendChild(name);
    if (t.detail) {
      const d = document.createElement('s');
      d.textContent = t.detail;
      chip.appendChild(d);
    }
    box.appendChild(chip);
  }
  turn.appendChild(box);
  box.scrollIntoView({ block: 'end', behavior: 'smooth' });
}

// 주고받은 한 쌍을 그린다. 음성·항상듣기·글 입력이 모두 이걸 쓴다.
function showTalk(me, hos, tools) {
  if (me) addTurn('me', me);
  if (hos) addTools(addTurn('hos', hos), tools);
  // 집 화면을 보는 중에 말로 명령하면 대화는 뒤에서 쌓인다. 점으로 알린다.
  if (view !== 'chat') $('chatBadge').hidden = false;
}

function play(audioBase64) {
  if (!audioBase64) return Promise.resolve();
  tts.src = 'data:audio/wav;base64,' + audioBase64;
  // 재생이 끝날 때까지 기다릴 수 있게 약속을 돌려준다.
  // 호출 감시는 이 시간만큼 쉬어야 자기 목소리를 사람 말로 착각하지 않는다.
  // 고정 시간(예전엔 1.2초)으로 쉬면 답이 길 때 끝부분에 스스로 깨어난다.
  return new Promise((done) => {
    let settled = false;
    const finish = () => { if (!settled) { settled = true; done(); } };
    tts.onended = finish;
    tts.onerror = finish;
    // 재생이 아예 시작되지 않는 경우(자동재생 차단 등)에 매달리지 않도록 상한을 둔다.
    setTimeout(finish, 15000);
    tts.play().catch(finish);
  });
}

// ===================== 기기 =====================

async function refreshGlance() {
  const box = $('glanceList');
  let devices, aircon, induction, washer, dryer, roomStates, appliances;
  try {
    // 방에 달린 기기(조명·커튼·TV)의 상태는 /api/devices 에 없다 —
    // 거기엔 '무엇이 등록돼 있는지'만 있다. 그래서 상태를 따로 받아 합친다.
    // 이게 없으면 말로 커튼을 열어도 집 화면이 그대로다. (키오스크도 같은 방식)
    [devices, aircon, induction, washer, dryer, roomStates, appliances] = await Promise.all([
      getJson('/api/devices'), getJson('/api/aircon'), getJson('/api/induction'),
      getJson('/api/washer'), getJson('/api/dryer'), getJson('/api/room-states'),
      getJson('/api/appliances'),
    ]);
  } catch (e) {
    setHome('집에 연결할 수 없습니다', true);
    box.innerHTML = '<div class="g-empty">집 서버에 연결할 수 없습니다.</div>';
    return;
  }
  setHome('연결됨');

  const roomName = Object.fromEntries((devices.rooms || []).map((r) => [r.id, r.name]));
  const avail = devices.node_availability || {};
  const applianceState = Object.fromEntries((appliances.appliances || []).map((a) => [a.id, a]));
  const rows = [];
  for (const d of devices.standalone_devices || []) {
    // 그 기기를 맡은 보드가 빠져 있으면 눌러도 아무 일이 없다. 서버가 거절하긴
    // 하지만, 누를 수 있게 두면 "눌렀는데 안 되네"가 된다.
    const offline = d.node ? avail[d.node] !== true : false;
    if (d.type === 'appliance') {
      const st = applianceState[d.id] || {};
      const known = st.action === 'on' || st.action === 'off';
      const on = st.action === 'on';
      rows.push({
        name: d.name, on: on && !offline, room: roomName[d.room] || '',
        sub: offline ? '기기 오프라인' : known ? (on ? '켜짐' : '꺼짐') : '상태 확인 중',
        ctl: offline ? null : {
          url: '/api/appliances/control',
          on: { device: d.id, action: 'on' },
          off: { device: d.id, action: 'off' },
        },
      });
      continue;
    }
    let on = false, sub = '꺼짐';
    if (d.id === 'aircon') {
      const u = aircon.upper && aircon.upper.action === 'on';
      const l = aircon.lower && aircon.lower.action === 'on';
      on = u || l;
      sub = on ? [u && '상단팬', l && '하단팬'].filter(Boolean).join(' · ') + ' 가동' : '꺼짐';
    } else if (d.id === 'induction') {
      const burners = (induction.burners || []).filter((b) => b.action === 'on');
      on = burners.length > 0;
      sub = on ? burners.map((b) => `${b.index}구`).join(' · ') + ' 가동' : '꺼짐';
    } else if (d.id === 'washer') {
      on = washer.power === 'on';
      sub = on ? `동작 중 · ${washer.progress ?? 0}%` : '꺼짐';
    } else if (d.id === 'dryer') {
      on = dryer.power === 'on';
      sub = on ? `동작 중 · ${dryer.progress ?? 0}%` : '꺼짐';
    }
    rows.push({
      name: d.name, on: on && !offline, room: roomName[d.room] || '',
      sub: offline ? '기기 오프라인' : sub,
      ctl: offline ? null : STANDALONE_CTL[d.id],
    });
  }

  const roomState = Object.fromEntries((roomStates.rooms || []).map((r) => [r.id, r]));
  for (const r of devices.rooms || []) {
    const st = roomState[r.id];
    if (!st) continue;
    // 등 하나가 한 줄이다. 거실에는 거실등과 복도등이 같이 있고,
    // 방마다 스탠드가 더 붙는다 — "조명" 한 줄로 묶으면 손으로 하나만
    // 켤 수가 없다(선생님이 꼭 넣으라고 한 수동 조작이 그것이다).
    const lights = st.lights || [];
    if (lights.length > 1) {
      // 등이 여럿인 방은 "전부" 한 줄을 맨 위에 둔다. "거실 불 꺼"가 가장 흔한 말이다.
      const anyOn = lights.some((l) => l.action === 'on');
      rows.push({
        name: '조명 전체', on: anyOn, room: r.name,
        sub: `등 ${lights.length}개 · ${lights.filter((l) => l.action === 'on').length}개 켜짐`,
        ctl: { url: `/api/rooms/${r.id}/light/control`, on: { action: 'on' }, off: { action: 'off' } },
      });
    }
    for (const l of lights) {
      const on = l.action === 'on';
      const known = l.action === 'on' || l.action === 'off';
      const offline = l.online === false;
      rows.push({
        name: l.name, on: on && !offline, room: r.name,
        // 꺼졌는지 모르는 걸 "꺼짐"으로 적지 않는다. 보드가 빠졌을 때
        // 조작 가능한 것처럼 보이면 눌러도 아무 일이 없다.
        sub: offline ? '기기 오프라인' : known ? (on ? '켜짐' : '꺼짐') : '상태 확인 중',
        ctl: offline
          ? null
          : {
              url: `/api/rooms/${r.id}/light/control`,
              on: { action: 'on', light: l.id },
              off: { action: 'off', light: l.id },
            },
      });
    }
    if (st.curtain) {
      // position 이 null 이면 아직 소식이 없는 것이다. 0 으로 보면 "닫힘"으로
      // 단정하게 되고, 그러면 보드가 빠진 커튼이 멀쩡한 것처럼 보인다.
      const pos = st.curtain.position;
      const known = typeof pos === 'number';
      const offline = st.curtain.online === false;
      rows.push({
        name: st.curtain.name || '커튼', on: known && pos > 0 && !offline, room: r.name,
        sub: offline ? '기기 오프라인'
          : !known ? '상태 확인 중'
          : pos === 0 ? '닫힘' : pos === 100 ? '열림' : `${pos}% 열림`,
        // 커튼은 켜고 끄는 게 아니라 위치다. 눌러서 여닫는 것만 둔다 —
        // 중간값은 말로 하는 쪽이 빠르다("커튼 반만 열어").
        ctl: offline ? null
          : { url: `/api/rooms/${r.id}/curtain/control`, on: { position: 100 }, off: { position: 0 } },
      });
    }
    if (st.tv) {
      const on = st.tv.action === 'on';
      const what = { movie: '영화', news: '뉴스', text: 'HOS 안내' }[st.tv.content] || '켜짐';
      rows.push({
        name: 'TV', on, room: r.name, sub: on ? what : '꺼짐',
        ctl: { url: `/api/rooms/${r.id}/tv/control`, on: { action: 'on' }, off: { action: 'off' } },
      });
    }
  }

  if (!rows.length) {
    box.innerHTML = '<div class="g-empty">등록된 기기가 없습니다.</div>';
    return;
  }
  box.innerHTML = '';
  for (const r of rows) {
    // 제어할 수 있는 기기는 줄 전체가 단추다. 작은 스위치를 따로 두면
    // 부스에서 손가락으로 겨냥해야 한다 — 줄 전체가 과녁인 쪽이 낫다.
    const el = document.createElement(r.ctl ? 'button' : 'div');
    el.className = 'g-row' + (r.ctl ? ' tap' : '');
    if (r.ctl) {
      el.type = 'button';
      el.setAttribute('aria-pressed', r.on ? 'true' : 'false');
    }
    el.innerHTML =
      `<span class="g-dot${r.on ? ' on' : ''}"></span>` +
      `<div><div class="g-name"></div><div class="g-sub"></div></div>` +
      `<span class="g-room"></span>`;
    el.querySelector('.g-name').textContent = r.name;
    el.querySelector('.g-sub').textContent = r.sub;
    el.querySelector('.g-room').textContent = r.room;
    if (r.ctl) el.addEventListener('click', () => toggleDevice(r, el));
    box.appendChild(el);
  }
}

// 독립 기기의 제어 주소. fan·burner 를 빼면 서버가 '전부'로 받는다.
const STANDALONE_CTL = {
  aircon:    { url: '/api/aircon/control',    on: { action: 'on' }, off: { action: 'off' } },
  induction: { url: '/api/induction/control', on: { action: 'on' }, off: { action: 'off' } },
  washer:    { url: '/api/washer/control',    on: { action: 'on' }, off: { action: 'off' } },
  dryer:     { url: '/api/dryer/control',     on: { action: 'on' }, off: { action: 'off' } },
};

/// 눌러서 켜고 끈다.
///
/// 거절당할 수 있다 — 인덕션 원격 켜기는 안전 설정으로 막혀 있다.
/// 조용히 실패시키면 "눌렀는데 아무 일도 없다"가 되므로 이유를 적는다.
async function toggleDevice(r, el) {
  if (el.disabled) return;
  el.disabled = true;
  setGlanceNote('');
  try {
    const res = await fetch(r.ctl.url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(r.on ? r.ctl.off : r.ctl.on),
    });
    if (res.status === 401 || res.status === 403) {
      setGlanceNote('집 밖에서 접속 중입니다 — 로그인이 필요합니다.');
      return;
    }
    const d = await res.json();
    if (d && d.success === false) setGlanceNote(d.error || '기기를 움직이지 못했습니다.');
  } catch (e) {
    setGlanceNote('집에 전달하지 못했습니다.');
  } finally {
    el.disabled = false;
    refreshGlance();
  }
}

function setGlanceNote(text) {
  const n = $('glanceNote');
  if (!n) return;
  n.textContent = text;
  n.hidden = !text;
}

// ===================== 화면 전환 =====================
// 집과 대화 두 장. 집이 처음 화면인 이유는 관객이 폰을 집어 들었을 때
// 먼저 봐야 하는 것이 '지금 집이 어떤 상태인가'이기 때문이다.
//
// 페이지를 새로 여는 대신 한 문서 안에서 바꾼다. 새로 열면 쌓인 대화와
// '항상 듣기'로 열어 둔 마이크가 매번 끊긴다.

let view = 'home';

function showView(next) {
  view = next;
  document.body.classList.toggle('view-home', next === 'home');
  document.body.classList.toggle('view-chat', next === 'chat');
  $('viewHome').hidden = next !== 'home';
  $('viewChat').hidden = next !== 'chat';
  $('tabHome').classList.toggle('on', next === 'home');
  $('tabChat').classList.toggle('on', next === 'chat');
  if (next === 'chat') {
    $('chatBadge').hidden = true;
    // 돌아왔을 때 마지막 말이 보여야 한다.
    const last = $('thread').lastElementChild;
    if (last) last.scrollIntoView({ block: 'end' });
  }
}

$('tabHome').addEventListener('click', () => showView('home'));
$('tabChat').addEventListener('click', () => showView('chat'));

// ===================== 먼저 제안 =====================

async function pollSuggestion() {
  let d;
  try { d = await getJson('/api/suggestion'); } catch (e) { return; }
  const s = d.suggestion;
  $('suggestCard').hidden = !s;
  if (!s) return;
  $('suggestText').textContent = s.text || '';
  $('suggestReason').textContent = s.reason || '';
  // 알림은 수락할 것이 없다. '그렇게 해줘'를 띄우면 무엇이 실행되는지 오해한다.
  const notify = s.kind === 'notify';
  $('suggestBadge').textContent = notify ? '알려드려요' : '먼저 제안';
  $('suggestYes').hidden = notify;
  $('suggestNo').textContent = notify ? '확인' : '괜찮아';
  $('suggestNo').className = notify ? 'btn primary' : 'btn ghost';
}

async function answerSuggestion(accept) {
  const btns = [$('suggestYes'), $('suggestNo')];
  btns.forEach((b) => (b.disabled = true));
  try {
    await fetch(accept ? '/api/suggestion/accept' : '/api/suggestion/dismiss', { method: 'POST' });
    $('suggestCard').hidden = true;
    if (accept) refreshGlance();
  } catch (e) {
    /* 다음 폴링에서 다시 뜬다 */
  } finally {
    btns.forEach((b) => (b.disabled = false));
  }
}

// ===================== 음성 =====================
// 녹음은 패널과 같은 방식(Float32 수집 → WAV). 폰에서도 MediaRecorder의
// 컨테이너가 기기마다 달라 whisper가 못 읽는 일이 있어 직접 WAV로 만든다.

let mediaStream = null, audioCtx = null, srcNode = null, procNode = null;
let samples = [], recording = false, busy = false;

function encodeWAV(data, rate) {
  const buf = new ArrayBuffer(44 + data.length * 2);
  const v = new DataView(buf);
  const str = (o, s) => { for (let i = 0; i < s.length; i++) v.setUint8(o + i, s.charCodeAt(i)); };
  str(0, 'RIFF'); v.setUint32(4, 36 + data.length * 2, true); str(8, 'WAVE');
  str(12, 'fmt '); v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true);
  v.setUint32(24, rate, true); v.setUint32(28, rate * 2, true);
  v.setUint16(32, 2, true); v.setUint16(34, 16, true);
  str(36, 'data'); v.setUint32(40, data.length * 2, true);
  let o = 44;
  for (let i = 0; i < data.length; i++, o += 2) {
    const s = Math.max(-1, Math.min(1, data[i]));
    v.setInt16(o, s < 0 ? s * 0x8000 : s * 0x7fff, true);
  }
  return new Blob([v], { type: 'audio/wav' });
}

async function startRec() {
  if (recording || busy) return;
  try {
    mediaStream = await window.hosGetUserMedia({
      echoCancellation: true, noiseSuppression: true, autoGainControl: true,
    });
  } catch (e) {
    // 보안 컨텍스트가 아니면(자체 서명 인증서 등) 여기서 걸린다.
    $('micHint').textContent = '마이크를 쓸 수 없습니다: ' + e.name;
    return;
  }
  recording = true;
  samples = [];
  // 같은 말을 두 번 보내지 않도록 감시를 멈춘다.
  // **기다려야 한다** — 받아쓰기가 마이크를 놓기 전에 녹음을 열면 빈 소리가 담긴다.
  await gate.pause();
  $('micBig').classList.add('rec');
  $('micHint').textContent = '듣는 중…';

  audioCtx = new (window.AudioContext || window.webkitAudioContext)();
  srcNode = audioCtx.createMediaStreamSource(mediaStream);
  procNode = audioCtx.createScriptProcessor(4096, 1, 1);
  procNode.onaudioprocess = (e) => samples.push(new Float32Array(e.inputBuffer.getChannelData(0)));
  srcNode.connect(procNode);
  procNode.connect(audioCtx.destination);
}

async function stopRec() {
  if (!recording) return;
  recording = false;
  $('micBig').classList.remove('rec');

  const rate = audioCtx ? audioCtx.sampleRate : 16000;
  try { procNode && procNode.disconnect(); srcNode && srcNode.disconnect(); } catch (e) {}
  if (mediaStream) mediaStream.getTracks().forEach((t) => t.stop());
  try { audioCtx && (await audioCtx.close()); } catch (e) {}

  const total = samples.reduce((n, a) => n + a.length, 0);
  // 0.3초 미만은 잘못 눌린 것으로 본다.
  if (total < rate * 0.3) {
    $('micHint').textContent = '마이크를 누른 채로 말하세요';
    gate.resume();
    return;
  }

  const merged = new Float32Array(total);
  let off = 0;
  for (const a of samples) { merged.set(a, off); off += a.length; }

  busy = true;
  $('micBig').classList.add('busy');
  $('micHint').textContent = '생각하는 중…';
  try {
    const r = await fetch('/api/voice', { method: 'POST', body: encodeWAV(merged, rate) });
    const d = await r.json();
    if (d.error) { $('micHint').textContent = d.error; return; }
    showTalk(d.transcript, d.reply, d.tools);
    play(d.audio_base64);
    refreshGlance();
    $('micHint').textContent = '마이크를 누른 채로 말하세요';
  } catch (e) {
    $('micHint').textContent = '집에 전달하지 못했습니다';
  } finally {
    busy = false;
    $('micBig').classList.remove('busy');
    // 녹음 중 방이 달라졌을 수 있으니 소음을 다시 잰다.
    gate.resume();
    gate.recalibrate();
  }
}

// ===================== 항상 듣기 =====================
// 말의 시작·끝을 가려내는 일은 wake-gate.js 가 맡는다(패널과 같은 파일을 쓴다).
// 전시장 소음을 재서 그보다 큰 소리만 말로 보기 때문에 고정 임계값이 없다.
// 여기서는 받은 덩어리를 집에 보내고 화면을 그리는 일만 한다.

// 브라우저가 직접 받아쓸 수 있으면 그 길로. 아이폰(WebKit)도 14.5부터 되지만
// 연속으로 듣는 것이 제멋대로 끊기고, 마이크만 열린 채 글자를 안 주는 일도 있다.
// 그래서 막히면 듣는 도중에도 예전 길로 갈아탄다 — 폰에서 조용히 먹통이 되는
// 것이 가장 나쁜 결말이다.
const gate = createVoiceGate({
  onText: sendWakeText,
  onSegment: sendWake,
  onLevel: paintLevel,
  onModeChange: (mode, why) => {
    console.warn('[호출] 받아쓰기 방식 전환:', mode, why || '');
    const t = $('micHint');
    if (t) {
      t.textContent = mode === 'off'
        ? '마이크를 쓸 수 없습니다 — 버튼을 누르고 말해 보세요'
        : '실시간 받아쓰기가 안 되어 느린 길로 바꿨습니다';
    }
    paintWake();
  },
});

// 이름을 부르면 "네, 말씀하세요"가 돌아온다. 그 뒤 이 시간 안의 말은
// 이름을 다시 붙이지 않아도 명령으로 본다.
const FOLLOWUP_MS = 9000;
let followUntil = 0;

// 호출어가 아니었을 때 **무엇으로 들렸는지** 보여 준다.
//
// 서버는 이름이 아니면 조용히 버린다(지나가는 말소리에 집이 반응하면 안 된다).
// 그런데 화면에도 아무것도 안 뜨면, 이름을 불렀는데 아무 일이 없을 때
// 마이크가 못 들은 건지 이름이 다르게 적힌 건지 알 길이 없다.
// 폰에는 패널의 '이름 불러보기' 같은 단추가 없으므로 여기서 대신한다.
function showMissedWake(heard) {
  const t = $('wakeMeterTxt');
  if (!t) return;
  t.classList.remove('warn');
  t.textContent = heard ? '“' + heard + '” — 이름이 아니었어요' : '소리는 들렸지만 글자가 안 나왔어요';
}

async function sendWakeText(text) {
  try {
    const followUp = Date.now() < followUntil;
    followUntil = 0;
    const url = followUp ? '/api/text' : '/api/voice/wake-text';
    const r = await fetch(url, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text }),
    });
    if (r.status === 401 || r.status === 403) {
      $('micHint').textContent = '집 밖에서 접속 중입니다 — 로그인이 필요합니다';
      return;
    }
    const d = await r.json();
    if (!followUp && !d.woke) {           // 호출어가 아니었다 — 서버가 조용히 버린다
      showMissedWake(d.transcript || text);
      return;
    }
    if (d.listening) followUntil = Date.now() + FOLLOWUP_MS;
    showTalk(d.transcript || text, d.reply, d.tools);
    await play(d.audio_base64);
    refreshGlance();
  } catch (e) {
    /* 감시는 계속 돈다 */
  }
  await new Promise((ok) => setTimeout(ok, 300));
}

async function sendWake(audio, rate) {
  try {
    // 실시간 받아쓰기 쪽과 같은 규칙 — 이름을 부른 직후에는 이름 없이도 받는다.
    const followUp = Date.now() < followUntil;
    followUntil = 0;
    const url = followUp ? '/api/voice' : '/api/voice/wake';
    const r = await fetch(url, { method: 'POST', body: encodeWAV(audio, rate) });
    if (r.status === 401 || r.status === 403) {
      $('micHint').textContent = '집 밖에서 접속 중입니다 — 로그인이 필요합니다';
      return;
    }
    const d = await r.json();
    if (!followUp && !d.woke) {           // 호출어가 아니었다 — 서버가 조용히 버린다
      showMissedWake(d.transcript);
      return;
    }
    if (d.listening) followUntil = Date.now() + FOLLOWUP_MS;
    showTalk(d.transcript, d.reply, d.tools);
    await play(d.audio_base64);
    refreshGlance();
  } catch (e) {
    /* 감시는 계속 돈다 */
  }
  // 스피커의 잔향이 가시도록 조금 더 쉰다. 이 약속이 끝날 때까지 게이트는 멈춰 있다.
  await new Promise((ok) => setTimeout(ok, 300));
}

function paintWake() {
  const b = $('wakePill');
  b.classList.toggle('on', gate.on);
  b.setAttribute('aria-pressed', gate.on ? 'true' : 'false');
  b.textContent = gate.on ? '듣는 중' : '항상 듣기';
  $('wakeMeter').hidden = !gate.on;
  $('micHint').textContent = !gate.on
    ? '마이크를 누른 채로 말하세요'
    : gate.mode === 'speech'
      ? '이름을 부르면 바로 반응합니다'
      : '이름을 부르거나, 마이크를 누른 채로 말하세요';
}

// 음량 계기. 부스에서 코드를 못 고쳐도 눈으로 상태를 확인할 수 있어야 한다 —
// 막대가 기준선(표식)을 넘어야 말로 인식된다. 넘지 않으면 더 가까이, 늘 넘어
// 있으면 방이 너무 시끄러운 것이다.
function paintLevel(d) {
  // 브라우저가 직접 받아쓸 때는 음량 막대가 뜻이 없다. 들리는 말을 그대로 보여 준다.
  if (d.speech) {
    $('wakeMeterFill').style.width = d.interim ? '100%' : '0%';
    $('wakeMeterFill').classList.toggle('hot', !!d.interim);
    $('wakeMeterMark').style.left = '0%';
    const t = $('wakeMeterTxt');
    t.classList.toggle('warn', !!d.error);
    t.textContent = d.error
      ? d.error
      : d.interim
        ? '“' + d.interim + '”'
        : d.busy ? '처리 중…' : (d.listening ? '듣는 중 — 이름을 불러 보세요' : '잠시 멈춤');
    return;
  }
  // 눈에 잘 보이도록 로그로 눌러 그린다. RMS 는 작은 값에 몰려 있다.
  const toPct = (v) => Math.max(0, Math.min(100, (Math.log10(Math.max(v, 1e-4)) + 4) / 4 * 100));
  $('wakeMeterFill').style.width = toPct(d.rms) + '%';
  $('wakeMeterFill').classList.toggle('hot', d.rms > d.threshold);
  $('wakeMeterMark').style.left = toPct(d.threshold) + '%';
  const txt = $('wakeMeterTxt');
  txt.classList.toggle('warn', !d.calibrating && d.tooNoisy);
  txt.textContent = d.calibrating
    ? '주변 소음을 재는 중…'
    : d.tooNoisy
      ? '주변이 너무 시끄럽습니다 — 버튼을 누르고 말하세요'
      : (d.fixed ? '기준 고정 ' : '기준 ') + d.threshold.toFixed(3) +
        ' · 소음 ' + d.floor.toFixed(3);
}

// ===================== 연결 =====================

$('micBig').addEventListener('pointerdown', (e) => { e.preventDefault(); startRec(); });
$('micBig').addEventListener('pointerup', (e) => { e.preventDefault(); stopRec(); });
$('micBig').addEventListener('pointercancel', () => stopRec());
$('micBig').addEventListener('pointerleave', () => { if (recording) stopRec(); });

// ===================== 글로 보내기 =====================
// 전시장 소음에 받아쓰기가 틀리면 음성만으로는 되돌릴 방법이 없다.
// 같은 /api/text 를 쓰므로 집이 하는 일은 음성과 완전히 같다.

let sending = false;

/// 글 한 줄을 집에 보낸다. 입력칸에서 올 수도 있고, 예시 명령 단추에서 올 수도 있다.
/// 두 길이 각자 fetch 를 들고 있으면 한쪽만 고쳐져서 어긋난다.
async function send(text) {
  text = (text || '').trim();
  if (!text || sending) return;
  sending = true;
  $('chatSend').disabled = true;
  setChipsEnabled(false);
  addTurn('me', text);
  const waiting = addTurn('hos', '생각하는 중…', 'pending');
  try {
    const r = await fetch('/api/text', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text }),
    });
    const d = await r.json();
    waiting.querySelector('.bubble').classList.remove('pending');
    waiting.querySelector('.bubble').textContent = d.reply || '답이 없습니다.';
    addTools(waiting, d.tools);
    play(d.audio_base64);
    refreshGlance();
  } catch (e) {
    const b = waiting.querySelector('.bubble');
    b.classList.remove('pending');
    b.classList.add('failed');
    b.textContent = '집에 전달하지 못했습니다';
  } finally {
    sending = false;
    $('chatSend').disabled = false;
    setChipsEnabled(true);
  }
}

function sendText() {
  const input = $('chatInput');
  const text = input.value.trim();
  if (!text || sending) return;
  input.value = '';
  syncDock();
  send(text);
}

// ===================== 예시 명령 =====================
//
// 전시장이 시끄러워 받아쓰기가 틀릴 때 손으로 타자를 치는 수밖에 없었다.
// 번호는 테이블에 세워 둘 인쇄물(관객용 01)과 같다 — 관객이 "2번이요" 하면
// 2번을 누른다. 문구도 인쇄물과 **글자까지 같아야** 한다. 다르면 관객이
// 읽은 말과 집이 받은 말이 달라져서, 안 되는 이유를 찾을 수 없게 된다.
const EXAMPLE_COMMANDS = [
  { n: 1, text: '나 이제 잘 거야' },
  { n: 2, text: '나 좀 더운데 창문쪽도 답답해', pick: true },
  { n: 3, text: '내일 일정 알려줘' },
  { n: 4, text: '내일 저녁 7시에 동아리 회식 넣어줘' },
  { n: 5, text: '매일 밤 11시에 에어컨 꺼줘' },
  { n: 6, text: '로봇청소기 돌려줘' },
];

function setChipsEnabled(on) {
  document.querySelectorAll('.cmd-chip').forEach((b) => { b.disabled = !on; });
}

(function buildChips() {
  const box = $('cmdStrip');
  if (!box) return;
  for (const c of EXAMPLE_COMMANDS) {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'cmd-chip' + (c.pick ? ' pick' : '');
    const n = document.createElement('span');
    n.className = 'n';
    n.textContent = String(c.n).padStart(2, '0');
    b.appendChild(n);
    b.appendChild(document.createTextNode(c.text));
    // 말로 한 것과 똑같이 보인다. 누른 사람도 관객도 무엇이 갔는지 안다.
    b.addEventListener('click', () => send(c.text));
    box.appendChild(b);
  }
})();

// 오른쪽 둥근 버튼 한 자리를 마이크와 보내기가 나눠 쓴다.
// 비어 있으면 마이크(음성이 기본), 글을 적으면 보내기.
function syncDock() {
  const typing = $('chatInput').value.trim().length > 0;
  $('chatInput').closest('.dock-row').classList.toggle('typing', typing);
}

$('chatSend').addEventListener('click', sendText);
$('chatInput').addEventListener('input', syncDock);
$('chatInput').addEventListener('keydown', (e) => {
  if (e.key === 'Enter') { e.preventDefault(); sendText(); }
});
syncDock();

$('suggestYes').addEventListener('click', () => answerSuggestion(true));
$('suggestNo').addEventListener('click', () => answerSuggestion(false));


// '항상 듣기'를 **기억한다.**
//
// 왜: 전시장에서는 이게 꺼져 있으면 아무도 모른다 — 불러도 집이 조용할 뿐이다.
// 그런데 지금까지는 누를 때만 켜지고 **새로고침하면 꺼졌다.** 화면이 한 번
// 다시 뜨거나 키오스크가 되살아나면 조용해지는데, 그걸 알아차릴 방법이 없었다.
// 2026-11-11 전시에서는 젯슨의 마이크를 늘 열어 두기로 했다(마이크에 음소거
// 단추가 달려 있어 사람이 막을 수 있다).
//
// 기기마다 따로 기억한다(localStorage) — 젯슨에서 켜 두는 것이 관람객 폰까지
// 켜지게 만들면 안 된다.
const WAKE_REMEMBER_KEY = 'hosWakeOn';

function rememberWake(on) {
  try { localStorage.setItem(WAKE_REMEMBER_KEY, on ? '1' : '0'); } catch (e) { /* 사생활 모드 */ }
}

function wakeWasOn() {
  try { return localStorage.getItem(WAKE_REMEMBER_KEY) === '1'; } catch (e) { return false; }
}

$('wakePill').addEventListener('click', async () => {
  try {
    if (gate.on) { gate.stop(); rememberWake(false); }
    else { await gate.start(); rememberWake(true); }
    paintWake();
  } catch (e) {
    $('micHint').textContent = '마이크를 쓸 수 없습니다: ' + e.name;
  }
});

// 켜 둔 채로 닫았으면 다시 켠다. 실패하면 켜진 척하지 않고 그대로 말한다.
if (wakeWasOn()) {
  (async () => {
    try { await gate.start(); paintWake(); }
    catch (e) {
      $('micHint').textContent = '항상 듣기를 스스로 켜지 못했습니다('
        + (e.name || e.message) + '). 단추를 한 번 눌러주세요.';
      paintWake();
    }
  })();
}

// 화면이 가려져 있을 때까지 폴링하면 배터리만 먹는다.
let timers = [];
function startPolling() {
  stopPolling();
  refreshGlance(); pollSuggestion();
  timers.push(setInterval(refreshGlance, 5000));
  timers.push(setInterval(pollSuggestion, 5000));
}
function stopPolling() { timers.forEach(clearInterval); timers = []; }

document.addEventListener('visibilitychange', () => {
  if (document.hidden) stopPolling(); else startPolling();
});
startPolling();

// 서비스 워커는 설치 가능성과 껍데기 캐시 용도. 등록이 실패해도 앱은 그대로 돈다
// (자체 서명 인증서에서는 브라우저가 등록을 막는다 — 그래도 앱 자체는 동작해야 한다).
if ('serviceWorker' in navigator) {
  navigator.serviceWorker.register('/sw.js').catch((e) => {
    console.info('서비스 워커 등록 실패(앱은 계속 동작):', e.message);
  });
}

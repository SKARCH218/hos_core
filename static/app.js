// HOS 관제 콘솔 프론트엔드 (vanilla JS, 빌드 도구 없음)
//
// 원칙: 되는 것만 보여준다. 화면에 나오는 모든 수치/상태는 실제 API 응답에서 나온다.
//  - 시스템 리소스: GET /api/system  (젯슨 /proc, /sys 실측값)
//  - 실시간 로그:   GET /api/logs    (프로세스가 실제로 남긴 tracing 이벤트)
//  - 기기 상태:     GET /api/devices, /api/rooms, /api/aircon, /api/washer
// 값이 없으면 빈 상태/숨김으로 처리하고, 그럴듯한 대체 숫자를 만들어내지 않는다.

const $ = (id) => document.getElementById(id);

// ===================== 사이드바 페이지 전환 =====================
// 실제로 구현된 모듈만 data-page를 가진다. 나머지는 disabled라 클릭 자체가 안 된다.
document.querySelectorAll('.nav-item[data-page]').forEach((btn) => {
  btn.addEventListener('click', () => {
    document.querySelectorAll('.nav-item').forEach((b) => b.classList.remove('active'));
    document.querySelectorAll('.page').forEach((p) => p.classList.remove('active'));
    btn.classList.add('active');
    $('page-' + btn.dataset.page).classList.add('active');
    if (btn.dataset.page === 'iot') refreshDeviceManage();
    if (btn.dataset.page === 'settings') loadSettings();
    if (btn.dataset.page === 'automation') openAutomation();
    if (btn.dataset.page === 'mcp') loadMcp();
    if (btn.dataset.page === 'users') loadUsers();
    if (btn.dataset.page === 'settings') loadEvents();
  });
});

// ===================== 픽커 카드 공용 헬퍼 =====================
// "연결 방식/기기 종류" 선택을 <select> 대신 아이콘 카드로 보여준다
// (SmartThings/Google Home류 앱의 기기 추가 플로우를 참고).
function initPickerGroup(groupEl) {
  if (!groupEl || groupEl.dataset.pickerInit) return;
  groupEl.dataset.pickerInit = '1';
  groupEl.querySelectorAll('.picker-card').forEach((btn) => {
    btn.addEventListener('click', () => {
      groupEl.querySelectorAll('.picker-card').forEach((b) => b.classList.remove('active'));
      btn.classList.add('active');
      groupEl.dispatchEvent(new CustomEvent('picker-change', { detail: btn.dataset.value }));
    });
  });
}
function getPickerValue(groupEl) {
  const active = groupEl && groupEl.querySelector('.picker-card.active');
  return active ? active.dataset.value : null;
}

function escapeHtml(s) {
  return String(s ?? '').replace(/[&<>"']/g, (c) =>
    ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}
function escapeAttr(s) {
  return escapeHtml(s).replace(/`/g, '&#96;');
}

// ===================== 공용 상수 =====================
const WASHER_COURSE_LABELS = { standard: '표준', bedding: '이불', power: '강력' };
const WASHER_DOOR_LABELS = { open: '열림', closed: '닫힘' };
const RING_CIRCUMFERENCE = 119.4; // 2 * PI * r(19), index.html의 stroke-dasharray와 같은 값

const ICON_LIGHT = '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M9 18h6M10 21h4M12 3a6 6 0 0 0-3.5 10.9c.6.4 1 1.1 1 1.9V16h5v-.2c0-.8.4-1.5 1-1.9A6 6 0 0 0 12 3z"/></svg>';
const ICON_AIRCON = '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12a10 10 0 0 1 20 0M6 12a6 6 0 0 1 12 0M12 3v2"/></svg>';
const ICON_WASHER = '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="3" width="16" height="18" rx="2"/><circle cx="12" cy="13" r="5"/><path d="M8 6h.01M11 6h.01"/></svg>';
const ICON_INDUCTION = '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2"/><circle cx="8.5" cy="9.5" r="2.5"/><circle cx="15.5" cy="9.5" r="2.5"/><path d="M6 16h12"/></svg>';
const ICON_DRYER = '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="3" width="16" height="18" rx="2"/><circle cx="12" cy="13" r="4.5"/><path d="M9.5 13a2.5 2.5 0 0 1 5 0"/><path d="M8 6h.01"/></svg>';
const ICON_CURTAIN = '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M3 3h18M5 3v18c3 0 4-3 4-9S8 3 8 3M19 3v18c-3 0-4-3-4-9s1-9 1-9"/></svg>';
const ICON_PLUG = '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M9 2v6M15 2v6M6 8h12v3a6 6 0 0 1-12 0z"/><path d="M12 17v5"/></svg>';

/// 지금 실제로 제어되는 연결 방식. 하나를 빼먹으면 멀쩡한 기기가
/// '지원 준비 중'으로 뜨고 토글이 사라진다 — pico 를 빼먹어서 한 번 겪었다.
const READY_PROTOCOLS = ['esp32', 'pico', 'uno_r4'];
const isReady = (protocol) => READY_PROTOCOLS.includes(protocol);

function protocolBadge(protocol) {
  if (protocol === 'esp32') return '<span class="badge esp32">ESP32</span>';
  // pico: Pico W + 릴레이 보드. 제어 경로는 esp32 와 같은 MQTT 라 '준비 중'이 아니다.
  if (protocol === 'pico') return '<span class="badge esp32">Pico</span>';
  // uno_r4: 거실 TV(UNO R4 WiFi + TFT). 역시 MQTT 라 '준비 중'이 아니다.
  if (protocol === 'uno_r4') return '<span class="badge esp32">UNO R4</span>';
  if (protocol === 'matter') return '<span class="badge matter">Matter · 지원 준비 중</span>';
  // smartthings는 기기 추가 화면에는 선택지로 안 보이지만(일반 사용자용 아님),
  // API/devices.json으로 하드코딩되어 들어온 기기가 있을 수 있어 표시만 지원한다.
  if (protocol === 'smartthings') return '<span class="badge smartthings">SmartThings · 지원 준비 중</span>';
  return `<span class="badge neutral">${escapeHtml(protocol)}</span>`;
}

// 실제 발행 토픽 규칙 (tools.rs와 동일). esp32 기기만 실제로 발행되므로 그 경우에만 보여준다.
function topicLine(topic) {
  return topic ? `<div class="dc-topic">${escapeHtml(topic)}</div>` : '';
}

// ===================== 기기 상태 (대시보드 요약 + IoT 타일 공용) =====================
let deviceSearchText = '';
let protocolFilterValue = 'all';
let lastDeviceSnapshot = null;

async function refreshDeviceState() {
  try {
    const [devicesRes, roomsRes, airconRes, washerRes, inductionRes, dryerRes, applianceRes, curtainRes] =
      await Promise.all([
        fetch('/api/devices').then((r) => r.json()),
        fetch('/api/rooms').then((r) => r.json()),
        fetch('/api/aircon').then((r) => r.json()),
        fetch('/api/washer').then((r) => r.json()),
        fetch('/api/induction').then((r) => r.json()),
        fetch('/api/dryer').then((r) => r.json()),
        fetch('/api/appliances').then((r) => r.json()),
        fetch('/api/curtains').then((r) => r.json()),
      ]);
    lastDeviceSnapshot =
      { devicesRes, roomsRes, airconRes, washerRes, inductionRes, dryerRes, applianceRes, curtainRes };
    renderIotGrid();
    renderGlance();
  } catch (e) {
    console.error('기기 상태 조회 실패', e);
  }
}

/// 방/독립 기기를 화면에서 쓰기 좋은 평평한 목록으로 만든다.
/// 그 기기를 맡은 보드가 지금 붙어 있는가.
///
/// 예전에는 여기에 `{aircon:'home', induction:'home', ...}` 표가 박혀 있었다.
/// 보드가 네 대(pico1 · pico2 · picoA · picoB)로 나뉘면서 그 표는 전부 틀린
/// 말이 됐고, 표를 고치는 걸 깜빡하면 **멀쩡한 기기가 오프라인으로 뜬다**.
/// 담당 보드는 devices.json 의 기기별 `node` 가 알고 있으므로 그걸 그대로 본다.
///
/// 살아 있는 보드는 붙자마자 availability 를 retained 로 남긴다. 그래서 값이
/// 없다는 건 "한 번도 붙은 적 없거나 전원이 빠졌다"는 뜻이다. 예전엔 이 경우를
/// online 으로 봤는데, 그러면 보드 없는 기기가 조작 가능한 것처럼 보인다.
function nodeOnlineOf(devicesRes, node) {
  if (!node) return undefined;   // 담당 보드를 모르면 판단하지 않는다
  return (devicesRes.node_availability || {})[node] === true;
}

function flattenDevices() {
  if (!lastDeviceSnapshot) return [];
  const { devicesRes, roomsRes, airconRes, washerRes, inductionRes, dryerRes, applianceRes, curtainRes } =
    lastDeviceSnapshot;
  const items = [];

  // 등 하나가 항목 하나다. 한 방에 등이 여러 개라서(거실 = 거실등 + 복도등)
  // 방마다 첫 조명 하나만 그리면, 복도등은 화면에 아예 나타나지 않는다.
  const av = devicesRes.node_availability || {};
  for (const room of devicesRes.rooms || []) {
    const state = roomsRes[room.id] || {};
    const stateOf = Object.fromEntries((state.lights || []).map((l) => [l.id, l]));
    for (const light of (room.devices || []).filter((d) => d.type === 'light')) {
      const st = stateOf[light.id] || {};
      const ready = isReady(light.protocol);
      items.push({
        kind: 'light',
        roomId: room.id,
        lightId: light.id,
        room: room.id,
        name: light.name,
        protocol: light.protocol,
        ready,
        topic: ready ? `hos/cmd/${room.id}/light/${light.id}` : null,
        on: st.action === 'on',
        // 상태가 아직 한 번도 안 올라온 등은 켜짐/꺼짐을 단정하지 않는다.
        known: st.action === 'on' || st.action === 'off',
        // 담당 노드를 모르면 가용성을 판단하지 않는다(모르는 걸 아는 척하지 않는다).
        online: light.node ? av[light.node] === true : undefined,
      });
    }

    // 커튼. 집에 여덟 개가 되면서 화면에 없으면 손으로 만질 길이 아예 없었다.
    // 열린 정도(0~100)를 들고 있지만 타일에서는 열기/닫기만 한다 — '반만'은 말로.
    const curtainState = Object.fromEntries(
      (curtainRes?.curtains || []).map((c) => [c.room, c]),
    );
    for (const curtain of (room.devices || []).filter((d) => d.type === 'curtain')) {
      const ready = isReady(curtain.protocol);
      const st = curtainState[room.id] || {};
      items.push({
        kind: 'curtain',
        roomId: room.id,
        room: room.id,
        name: curtain.name,
        protocol: curtain.protocol,
        ready,
        topic: ready ? `hos/cmd/${room.id}/curtain` : null,
        // position 이 null 이면 아직 소식이 없는 것이다. 0 으로 보면 닫혀 있다고 단정하는 셈.
        position: st.position,
        known: typeof st.position === 'number',
        on: typeof st.position === 'number' && st.position > 0,
        online: curtain.node ? av[curtain.node] === true : undefined,
      });
    }
  }

  const applianceState = Object.fromEntries(
    (applianceRes?.appliances || []).map((a) => [a.id, a]),
  );
  for (const d of devicesRes.standalone_devices || []) {
    const ready = isReady(d.protocol);
    // devices.json의 표시용 room. 제어 경로와는 무관하고 묶어 보여주는 데만 쓴다.
    const room = d.room || null;
    if (d.id === 'aircon') {
      const upperOn = !!(airconRes.upper && airconRes.upper.action === 'on');
      const lowerOn = !!(airconRes.lower && airconRes.lower.action === 'on');
      items.push({
        kind: 'aircon', name: d.name, protocol: d.protocol, ready, room,
        topic: ready ? 'hos/cmd/aircon/upper · hos/cmd/aircon/lower' : null,
        on: upperOn || lowerOn, upperOn, lowerOn,
        online: nodeOnlineOf(devicesRes, d.node),
      });
    } else if (d.id === 'washer') {
      items.push({
        kind: 'washer', name: d.name, protocol: d.protocol, ready, room,
        topic: ready ? 'hos/cmd/washer' : null,
        on: washerRes.power === 'on',
        course: washerRes.course, door: washerRes.door, progress: washerRes.progress,
        running: washerRes.running,
        online: nodeOnlineOf(devicesRes, d.node),
      });
    } else if (d.id === 'dryer') {
      items.push({
        kind: 'dryer', name: d.name, protocol: d.protocol, ready, room,
        topic: ready ? 'hos/cmd/dryer' : null,
        on: dryerRes.power === 'on',
        progress: dryerRes.progress,
        online: nodeOnlineOf(devicesRes, d.node),
      });
    } else if (d.id === 'induction') {
      items.push({
        kind: 'induction', name: d.name, protocol: d.protocol, ready, room,
        topic: ready ? 'hos/cmd/kitchen/induction' : null,
        on: inductionRes.action === 'on',
        burners: inductionRes.burners || [],
        allowRemoteOn: !!inductionRes.allow_remote_on,
        online: nodeOnlineOf(devicesRes, d.node),
      });
    } else if (d.type === 'appliance') {
      // 전원만 있는 가전. 기기가 열셋이라 종류마다 분기를 두지 않는다 —
      // 하나 더 달 때마다 화면 코드를 고쳐야 하면 언젠가 깜빡한다.
      const st = applianceState[d.id] || {};
      items.push({
        kind: 'appliance', deviceId: d.id, name: d.name, protocol: d.protocol, ready, room,
        topic: ready ? `hos/cmd/appliance/${d.id}` : null,
        on: st.action === 'on',
        // 상태가 아직 한 번도 안 올라온 기기는 켜짐/꺼짐을 단정하지 않는다.
        known: st.action === 'on' || st.action === 'off',
        hint: d.hint || st.hint || null,
        online: nodeOnlineOf(devicesRes, d.node),
      });
    } else {
      // 전용 제어 도구가 없는 기기(type=other 등)는 등록 사실만 보여주고 토글을 노출하지 않는다.
      items.push({ kind: 'other', name: d.name, protocol: d.protocol, ready: false, topic: null, on: false, type: d.type, room });
    }
  }
  return items;
}

function matchesFilter(item) {
  if (deviceSearchText && !item.name.toLowerCase().includes(deviceSearchText)) return false;
  if (protocolFilterValue !== 'all' && item.protocol !== protocolFilterValue) return false;
  return true;
}

function renderIotGrid() {
  const grid = $('iotDeviceGrid');
  const meta = $('iotMeta');
  if (!grid) return;

  const all = flattenDevices();
  const items = all.filter(matchesFilter);
  meta.textContent = `등록 기기 ${all.length}개 · 표시 ${items.length}개`;

  if (items.length === 0) {
    grid.innerHTML = `<div class="empty-hint">${all.length === 0
      ? '등록된 기기가 없습니다. 아래 [기기 관리]에서 추가해주세요.'
      : '검색/필터 조건에 맞는 기기가 없습니다.'}</div>`;
    return;
  }

  grid.innerHTML = groupByRoom(items);
}

/// 기기를 방 단위로 묶어 그린다 (Apple Home · SmartThings 방식).
///
/// 방 순서는 devices.json에 등록된 순서를 따른다. 방이 지정되지 않은 기기는
/// 맨 뒤 '기타'로 모은다. 기기가 하나도 없는 방은 그리지 않는다 —
/// 빈 방만 늘어서 있으면 "뭔가 고장났나" 싶어진다.
function groupByRoom(items) {
  const rooms = (lastDeviceSnapshot?.devicesRes?.rooms) || [];
  const nameOf = Object.fromEntries(rooms.map((r) => [r.id, r.name]));
  const order = rooms.map((r) => r.id);

  const buckets = new Map();
  for (const it of items) {
    const key = it.room && nameOf[it.room] ? it.room : '__other__';
    if (!buckets.has(key)) buckets.set(key, []);
    buckets.get(key).push(it);
  }

  const keys = [...order.filter((k) => buckets.has(k))];
  if (buckets.has('__other__')) keys.push('__other__');

  return keys.map((key) => {
    const list = buckets.get(key);
    const label = key === '__other__' ? '기타' : nameOf[key];
    // 방 머리말에 "몇 개가 켜져 있는지"를 보여준다 — Apple Home이 하는 것.
    const onCount = list.filter((x) => x.on && x.online !== false).length;
    const sub = onCount > 0 ? `${onCount}개 켜짐` : '모두 꺼짐';
    return `<section class="room-group">
      <header class="room-group-head">
        <h3 class="room-group-name">${escapeHtml(label)}</h3>
        <span class="room-group-sub${onCount > 0 ? ' on' : ''}">${sub}</span>
      </header>
      <div class="device-grid">${list.map(deviceCardHtml).join('')}</div>
    </section>`;
  }).join('');
}

/// 기기 관리 목록에 적는 명령 토픽.
///
/// 예전엔 **종류를 안 보고** 무조건 `hos/cmd/{room}/light` 를 적었다 — 커튼
/// 옆에도 /light 가 적혀 있었고, 등이 두 개인 방에서는 둘 다 같은 토픽으로 보였다.
function cmdTopicOf(roomId, d) {
  if (!isReady(d.protocol)) return null;
  if (d.type === 'light') return `hos/cmd/${roomId}/light/${d.id}`;
  if (d.type === 'curtain') return `hos/cmd/${roomId}/curtain`;
  if (d.type === 'tv') return `hos/cmd/${roomId}/tv`;
  return null;
}

/// 기기 하나를 타일 HTML로. 방 그룹 렌더러가 이걸 호출한다.
function deviceCardHtml(item) {
    // 담당 ESP32 노드가 꺼져 있으면 조작해도 아무 일도 안 일어난다.
    // 되는 것처럼 보이게 두지 않고 명시적으로 오프라인 표시 + 조작 차단.
    const offline = item.online === false;
    const cls = `device-card${item.on && !offline ? ' on' : ''}${item.ready ? '' : ' pending'}${offline ? ' offline' : ''}`;
    const offlineBadge = offline ? '<span class="offline-badge">기기 오프라인</span>' : '';
    const head = (icon, control) =>
      `<div class="dc-top"><div class="dc-icon">${icon}</div>${control}</div>`;
    const toggle = (handler, checked) =>
      `<label class="toggle-switch"><input type="checkbox" ${checked ? 'checked' : ''} ${item.ready && !offline ? '' : 'disabled'} onchange="${handler}"><span class="toggle-slider"></span></label>`;

    if (item.kind === 'light') {
      // 밝기 슬라이더는 없앴다. 줄조명을 릴레이로 켜고 끄는 구조라 중간이 없는데,
      // 슬라이더가 있으면 끌 수 있는 것처럼 보이고 끌어도 아무 일이 없었다.
      return `<div class="${cls}">
        ${head(ICON_LIGHT, toggle(`toggleLight('${escapeAttr(item.roomId)}', '${escapeAttr(item.lightId)}', this.checked)`, item.on))}
        <div><div class="dc-name">${escapeHtml(item.name)}</div>${topicLine(item.topic)}</div>
        ${protocolBadge(item.protocol)}${offlineBadge}
        ${item.ready ? `<div class="dc-sub">${item.known ? (item.on ? '켜짐' : '꺼짐') : '상태 확인 중'}</div>` : ''}
      </div>`;
    }

    if (item.kind === 'curtain') {
      const label = item.known
        ? (item.position === 0 ? '닫힘' : item.position === 100 ? '활짝 열림' : `${item.position}% 열림`)
        : '상태 확인 중';
      return `<div class="${cls}">
        ${head(ICON_CURTAIN, toggle(`toggleCurtain('${escapeAttr(item.roomId)}', this.checked)`, item.on))}
        <div><div class="dc-name">${escapeHtml(item.name)}</div>${topicLine(item.topic)}</div>
        ${protocolBadge(item.protocol)}${offlineBadge}
        ${item.ready ? `<div class="dc-sub">${label}</div>` : ''}
      </div>`;
    }

    if (item.kind === 'appliance') {
      // hint 는 '켜는 쪽이 무엇인지' 알려주는 쪽지다(가스차단기는 on 이 잠그는 쪽).
      // 사람도 그걸 알아야 하므로 화면에도 적는다.
      return `<div class="${cls}">
        ${head(ICON_PLUG, toggle(`toggleAppliance('${escapeAttr(item.deviceId)}', this.checked)`, item.on))}
        <div><div class="dc-name">${escapeHtml(item.name)}</div>${topicLine(item.topic)}</div>
        ${protocolBadge(item.protocol)}${offlineBadge}
        ${item.ready ? `<div class="dc-sub">${item.known ? (item.on ? '켜짐' : '꺼짐') : '상태 확인 중'}</div>` : ''}
        ${item.hint ? `<div class="dc-note">${escapeHtml(item.hint)}</div>` : ''}
      </div>`;
    }

    if (item.kind === 'aircon') {
      return `<div class="${cls}">
        ${head(ICON_AIRCON, '')}
        <div><div class="dc-name">${escapeHtml(item.name)}</div>${topicLine(item.topic)}</div>
        ${protocolBadge(item.protocol)}${offlineBadge}
        <div class="dc-row"><span>상단팬</span>${toggle("toggleAirconFan('upper', this.checked)", item.upperOn)}</div>
        <div class="dc-row"><span>하단팬</span>${toggle("toggleAirconFan('lower', this.checked)", item.lowerOn)}</div>
      </div>`;
    }

    if (item.kind === 'induction') {
      // 3구를 각각 따로 켜고 끈다. 안전 설정상 원격으로 켤 수 없으면 켜는 토글은 비활성.
      const lockNote = item.allowRemoteOn ? '' : '<div class="dc-note">안전상 원격으로 끄기만 가능</div>';
      const burners = (item.burners || []).map((b) => {
        const canTurnOn = item.allowRemoteOn || b.action === 'on';
        const enabled = item.ready && !offline && canTurnOn;
        return `<div class="dc-row">
          <span>${b.index}구${b.action === 'on' ? ` · 화력 ${b.level}` : ''}</span>
          <label class="toggle-switch"><input type="checkbox" ${b.action === 'on' ? 'checked' : ''} ${enabled ? '' : 'disabled'}
            onchange="toggleBurner(${b.index}, this.checked)"><span class="toggle-slider"></span></label>
        </div>`;
      }).join('');

      return `<div class="${cls}">
        ${head(ICON_INDUCTION, '')}
        <div><div class="dc-name">${escapeHtml(item.name)}</div>${topicLine(item.topic)}</div>
        ${protocolBadge(item.protocol)}${offlineBadge}
        ${item.ready ? burners + lockNote : ''}
      </div>`;
    }

    if (item.kind === 'dryer') {
      const progress = item.progress ?? 0;
      return `<div class="${cls}">
        ${head(ICON_DRYER, toggle('toggleDryer(this.checked)', item.on))}
        <div><div class="dc-name">${escapeHtml(item.name)}</div>${topicLine(item.topic)}</div>
        ${protocolBadge(item.protocol)}${offlineBadge}
        ${item.ready ? `
          <div class="progress-track"><div class="progress-fill" style="width:${progress}%"></div></div>
          <div class="dc-sub">${item.on ? `건조 중 · 진행률 ${item.progress != null ? progress + '%' : '미설정'}` : '꺼짐'}</div>` : ''}
      </div>`;
    }

    if (item.kind === 'washer') {
      const progress = item.progress ?? 0;
      const doorLabel = item.door ? (WASHER_DOOR_LABELS[item.door] || item.door) : '미설정';
      return `<div class="${cls}">
        ${head(ICON_WASHER, toggle('toggleWasher(this.checked)', item.on))}
        <div><div class="dc-name">${escapeHtml(item.name)}</div>${topicLine(item.topic)}</div>
        ${protocolBadge(item.protocol)}
        ${item.ready ? `
          <select class="course-select" ${item.on ? '' : 'disabled'} onchange="setWasherCourse(this.value)">
            <option value="standard" ${item.course === 'standard' ? 'selected' : ''}>표준</option>
            <option value="bedding" ${item.course === 'bedding' ? 'selected' : ''}>이불</option>
            <option value="power" ${item.course === 'power' ? 'selected' : ''}>강력</option>
          </select>
          <div class="progress-track"><div class="progress-fill" style="width:${progress}%"></div></div>
          <div class="dc-sub">진행률 ${item.progress != null ? progress + '%' : '미설정'} · 도어 ${doorLabel}</div>` : ''}
      </div>`;
    }

    return `<div class="${cls}">
      ${head(ICON_PLUG, '')}
      <div><div class="dc-name">${escapeHtml(item.name)}</div></div>
      ${protocolBadge(item.protocol)}
      <div class="dc-sub">type: ${escapeHtml(item.type)} · 전용 제어 도구 없음</div>
    </div>`;
}

/// 대시보드 우측 "기기 한눈에 보기" - IoT 페이지와 같은 상태를 압축해 보여준다.
function renderGlance() {
  const el = $('glanceList');
  if (!el) return;
  const items = flattenDevices();
  if (items.length === 0) {
    el.innerHTML = '<div class="empty-hint">등록된 기기가 없습니다.</div>';
    return;
  }
  el.innerHTML = items.map((item) => {
    let sub;
    if (!item.ready) sub = `${item.protocol} · 지원 준비 중`;
    else if (item.kind === 'light') sub = item.known ? (item.on ? '켜짐' : '꺼짐') : '상태 확인 중';
    else if (item.kind === 'aircon') sub = `상단팬 ${item.upperOn ? '가동' : '정지'} · 하단팬 ${item.lowerOn ? '가동' : '정지'}`;
    else if (item.kind === 'appliance') sub = item.known ? (item.on ? '켜짐' : '꺼짐') : '상태 확인 중';
    else if (item.kind === 'curtain') {
      sub = item.known
        ? (item.position === 0 ? '닫힘' : item.position === 100 ? '활짝 열림' : `${item.position}% 열림`)
        : '상태 확인 중';
    }
    else if (item.kind === 'washer') {
      const course = item.course ? (WASHER_COURSE_LABELS[item.course] || item.course) : '코스 미설정';
      sub = item.on ? `${course} · 진행 ${item.progress != null ? item.progress + '%' : '미설정'}` : '꺼짐';
    } else if (item.kind === 'dryer') {
      sub = item.on ? `건조 중 · 진행 ${item.progress != null ? item.progress + '%' : '미설정'}` : '꺼짐';
    } else if (item.kind === 'induction') {
      // 3구 중 켜진 화구만 요약해서 보여준다.
      const onBurners = (item.burners || []).filter((b) => b.action === 'on');
      sub = onBurners.length
        ? onBurners.map((b) => `${b.index}구 화력${b.level}`).join(' · ')
        : '꺼짐';
    } else sub = `type: ${item.type}`;

    return `<div class="glance-row">
      <div class="glance-left">
        <span class="glance-dot${item.on ? ' on' : ''}"></span>
        <div><div class="glance-name">${escapeHtml(item.name)}</div><div class="glance-sub">${escapeHtml(sub)}</div></div>
      </div>
    </div>`;
  }).join('');
}

refreshDeviceState();
setInterval(refreshDeviceState, 2000);

// ===================== 직접 제어 (LLM을 거치지 않고 tools.rs를 바로 호출) =====================
/// 공용 가전 하나를 켜고 끈다. 보드가 빠져 있으면 서버가 거절한다 —
/// 화면에서 막는 것과 서버에서 막는 것이 **둘 다** 있어야 한다. 말로 들어오는
/// 길(에이전트)도 같은 관문을 지난다.
async function toggleAppliance(deviceId, isOn) {
  await fetch('/api/appliances/control', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ device: deviceId, action: isOn ? 'on' : 'off' }),
  });
  refreshDeviceState();
}

/// 커튼을 열고 닫는다. 타일에서는 양끝만 — '반만 열어줘'는 말로 한다.
async function toggleCurtain(roomId, isOpen) {
  await fetch(`/api/rooms/${roomId}/curtain/control`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ action: isOpen ? 'open' : 'close' }),
  });
  refreshDeviceState();
}

/// 등 하나를 켜고 끈다. lightId 를 비우면 그 방의 등이 전부 함께 움직인다.
async function toggleLight(roomId, lightId, isOn) {
  const body = { action: isOn ? 'on' : 'off' };
  if (lightId) body.light = lightId;
  await fetch(`/api/rooms/${roomId}/light/control`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  refreshDeviceState();
}
async function toggleAirconFan(fan, isOn) {
  await fetch('/api/aircon/control', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ action: isOn ? 'on' : 'off', fan }),
  });
  refreshDeviceState();
}
async function toggleWasher(isOn) {
  await fetch('/api/washer/control', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ action: isOn ? 'on' : 'off' }),
  });
  refreshDeviceState();
}
async function setWasherCourse(course) {
  await fetch('/api/washer/control', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ course }),
  });
  refreshDeviceState();
}

// ===================== IoT 툴바 (검색 / 프로토콜 필터) =====================
$('deviceSearch').addEventListener('input', (e) => {
  deviceSearchText = e.target.value.trim().toLowerCase();
  renderIotGrid();
});
$('protocolFilter').querySelectorAll('.pill').forEach((pill) => {
  pill.addEventListener('click', () => {
    $('protocolFilter').querySelectorAll('.pill').forEach((p) => p.classList.remove('active'));
    pill.classList.add('active');
    protocolFilterValue = pill.dataset.protocol;
    renderIotGrid();
  });
});
$('addDeviceBtn').addEventListener('click', () => {
  $('deviceManageSection').scrollIntoView({ behavior: 'smooth', block: 'start' });
});

// ===================== 시스템 리소스 (GET /api/system) =====================
function setRing(ringId, percent) {
  const ring = $(ringId);
  if (!ring) return;
  const p = Math.max(0, Math.min(100, percent));
  ring.setAttribute('stroke-dashoffset', (RING_CIRCUMFERENCE * (1 - p / 100)).toFixed(1));
}

function formatUptime(secs) {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  return d > 0 ? `${d}d ${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}`
               : `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}`;
}

async function refreshSystem() {
  try {
    const s = await fetch('/api/system').then((r) => r.json());

    if (s.cpu_percent != null) {
      $('valCpu').textContent = `${s.cpu_percent.toFixed(0)}%`;
      setRing('ringCpu', s.cpu_percent);
    }
    if (s.mem_percent != null && s.mem_total_kb != null) {
      $('valMem').textContent = `${(s.mem_used_kb / 1048576).toFixed(1)}G`;
      $('labelMem').textContent = `RAM / ${(s.mem_total_kb / 1048576).toFixed(1)}G`;
      setRing('ringMem', s.mem_percent);
    }
    // 온도 센서를 못 읽으면 카드를 숨긴다 (가짜 숫자를 만들지 않는다).
    if (s.temp_c != null) {
      $('statTemp').classList.remove('hidden');
      $('valTemp').textContent = `${s.temp_c.toFixed(0)}°C`;
      setRing('ringTemp', s.temp_c); // 0~100°C를 그대로 비율로 사용
    } else {
      $('statTemp').classList.add('hidden');
    }
    if (s.uptime_secs != null) {
      $('valUptime').textContent = formatUptime(s.uptime_secs);
      $('connUptime').textContent = formatUptime(s.uptime_secs);
    }

    if (s.host) {
      $('dashMeta').textContent = [s.host.model, s.host.hostname, s.host.arch].filter(Boolean).join(' · ');
    }
    if (s.agent) {
      // 전체 URL을 그대로 쓰면 길어서 제목을 밀어낸다. 설정 화면과 같은 기준으로
      // "어느 컴퓨터의 모델인지"를 보여주는 쪽이 짧고 의미도 분명하다.
      const loc = classifyEngineLocation(s.agent.base_url);
      $('agentModel').textContent = `${s.agent.model} · ${loc.label}`;
      $('agentModel').title = s.agent.base_url;
    }
    if (s.mqtt) {
      $('connMqtt').textContent = `${s.mqtt.host}:${s.mqtt.port}${s.mqtt.mock ? ' (mock)' : ''}`;
    }

    const now = new Date();
    $('dashUpdated').textContent = `갱신 ${String(now.getHours()).padStart(2, '0')}:${String(now.getMinutes()).padStart(2, '0')}:${String(now.getSeconds()).padStart(2, '0')}`;
    $('dashStatusPill').classList.remove('stale');
  } catch (e) {
    $('dashStatusPill').classList.add('stale');
    $('dashUpdated').textContent = '조회 실패';
    console.error('시스템 상태 조회 실패', e);
  }
}
refreshSystem();
setInterval(refreshSystem, 3000);

// ===================== 실시간 로그 (GET /api/logs) =====================
const LOG_LEVEL_CLASS = { INFO: 'lvl-info', WARN: 'lvl-warn', ERROR: 'lvl-error', DEBUG: 'lvl-debug', TRACE: 'lvl-trace' };

async function refreshLogs() {
  const panel = $('logPanel');
  try {
    const lines = await fetch('/api/logs').then((r) => r.json());
    if (!Array.isArray(lines) || lines.length === 0) {
      panel.innerHTML = '<div class="log-line">아직 기록된 로그가 없습니다.</div>';
      return;
    }
    // 서버가 "HH:MM:SS LEVEL target message" 형태로 만들어 보낸다.
    panel.innerHTML = lines.map((line) => {
      const m = line.match(/^(\S+)\s+(\w+)\s+(\S+)\s?([\s\S]*)$/);
      if (!m) return `<div class="log-line">${escapeHtml(line)}</div>`;
      const [, time, level, target, rest] = m;
      const cls = LOG_LEVEL_CLASS[level] || '';
      return `<div class="log-line">${escapeHtml(time)} <span class="lvl ${cls}">[${escapeHtml(level)}]</span> <span class="log-target">${escapeHtml(target)}</span> ${escapeHtml(rest)}</div>`;
    }).join('');
    // 항상 최신 줄이 보이도록 맨 아래로 스크롤한다.
    panel.scrollTop = panel.scrollHeight;
  } catch (e) {
    console.error('로그 조회 실패', e);
  }
}
refreshLogs();
setInterval(refreshLogs, 3000);

// ===================== 기기 관리 (방/독립 기기 CRUD) =====================
const roomListEl = $('roomList');
const roomFormError = $('roomFormError');
const standaloneListEl = $('standaloneList');
const standaloneFormError = $('standaloneFormError');

const devProtocolPicker = $('devProtocolPicker');
const devTypePicker = $('devTypePicker');
const newDevTypeOther = $('newDevTypeOther');
initPickerGroup(devProtocolPicker);
initPickerGroup(devTypePicker);
devTypePicker.addEventListener('picker-change', (e) => {
  newDevTypeOther.style.display = e.detail === 'other' ? 'block' : 'none';
});

async function refreshDeviceManage() {
  try {
    const data = await fetch('/api/devices').then((r) => r.json());

    roomListEl.innerHTML = (data.rooms || []).length === 0
      ? '<div class="empty-hint">등록된 방이 없습니다.</div>'
      : data.rooms.map((room) => `
        <div class="room-manage-card" data-room-id="${escapeAttr(room.id)}">
          <div class="room-manage-header">
            <div><span class="room-manage-title">${escapeHtml(room.name)}</span><span class="room-manage-id">${escapeHtml(room.id)}</span></div>
            <button class="icon-btn" onclick="deleteRoom('${escapeAttr(room.id)}')">방 삭제</button>
          </div>
          ${(room.devices || []).length === 0
            ? '<div class="no-devices">등록된 기기가 없습니다.</div>'
            : room.devices.map((d) => `
              <div class="device-row">
                <div class="device-left">
                  <span>${escapeHtml(d.name)}</span>
                  ${protocolBadge(d.protocol)}
                  ${cmdTopicOf(room.id, d) ? `<span class="dc-topic">${escapeHtml(cmdTopicOf(room.id, d))}</span>` : ''}
                </div>
                <button class="icon-btn" onclick="deleteDevice('${escapeAttr(room.id)}', '${escapeAttr(d.id)}')">삭제</button>
              </div>
            `).join('')
          }
          <div class="device-add-row">
            <input type="text" placeholder="기기 id (예: light)" class="field-input dev-id-input">
            <input type="text" placeholder="기기 이름 (예: 서재 조명)" class="field-input dev-name-input">
            <div class="picker-group compact dev-protocol-picker">
              <button type="button" class="picker-card active" data-value="pico">💡 Pico</button>
              <button type="button" class="picker-card" data-value="esp32">🔧 ESP32</button>
              <button type="button" class="picker-card" data-value="matter">🏠 Matter</button>
            </div>
            <button class="btn-sm" onclick="addDevice(this, '${escapeAttr(room.id)}')">기기 추가</button>
          </div>
          <div class="form-error dev-error"></div>
        </div>
      `).join('');

    // 방마다 새로 그려진 protocol 픽커에 클릭 핸들러를 붙인다.
    roomListEl.querySelectorAll('.dev-protocol-picker').forEach(initPickerGroup);

    const standalone = data.standalone_devices || [];
    standaloneListEl.innerHTML = standalone.length === 0
      ? '<div class="empty-hint">등록된 독립 기기가 없습니다.</div>'
      : standalone.map((d) => `
        <div class="device-row">
          <div class="device-left">
            <span>${escapeHtml(d.name)}</span>
            <span class="room-manage-id">(${escapeHtml(d.type)})</span>
            ${protocolBadge(d.protocol)}
          </div>
          <button class="icon-btn" onclick="deleteStandaloneDevice('${escapeAttr(d.id)}')">삭제</button>
        </div>
      `).join('');
  } catch (e) {
    console.error('기기 목록 조회 실패', e);
  }
}
refreshDeviceManage();

$('addRoomForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  roomFormError.textContent = '';
  const id = $('newRoomId').value.trim();
  const name = $('newRoomName').value.trim();

  try {
    const res = await fetch('/api/rooms', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id, name }),
    });
    const data = await res.json();
    if (!res.ok) {
      roomFormError.textContent = data.error || '방 추가 실패';
      return;
    }
    $('newRoomId').value = '';
    $('newRoomName').value = '';
    refreshDeviceManage();
    refreshDeviceState();
  } catch (err) {
    roomFormError.textContent = '서버 통신 실패';
  }
});

$('addStandaloneForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  standaloneFormError.textContent = '';
  const id = $('newDevId').value.trim();
  const name = $('newDevName').value.trim();
  const protocol = getPickerValue(devProtocolPicker) || 'esp32';
  let type = getPickerValue(devTypePicker) || 'light';
  if (type === 'other') {
    type = newDevTypeOther.value.trim();
  }

  try {
    const res = await fetch('/api/standalone-devices', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id, name, type, protocol }),
    });
    const data = await res.json();
    if (!res.ok) {
      standaloneFormError.textContent = data.error || '기기 추가 실패';
      return;
    }
    $('newDevId').value = '';
    $('newDevName').value = '';
    newDevTypeOther.value = '';
    refreshDeviceManage();
    refreshDeviceState();
  } catch (err) {
    standaloneFormError.textContent = '서버 통신 실패';
  }
});

async function deleteStandaloneDevice(deviceId) {
  if (!confirm(`'${deviceId}' 기기를 삭제할까요?`)) return;
  await fetch(`/api/standalone-devices/${deviceId}`, { method: 'DELETE' });
  refreshDeviceManage();
  refreshDeviceState();
}

async function deleteRoom(roomId) {
  if (!confirm(`'${roomId}' 방을 삭제할까요? 안의 기기도 함께 삭제됩니다.`)) return;
  await fetch(`/api/rooms/${roomId}`, { method: 'DELETE' });
  refreshDeviceManage();
  refreshDeviceState();
}

async function deleteDevice(roomId, deviceId) {
  if (!confirm(`'${deviceId}' 기기를 삭제할까요?`)) return;
  await fetch(`/api/rooms/${roomId}/devices/${deviceId}`, { method: 'DELETE' });
  refreshDeviceManage();
  refreshDeviceState();
}

async function addDevice(buttonEl, roomId) {
  const card = buttonEl.closest('.room-manage-card');
  const id = card.querySelector('.dev-id-input').value.trim();
  const name = card.querySelector('.dev-name-input').value.trim();
  // 방에 새로 다는 기기는 조명이고, 조명은 전부 Pico 릴레이가 맡는다.
  const protocol = getPickerValue(card.querySelector('.dev-protocol-picker')) || 'pico';
  const errorEl = card.querySelector('.dev-error');
  errorEl.textContent = '';

  try {
    const res = await fetch(`/api/rooms/${roomId}/devices`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ id, name, protocol, type: 'light' }),
    });
    const data = await res.json();
    if (!res.ok) {
      errorEl.textContent = data.error || '기기 추가 실패';
      return;
    }
    refreshDeviceManage();
    refreshDeviceState();
  } catch (err) {
    errorEl.textContent = '서버 통신 실패';
  }
}

// ===================== 녹음 + WAV 인코딩 =====================
const micBtn = $('micBtn');
const statusEl = $('status');
const conversationEl = $('conversation');
const conversationEmptyEl = $('conversationEmpty');
const transcriptText = $('transcriptText');
const replyText = $('replyText');
const ttsAudio = $('ttsAudio');

let audioContext, mediaStream, sourceNode, processorNode;
let recordedSamples = [];
let recording = false;

function setStatus(text, isError) {
  statusEl.textContent = text;
  statusEl.classList.toggle('error', !!isError);
}

function showConversation(transcript, reply) {
  conversationEmptyEl.style.display = 'none';
  conversationEl.style.display = 'flex';
  transcriptText.textContent = transcript;
  replyText.textContent = reply;
}

function encodeWAV(samples, sampleRate) {
  const buffer = new ArrayBuffer(44 + samples.length * 2);
  const view = new DataView(buffer);
  function writeString(offset, str) {
    for (let i = 0; i < str.length; i++) view.setUint8(offset + i, str.charCodeAt(i));
  }
  writeString(0, 'RIFF');
  view.setUint32(4, 36 + samples.length * 2, true);
  writeString(8, 'WAVE');
  writeString(12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeString(36, 'data');
  view.setUint32(40, samples.length * 2, true);
  let offset = 44;
  for (let i = 0; i < samples.length; i++, offset += 2) {
    let s = Math.max(-1, Math.min(1, samples[i]));
    view.setInt16(offset, s < 0 ? s * 0x8000 : s * 0x7FFF, true);
  }
  return new Blob([view], { type: 'audio/wav' });
}

async function startRecording() {
  if (recording) return;
  recording = true;
  recordedSamples = [];
  // **기다려야 한다.** 받아쓰기가 마이크를 놓기 전에 녹음을 열면 빈 소리가 담긴다.
  await wake.pause();
  micBtn.classList.add('recording');
  setStatus('듣는 중...');

  mediaStream = await window.hosGetUserMedia({
    echoCancellation: true,
    noiseSuppression: true,
    autoGainControl: true,
  });
  audioContext = new (window.AudioContext || window.webkitAudioContext)();
  sourceNode = audioContext.createMediaStreamSource(mediaStream);
  processorNode = audioContext.createScriptProcessor(4096, 1, 1);

  processorNode.onaudioprocess = (e) => {
    const input = e.inputBuffer.getChannelData(0);
    recordedSamples.push(new Float32Array(input));
  };

  sourceNode.connect(processorNode);
  processorNode.connect(audioContext.destination);
}

async function stopRecording() {
  if (!recording) return;
  recording = false;
  micBtn.classList.remove('recording');

  processorNode.disconnect();
  sourceNode.disconnect();
  mediaStream.getTracks().forEach((t) => t.stop());
  const sampleRate = audioContext.sampleRate;
  await audioContext.close();

  const totalLength = recordedSamples.reduce((sum, arr) => sum + arr.length, 0);
  if (totalLength === 0) {
    setStatus('녹음된 소리가 없어요.', true);
    wake.resume();
    return;
  }
  const merged = new Float32Array(totalLength);
  let offset = 0;
  for (const arr of recordedSamples) {
    merged.set(arr, offset);
    offset += arr.length;
  }

  const wavBlob = encodeWAV(merged, sampleRate);
  setStatus('처리 중...');

  try {
    const res = await fetch('/api/voice', { method: 'POST', body: wavBlob });
    const data = await res.json();

    if (data.error) {
      setStatus('오류: ' + data.error, true);
      return;
    }

    showConversation(data.transcript || '(인식 안 됨)', data.reply || '');
    setStatus('');

    await playTts(data.audio_base64);

    refreshDeviceState();
    refreshLogs();
  } catch (e) {
    setStatus('서버 통신 실패', true);
    console.error(e);
  } finally {
    // 방 분위기가 달라졌을 수 있으니 소음을 다시 재고 감시를 되살린다.
    wake.resume();
    wake.recalibrate();
  }
}

micBtn.addEventListener('mousedown', startRecording);
micBtn.addEventListener('touchstart', (e) => { e.preventDefault(); startRecording(); });
micBtn.addEventListener('mouseup', stopRecording);
micBtn.addEventListener('mouseleave', () => { if (recording) stopRecording(); });
micBtn.addEventListener('touchend', (e) => { e.preventDefault(); stopRecording(); });

// ===================== 텍스트 명령 입력 =====================
const textCommandInput = $('textCommandInput');
const textCommandBtn = $('textCommandBtn');

// 한 번에 하나만 보낸다.
//
// 왜: 2026-11-11 전시장에서 **같은 말이 두 번 들어갔다.** 단추를 disabled 로
// 바꾸기는 했지만 **들어올 때 그걸 확인하지 않아서**, 두 번째 호출이 그냥
// 통과했다. 집이 같은 명령을 두 번 실행하고 두 번 답한다.
let sendingText = false;

async function sendTextCommand() {
  if (sendingText) return;
  const text = textCommandInput.value.trim();
  if (!text) return;

  sendingText = true;
  textCommandBtn.disabled = true;
  setStatus('처리 중...');

  try {
    const res = await fetch('/api/text', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text }),
    });
    const data = await res.json();

    if (data.error) {
      setStatus('오류: ' + data.error, true);
      return;
    }

    showConversation(data.transcript || text, data.reply || '');
    setStatus('');
    textCommandInput.value = '';

    if (data.audio_base64) {
      ttsAudio.src = 'data:audio/wav;base64,' + data.audio_base64;
      ttsAudio.play().catch((err) => console.warn('오디오 자동재생 실패', err));
    }

    refreshDeviceState();
    refreshLogs();
  } catch (e) {
    setStatus('서버 통신 실패', true);
    console.error(e);
  } finally {
    textCommandBtn.disabled = false;
  sendingText = false;
  }
}

textCommandBtn.addEventListener('click', sendTextCommand);
textCommandInput.addEventListener('keydown', (e) => {
  // 한글은 Enter 가 **두 번** 온다. 한 번은 조합(받침 등)을 끝내는 Enter 고,
  // 한 번은 진짜 전송 Enter 다. 앞의 것은 isComposing(또는 keyCode 229)로
  // 구별할 수 있다 — 그걸 안 거르면 같은 말이 두 번 들어간다.
  if (e.isComposing || e.keyCode === 229) return;
  if (e.key === 'Enter') sendTextCommand();
});

// ===================== AI & 시스템 설정 (GET/POST /api/settings) =====================
// API 키는 서버가 마스킹한 값만 내려주므로 입력칸을 비워두고, 비워둔 채 저장하면 서버가
// "변경 없음"으로 처리한다 (마스킹 문자열을 그대로 저장해 키가 날아가는 사고 방지).
let settingsLoaded = false;

function setNote(el, text, isError) {
  el.textContent = text;
  el.classList.toggle('error', !!isError);
  if (text && !isError) {
    setTimeout(() => { if (el.textContent === text) el.textContent = ''; }, 4000);
  }
}


// Base URL의 호스트만 보고 "지금 어느 컴퓨터의 모델을 쓰는지" 분류한다.
// HOS는 집 안 모델이든 외부 API든 똑같이 OpenAI 호환 API로 부르므로, 코드가 아니라
// 주소가 유일한 차이다. 전시에서 Base URL을 바꾸면 이 뱃지가 그대로 뒤집힌다.
function classifyEngineLocation(baseUrl) {
  let host = '';
  try {
    host = new URL(String(baseUrl || '').trim()).hostname.toLowerCase();
  } catch (e) {
    return { kind: 'unknown', label: '주소 확인 필요', hint: '' };
  }
  if (!host) return { kind: 'unknown', label: '주소 확인 필요', hint: '' };

  if (host === 'localhost' || host === '127.0.0.1' || host === '::1' || host === '[::1]') {
    return { kind: 'local', label: '이 기기', hint: '젯슨 안에서 추론합니다.' };
  }

  const v4 = host.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (v4) {
    const a = +v4[1], b = +v4[2];
    const privateRange = a === 10 || (a === 192 && b === 168) || (a === 172 && b >= 16 && b <= 31);
    if (privateRange) {
      return { kind: 'local', label: '집 안 네트워크', hint: `집 안의 다른 컴퓨터(${host})에서 추론합니다.` };
    }
  }
  if (host.endsWith('.local')) {
    return { kind: 'local', label: '집 안 네트워크', hint: `집 안의 다른 컴퓨터(${host})에서 추론합니다.` };
  }

  return {
    kind: 'remote',
    label: '외부 API',
    hint: '추론만 외부에서 합니다. 음성 인식·합성과 기기 제어는 젯슨 안에서 동작합니다.',
  };
}

function renderEngineLocation() {
  const badge = $('engineLocation');
  const hint = $('engineLocationHint');
  if (!badge) return;
  const info = classifyEngineLocation($('setBaseUrl') ? $('setBaseUrl').value : '');
  badge.textContent = info.label;
  badge.classList.toggle('remote', info.kind === 'remote');
  badge.classList.toggle('unknown', info.kind === 'unknown');
  if (hint) hint.textContent = info.hint;
}

function applySettings(s) {
  $('setBaseUrl').value = s.lm_studio_base_url || '';
  renderEngineLocation();
  $('setModel').value = s.lm_studio_model || '';
  $('setPersona').value = s.system_prompt_persona || '';
  // 읽기 전용. textContent 로 넣어 서버 글이 화면 태그로 해석되지 않게 한다.
  // 강조 표시(**)만 떼고 보여준다 — 글자는 그대로다. 심사위원이 보는 화면에
  // 별표가 흩어져 있으면 읽기 어렵고, 마침 이 규칙 8번이 별표를 쓰지 말라는 내용이다.
  if ($('topRules')) {
    $('topRules').textContent = (s.top_rules || '(불러오지 못했습니다)').replace(/\*\*/g, '');
  }
  // 저장된 안전 설정을 토글에 반영한다(안 하면 항상 꺼진 것처럼 보인다).
  $('setInductionAllowOn').checked = !!s.induction_allow_remote_on;
  $('setTimezone').value = s.timezone || '';
  if ($('setAgentName')) $('setAgentName').value = s.agent_name || '';
  // 호출어 안내가 실제 설정값과 달라지면 사람들이 엉뚱한 이름을 부른다.
  if ($('wakeNameHint')) $('wakeNameHint').textContent = s.agent_name || '루미';
  $('setApiKey').value = '';
  $('apiKeyHint').textContent = s.has_api_key
    ? `저장된 키: ${s.api_key_masked} · 비워두면 그대로 유지됩니다`
    : '저장된 키 없음';

  const b = s.boot || {};
  $('bootMqtt').textContent = `${b.mqtt_broker_host}:${b.mqtt_broker_port}${b.mqtt_mock_mode ? ' (mock)' : ''}`;
  $('bootBind').textContent = `${b.bind_addr}:${b.bind_port}`;
  $('bootDevicesFile').textContent = b.devices_file || '-';
  $('bootWhisper').textContent = b.whisper_model_path || '-';
  $('bootPiperModel').textContent = b.piper_model_path || '-';
  $('bootPiperBin').textContent = b.piper_binary_path || '-';

  // 음성. 받아쓰기와 말 만들기를 한 자리에서 본다 — 전시에서 둘을 같이 켜고 끈다.
  if ($('setSttEngine')) {
    $('setSttEngine').value = s.stt_engine || 'local';
    $('setSttModel').value = s.stt_model || '';
    $('setTtsEngine').value = s.tts_engine || 'local';
    $('setTtsModel').value = s.tts_model || '';
    // 저장된 목소리가 목록에 없으면(설정 파일을 손으로 고친 경우) 칸을 만들어 준다.
    const sel = $('setTtsVoice');
    const v = s.tts_voice || 'aoede';
    if (![...sel.options].some((o) => o.value === v)) sel.add(new Option(v, v));
    sel.value = v;
    renderVoiceBadges();
  }

  // 구글 캘린더를 그대로 끼워 넣는다. 우리가 그린 목록보다 사용자에게 익숙하다.
  renderCalendar(s.calendar_embed_id || '');

  // 메일. 비밀번호 칸은 항상 비워 둔다 — 가린 값을 그대로 저장하는 사고를 막는다.
  if ($('setMailEnabled')) {
    $('setMailEnabled').value = s.mail_enabled ? 'on' : 'off';
    $('setMailUser').value = s.mail_user || '';
    $('setMailHost').value = s.mail_host || '';
    $('setMailPassword').value = '';
    $('mailPasswordHint').textContent = s.has_mail_password
      ? '저장되어 있습니다 · 비워두면 그대로 유지됩니다'
      : '저장된 비밀번호 없음';
  }

  $('settingsMeta').textContent = `${s.lm_studio_model} · ${s.lm_studio_base_url}`;
}

// 지금 어디서 말을 처리하는지 한눈에 보이게 한다. 전시의 핵심 주장이
// "집 안에서 끝난다"라서, 외부로 나가는 상태를 숨기지 않고 띄운다.
function renderVoiceBadges() {
  const pairs = [
    ['setSttEngine', 'sttBadge', 'sttHint',
      '젯슨 안의 whisper. 밖으로 소리가 나가지 않지만 한 문장에 13초쯤 걸립니다.',
      '게이트웨이로 보냅니다. 같은 문장이 6초쯤이고 받아쓴 글도 더 정확합니다.'],
    ['setTtsEngine', 'ttsBadge', 'ttsHint',
      '젯슨 안의 Piper. 2.5초쯤이고 목소리는 하나입니다.',
      '게이트웨이의 목소리. 4초쯤으로 더 느리지만 목소리가 자연스럽습니다.'],
  ];
  for (const [selId, badgeId, hintId, localHint, remoteHint] of pairs) {
    const sel = $(selId);
    const badge = $(badgeId);
    if (!sel || !badge) continue;
    const remote = sel.value === 'remote';
    badge.textContent = remote ? '외부' : '집 안';
    badge.classList.toggle('remote', remote);
    if ($(hintId)) $(hintId).textContent = remote ? remoteHint : localHint;
  }
  // 집 안 Piper 는 목소리가 하나다. 고를 수 있는 것처럼 두면 골라도 안 바뀐다.
  const voiceSel = $('setTtsVoice');
  if (voiceSel) voiceSel.disabled = $('setTtsEngine').value !== 'remote';
}

async function loadSettings() {
  try {
    const s = await fetch('/api/settings').then((r) => r.json());
    applySettings(s);
    settingsLoaded = true;
  } catch (e) {
    $('settingsMeta').textContent = '설정 조회 실패';
    console.error('설정 조회 실패', e);
  }
}

/// 부분 갱신을 보낸다. 성공하면 서버가 돌려준 최신 설정으로 화면을 다시 그린다.
async function saveSettings(patch, errorEl) {
  errorEl.textContent = '';
  try {
    const res = await fetch('/api/settings', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(patch),
    });
    const data = await res.json();
    if (!res.ok) {
      errorEl.textContent = data.error || '설정 저장 실패';
      return null;
    }
    applySettings(data);
    return data;
  } catch (e) {
    errorEl.textContent = '서버 통신 실패';
    console.error(e);
    return null;
  }
}

// 저장 전에도 입력한 주소가 어디인지 바로 보이게 한다.
$('setBaseUrl').addEventListener('input', renderEngineLocation);

$('saveEngineBtn').addEventListener('click', async () => {
  // 이름은 여기서 보내지 않는다. 주인이 둘이면 한쪽이 다른 쪽을 덮는다 —
  // 이름 칸은 '시스템 정보' 카드에 있고 거기 버튼이 책임진다.
  const patch = {
    lm_studio_base_url: $('setBaseUrl').value,
    lm_studio_model: $('setModel').value,
    lm_studio_api_key: $('setApiKey').value, // 빈 문자열이면 서버가 기존 키를 유지한다
  };
  const saved = await saveSettings(patch, $('engineError'));
  if (saved) {
    setNote($('pingResult'), '저장했습니다. 다음 명령부터 새 엔진 설정이 적용됩니다 (재시작 불필요).', false);
    refreshSystem();
  }
});

if ($('setSttEngine')) {
  $('setSttEngine').addEventListener('change', renderVoiceBadges);
  $('setTtsEngine').addEventListener('change', renderVoiceBadges);

  $('saveVoiceBtn').addEventListener('click', async () => {
    const saved = await saveSettings({
      stt_engine: $('setSttEngine').value,
      stt_model: $('setSttModel').value,
      tts_engine: $('setTtsEngine').value,
      tts_model: $('setTtsModel').value,
      tts_voice: $('setTtsVoice').value,
    }, $('voiceError'));
    if (saved) setNote($('voiceNote'), '저장했습니다. 다음 명령부터 적용됩니다 (재시작 불필요).', false);
  });

  // 저장하기 전에 들어본다. 고르다가 설정을 망가뜨린 채로 두지 않게 한다.
  $('ttsTestBtn').addEventListener('click', async () => {
    const chip = $('voiceNote');
    chip.classList.remove('error');
    chip.textContent = '목소리 만드는 중…';
    try {
      const res = await fetch('/api/settings/tts-test', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          engine: $('setTtsEngine').value,
          voice: $('setTtsVoice').value,
          model: $('setTtsModel').value,
        }),
      });
      const d = await res.json();
      if (!res.ok || !d.success) {
        setNote(chip, d.error || '목소리를 만들지 못했습니다.', true);
        return;
      }
      new Audio('data:audio/wav;base64,' + d.audio_base64).play();
      setNote(chip, `${d.voice} · ${d.ms}ms`, false);
    } catch (e) {
      setNote(chip, '서버 통신 실패', true);
      console.error(e);
    }
  });
}

if ($('saveMailBtn')) {
  $('saveMailBtn').addEventListener('click', async () => {
    const saved = await saveSettings({
      mail_enabled: $('setMailEnabled').value === 'on',
      mail_user: $('setMailUser').value,
      mail_host: $('setMailHost').value,
      // 빈 문자열이면 서버가 기존 비밀번호를 유지한다.
      mail_app_password: $('setMailPassword').value,
    }, $('mailError'));
    if (saved) {
      setNote($('mailNote'),
        saved.mail_enabled
          ? '저장했습니다. 1분 안에 첫 확인이 돌아갑니다 (재시작 불필요).'
          : '저장했습니다. 지켜보기는 꺼져 있습니다.',
        false);
    }
  });

  // 저장만 해서는 비밀번호가 맞는지 알 수 없다. 1분 주기 감시가 조용히 실패하면
  // 사용자는 "기능이 없는 것"으로 받아들이므로, 그 자리에서 한 번 로그인해 본다.
  $('mailTestBtn').addEventListener('click', async () => {
    const chip = $('mailNote');
    chip.classList.remove('error');
    chip.textContent = '메일 서버에 접속 중…';
    try {
      const res = await fetch('/api/mail/test', { method: 'POST' });
      const d = await res.json();
      if (!res.ok || !d.success) {
        setNote(chip, d.error || '메일 서버에 접속하지 못했습니다.', true);
        return;
      }
      setNote(chip, `연결됨 · 안 읽은 메일 ${d.unseen}통 · ${d.ms}ms`, false);
    } catch (e) {
      setNote(chip, '서버 통신 실패', true);
      console.error(e);
    }
  });
}

// 이름 칸은 이 카드에 있는데, 전에는 **저 위 'AI 엔진' 카드의 버튼**만
// 이름을 보냈다. 그래서 이름을 고치고 바로 아래 버튼을 눌러도 조용히 버려졌다.
// 칸과 저장 버튼은 같은 카드에 있어야 한다.
$('saveTimezoneBtn').addEventListener('click', async () => {
  const saved = await saveSettings({
    timezone: $('setTimezone').value,
    agent_name: $('setAgentName').value,
  }, $('timezoneError'));
  if (saved) {
    setNote($('wakeTestNote'), `저장했습니다 — 이제 “${saved.agent_name}” 라고 부르세요.`, false);
  }
});

$('savePersonaBtn').addEventListener('click', async () => {
  const saved = await saveSettings({ system_prompt_persona: $('setPersona').value }, $('personaError'));
  if (saved) setNote($('personaNote'), '저장했습니다. 다음 명령부터 적용됩니다.', false);
});

// 핑 테스트: 서버가 실제로 LM Studio에 HTTP 요청을 보내고 잰 왕복 시간을 그대로 보여준다.
$('pingBtn').addEventListener('click', async () => {
  const chip = $('pingResult');
  chip.classList.remove('error');
  chip.textContent = '핑 테스트 중…';
  try {
    const r = await fetch('/api/settings/ping', { method: 'POST' }).then((res) => res.json());
    if (r.ok) {
      chip.textContent = `정상 · ${r.latency_ms}ms (HTTP ${r.status}) · ${r.base_url}`;
      chip.classList.remove('error');
    } else {
      chip.textContent = `실패 · ${r.latency_ms}ms · ${r.error || '알 수 없는 오류'}`;
      chip.classList.add('error');
    }
  } catch (e) {
    chip.textContent = '핑 요청 실패 (서버 통신 오류)';
    chip.classList.add('error');
  }
});

// 새로고침 직후 대시보드만 보고 있어도 사이드바 메타가 맞도록 한 번은 미리 읽어둔다.
if (!settingsLoaded) loadSettings();

// ===================== 자동화 엔진 (Node-RED 임베드) =====================
// Node-RED 에디터는 무거워서 페이지를 처음 열 때 한 번만 iframe을 띄운다.
// Node-RED는 127.0.0.1:1880에만 떠 있고, HOS가 /nodered/ 로 중계한다
// (HOS는 HTTPS, Node-RED는 HTTP라 그냥 넣으면 브라우저가 mixed content로 막는다).
let noderedLoaded = false;

// 에이전트가 만든 자동화 목록 (기획서 §5.6 4단계).
async function loadAutomations() {
  const box = $('automationList');
  if (!box) return;
  box.textContent = '불러오는 중…';
  let d;
  try {
    const r = await fetch('/api/automations', { cache: 'no-store' });
    d = await r.json();
  } catch (e) {
    box.textContent = '자동화 목록을 불러오지 못했습니다.';
    return;
  }
  if (d.error) {
    box.textContent = `자동화 목록을 불러오지 못했습니다: ${d.error}`;
    return;
  }
  const list = d.automations || [];
  if (!list.length) {
    box.innerHTML =
      '<div class="automation-empty">아직 만든 자동화가 없습니다. ' +
      '대시보드에서 <b>"매일 밤 11시에 안방 불 꺼줘"</b>처럼 말해보세요.</div>';
    return;
  }
  box.innerHTML = '';
  for (const a of list) {
    const row = document.createElement('div');
    row.className = 'automation-row';

    const label = document.createElement('div');
    label.className = 'automation-row-name';
    // HOS가 붙인 접두사는 사용자에게 보여줄 이름이 아니다.
    label.textContent = String(a.label || '').replace(/^HOS:\s*/, '');

    const state = document.createElement('div');
    state.className = 'automation-row-state';
    state.textContent = a.disabled ? '중지됨' : '동작 중';
    if (a.disabled) state.classList.add('off');

    const del = document.createElement('button');
    del.type = 'button';
    del.className = 'btn-ghost danger';
    del.textContent = '삭제';
    del.addEventListener('click', async () => {
      del.disabled = true;
      try {
        const r = await fetch(`/api/automations/${encodeURIComponent(a.id)}`, { method: 'DELETE' });
        const res = await r.json();
        if (!res.success) {
          alert(`삭제하지 못했습니다: ${res.error || '알 수 없는 오류'}`);
          del.disabled = false;
          return;
        }
      } catch (e) {
        alert('삭제 요청을 보내지 못했습니다.');
        del.disabled = false;
        return;
      }
      loadAutomations();
    });

    row.append(label, state, del);
    box.appendChild(row);
  }
}

async function openAutomation() {
  loadAutomations();

  const chip = $('noderedChip');
  const down = $('noderedDown');
  const frame = $('noderedFrame');

  chip.textContent = '확인 중…';
  chip.className = 'conn-chip';

  let reachable = false;
  try {
    const r = await fetch('/nodered/settings', { cache: 'no-store' });
    reachable = r.ok;
  } catch (e) {
    reachable = false;
  }

  if (!reachable) {
    chip.textContent = '연결 실패';
    chip.className = 'conn-chip bad';
    down.hidden = false;
    frame.style.visibility = 'hidden';
    return;
  }

  chip.textContent = '연결됨';
  chip.className = 'conn-chip ok';
  down.hidden = true;
  frame.style.visibility = 'visible';

  if (!noderedLoaded) {
    frame.src = '/nodered/';
    noderedLoaded = true;
  }
}

// ===================== MCP 센터 =====================
// 읽기 전용이다. 서버 추가/삭제는 인증이 붙은 뒤에 연다.
async function loadMcp() {
  const chip = $('mcpChip');
  const list = $('mcpList');
  chip.textContent = '확인 중…';
  chip.className = 'conn-chip';
  list.innerHTML = '';

  let data;
  try {
    const r = await fetch('/api/mcp', { cache: 'no-store' });
    data = await r.json();
  } catch (e) {
    chip.textContent = '조회 실패';
    chip.className = 'conn-chip bad';
    return;
  }

  const isMaster = !!(authState && authState.is_master);
  $('mcpAdminSection').hidden = !isMaster;
  $('mcpReadonlyNote').hidden = isMaster;
  if (isMaster) $('mcpConfigPath').textContent = data.config_path || 'mcp_servers.json';

  if (!data.servers || data.servers.length === 0) {
    chip.textContent = '서버 없음';
    chip.className = 'conn-chip';
    list.innerHTML = '<div class="empty-hint">등록된 MCP 서버가 없습니다. 설정 파일에 서버를 추가하면 여기에 표시됩니다.</div>';
    return;
  }

  chip.textContent = data.connected_count + '개 연결 · 도구 ' + data.tool_count + '개';
  chip.className = data.connected_count > 0 ? 'conn-chip ok' : 'conn-chip bad';

  for (const srv of data.servers) {
    // 서버 하나에 한 줄. 도구 이름 열네 개를 늘 펼쳐 두면 서버가 몇 개인지가 안 보인다.
    const card = document.createElement('div');
    card.className = 'list-row';

    const stateLabel = { connected: '연결됨', disabled: '사용 안 함', failed: '연결 실패' }[srv.state] || srv.state;
    const stateClass = { connected: 'ok', disabled: '', failed: 'bad' }[srv.state] || '';

    const names = srv.tool_names || [];
    const tools = names.map((t) => '<span class="mcp-tool">' + escapeHtml(t) + '</span>').join('');

    card.innerHTML =
      '<div class="list-main">' +
        '<div class="list-title">' +
          '<span class="name">' + escapeHtml(srv.name) + '</span>' +
          '<span class="conn-chip ' + stateClass + '">' + stateLabel + '</span>' +
          (names.length
            ? '<button type="button" class="tag" data-tools>도구 ' + names.length + '개</button>'
            : '<span class="tag">도구 없음</span>') +
        '</div>' +
        '<div class="list-sub" title="' + escapeHtml(srv.command) + '">' + escapeHtml(srv.command) + '</div>' +
        (srv.error ? '<div class="mcp-error">' + escapeHtml(srv.error) + '</div>' : '') +
        (tools ? '<div class="mcp-tools" hidden>' + tools + '</div>' : '') +
      '</div>';

    // 도구 이름은 눌렀을 때만 펼친다.
    const toggle = card.querySelector('[data-tools]');
    const toolBox = card.querySelector('.mcp-tools');
    if (toggle && toolBox) {
      toggle.addEventListener('click', () => { toolBox.hidden = !toolBox.hidden; });
    }

    if (isMaster) {
      const actions = document.createElement('div');
      actions.className = 'list-actions';

      const re = document.createElement('button');
      re.className = 'icon-btn';
      re.textContent = '다시 연결';
      re.addEventListener('click', async () => {
        re.textContent = '연결 중…';
        const r = await fetch('/api/mcp/servers/' + encodeURIComponent(srv.id) + '/reconnect', { method: 'POST' });
        const d = await r.json();
        if (!d.success) $('mcpError').textContent = d.error || '재연결 실패';
        loadMcp();
      });

      const del = document.createElement('button');
      del.className = 'icon-btn';
      del.textContent = '삭제';
      del.addEventListener('click', async () => {
        if (!confirm(srv.name + ' 서버를 제거할까요? 이 서버의 도구는 에이전트에서 사라집니다.')) return;
        const r = await fetch('/api/mcp/servers/' + encodeURIComponent(srv.id), { method: 'DELETE' });
        const d = await r.json();
        if (!d.success) $('mcpError').textContent = d.error || '삭제 실패';
        loadMcp();
      });

      actions.appendChild(re);
      actions.appendChild(del);
      card.appendChild(actions);
    }
    list.appendChild(card);
  }
}

// ===================== 인증 / 신원 =====================
// 권한 모델: 핫스팟(집 안)은 로그인 없이 조회·제어 가능, 외부는 로그인 필요,
// 설정 변경류는 어디서든 마스터 계정 필요.
let authState = null;

async function refreshAuth() {
  try {
    const r = await fetch('/api/auth/status', { cache: 'no-store' });
    authState = await r.json();
  } catch (e) {
    authState = null;
    return;
  }

  const overlay = $('authOverlay');
  const setupPane = $('setupPane');
  const loginPane = $('loginPane');

  if (authState.needs_setup) {
    // 계정이 하나도 없다 -> 마스터 계정부터 만든다.
    overlay.hidden = false;
    setupPane.hidden = false;
    loginPane.hidden = true;
    return;
  }

  if (!authState.may_operate) {
    // 외부에서 비로그인 -> 로그인 없이는 아무것도 못 한다.
    overlay.hidden = false;
    setupPane.hidden = true;
    loginPane.hidden = false;
    $('loginDesc').textContent = '집 밖에서 접속했습니다. 계속하려면 로그인하세요.';
    $('loginSkip').hidden = true;
  } else {
    overlay.hidden = true;
  }

  // 사이드바 신원 표시
  $('identityLabel').textContent = authState.label + (authState.is_master ? ' · 마스터' : '');
  const action = $('identityAction');
  if (authState.kind === 'user') {
    action.textContent = '로그아웃';
    action.onclick = async () => {
      await fetch('/api/auth/logout', { method: 'POST' });
      location.reload();
    };
  } else {
    action.textContent = '로그인';
    action.onclick = () => {
      $('authOverlay').hidden = false;
      $('setupPane').hidden = true;
      $('loginPane').hidden = false;
      $('loginDesc').textContent = '설정을 변경하려면 마스터 계정으로 로그인하세요.';
      $('loginSkip').hidden = !authState.may_operate;
    };
  }

  // 마스터가 아니면 관리 기능을 숨긴다. 눌러도 서버가 막지만, 안 되는 버튼을 보여줄 이유가 없다.
  document.querySelectorAll('.nav-item[data-page="users"], .nav-item[data-page="automation"]').forEach((el) => {
    el.style.display = authState.is_master ? '' : 'none';
  });
  const manage = $('deviceManageSection');
  if (manage) manage.style.display = authState.is_master ? '' : 'none';
}

$('loginSkip').addEventListener('click', () => { $('authOverlay').hidden = true; });

$('loginBtn').addEventListener('click', async () => {
  const err = $('loginError');
  err.textContent = '';
  const body = { username: $('loginUser').value.trim(), password: $('loginPw').value };
  try {
    const r = await fetch('/api/auth/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
    const d = await r.json();
    if (!r.ok || !d.success) { err.textContent = d.error || '로그인에 실패했습니다.'; return; }
    location.reload();
  } catch (e) {
    err.textContent = '서버에 연결할 수 없습니다.';
  }
});

$('setupBtn').addEventListener('click', async () => {
  const err = $('setupError');
  err.textContent = '';
  const body = {
    username: $('setupUser').value.trim(),
    display_name: $('setupName').value.trim(),
    password: $('setupPw').value,
  };
  try {
    const r = await fetch('/api/auth/setup', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
    const d = await r.json();
    if (!r.ok || !d.success) { err.textContent = d.error || '계정을 만들지 못했습니다.'; return; }
    // 만든 계정으로 바로 로그인시킨다.
    await fetch('/api/auth/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username: body.username, password: body.password }),
    });
    location.reload();
  } catch (e) {
    err.textContent = '서버에 연결할 수 없습니다.';
  }
});

// ===================== 사용자 & 보안 =====================
async function loadUsers() {
  const chip = $('usersChip');
  const list = $('userList');
  chip.textContent = '불러오는 중…';
  chip.className = 'conn-chip';
  list.innerHTML = '';

  // 방 목록으로 ACL 선택지를 만든다.
  try {
    const dr = await fetch('/api/devices', { cache: 'no-store' });
    const devices = await dr.json();
    const picker = $('newUserRoomPicker');
    picker.innerHTML = '';
    (devices.rooms || []).forEach((room) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'picker-card';
      b.dataset.value = room.id;
      b.innerHTML = '<span>' + escapeHtml(room.name) + '</span>';
      b.addEventListener('click', () => b.classList.toggle('active'));
      picker.appendChild(b);
    });
  } catch (e) { /* 방 목록 실패는 치명적이지 않다 */ }

  let data;
  try {
    const r = await fetch('/api/users', { cache: 'no-store' });
    if (r.status === 401) {
      chip.textContent = '마스터 로그인 필요';
      chip.className = 'conn-chip bad';
      return;
    }
    data = await r.json();
  } catch (e) {
    chip.textContent = '조회 실패';
    chip.className = 'conn-chip bad';
    return;
  }

  chip.textContent = (data.users || []).length + '개 계정';
  chip.className = 'conn-chip ok';

  for (const u of data.users || []) {
    const card = document.createElement('div');
    card.className = 'user-card';
    const isMaster = u.role === 'master';
    const rooms = isMaster
      ? '모든 방'
      : (u.allowed_rooms && u.allowed_rooms.length
          ? (u.allowed_rooms.includes('*') ? '모든 방' : u.allowed_rooms.join(', '))
          : '허용된 방 없음');
    card.innerHTML =
      '<div class="user-card-head">' +
        '<div>' +
          '<div class="user-card-name">' + escapeHtml(u.display_name) + '</div>' +
          '<div class="user-card-id">' + escapeHtml(u.username) + '</div>' +
        '</div>' +
        '<span class="role-badge ' + (isMaster ? 'master' : 'member') + '">' +
          (isMaster ? '마스터' : '일반') + '</span>' +
      '</div>' +
      '<div class="user-card-rooms">제어 가능: ' + escapeHtml(rooms) + '</div>';

    const del = document.createElement('button');
    del.className = 'icon-btn';
    del.textContent = '삭제';
    del.addEventListener('click', async () => {
      if (!confirm(u.display_name + ' 계정을 삭제할까요?')) return;
      const r = await fetch('/api/users/' + encodeURIComponent(u.username), { method: 'DELETE' });
      const d = await r.json();
      if (!d.success) { $('userError').textContent = d.error || '삭제 실패'; return; }
      loadUsers();
    });
    card.appendChild(del);
    list.appendChild(card);
  }
}

initPickerGroup($('newUserRolePicker'));

$('addUserBtn').addEventListener('click', async () => {
  const err = $('userError');
  const note = $('userNote');
  err.textContent = '';
  note.textContent = '';

  const role = getPickerValue($('newUserRolePicker')) || 'member';
  const rooms = Array.from(document.querySelectorAll('#newUserRoomPicker .picker-card.active')).map((b) => b.dataset.value);

  const body = {
    username: $('newUserId').value.trim(),
    display_name: $('newUserName').value.trim(),
    password: $('newUserPw').value,
    role: role,
    allowed_rooms: role === 'master' ? ['*'] : rooms,
  };

  const r = await fetch('/api/users', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  const d = await r.json();
  if (!r.ok || !d.success) { err.textContent = d.error || '계정을 만들지 못했습니다.'; return; }
  $('newUserId').value = '';
  $('newUserName').value = '';
  $('newUserPw').value = '';
  note.textContent = '추가했습니다';
  loadUsers();
});

// 시작할 때 신원부터 확인한다.
refreshAuth();

// 집 안 컴퓨터 추가. ssh 조립은 서버가 한다(안전 옵션을 빠뜨리지 않기 위해).
const addPcBtn = $('addPcBtn');
if (addPcBtn) {
  addPcBtn.addEventListener('click', async () => {
    const err = $('pcError');
    const note = $('pcNote');
    err.textContent = '';

    const body = {
      id: $('newPcId').value.trim(),
      name: $('newPcName').value.trim(),
      host: $('newPcHost').value.trim(),
      allowed_path: $('newPcPath').value.trim(),
    };
    if (!body.id || !body.host || !body.allowed_path) {
      err.textContent = 'id, 접속 주소, 열어줄 경로를 모두 입력해주세요.';
      return;
    }

    addPcBtn.disabled = true;
    note.textContent = '연결 중… (SSH로 붙고 원격에서 서버를 받느라 시간이 걸릴 수 있습니다)';
    try {
      const r = await fetch('/api/mcp/computers', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      });
      const d = await r.json();
      note.textContent = '';
      if (!r.ok || !d.success) {
        // 가장 흔한 실패는 SSH 키 미설정이다. 원인을 짚어준다.
        err.textContent =
          (d.error || '컴퓨터를 추가하지 못했습니다.') +
          ' — 젯슨에서 `ssh ' + body.host + ' echo ok`가 비밀번호 없이 되는지 확인해보세요.';
        loadMcp();
        return;
      }
      $('newPcId').value = '';
      $('newPcName').value = '';
      $('newPcHost').value = '';
      $('newPcPath').value = '';
      note.textContent = '추가했습니다';
      loadMcp();
    } catch (e) {
      note.textContent = '';
      err.textContent = '서버에 연결할 수 없습니다.';
    } finally {
      addPcBtn.disabled = false;
    }
  });
}

$('addMcpBtn').addEventListener('click', async () => {
  const err = $('mcpError');
  const note = $('mcpNote');
  err.textContent = '';
  note.textContent = '연결 중… (처음 받는 서버면 시간이 걸릴 수 있습니다)';

  const argsRaw = $('newMcpArgs').value.trim();
  const body = {
    id: $('newMcpId').value.trim(),
    name: $('newMcpName').value.trim(),
    command: $('newMcpCommand').value.trim(),
    args: argsRaw ? argsRaw.split(/\s+/) : [],
    enabled: true,
  };

  try {
    const r = await fetch('/api/mcp/servers', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
    const d = await r.json();
    note.textContent = '';
    if (!r.ok || !d.success) { err.textContent = d.error || '서버를 추가하지 못했습니다.'; loadMcp(); return; }
    $('newMcpId').value = '';
    $('newMcpName').value = '';
    $('newMcpCommand').value = '';
    $('newMcpArgs').value = '';
    note.textContent = '추가했습니다';
    loadMcp();
  } catch (e) {
    note.textContent = '';
    err.textContent = '서버에 연결할 수 없습니다.';
  }
});

// ===================== 인덕션 제어 =====================
async function toggleBurner(burner, on) {
  const r = await fetch('/api/induction/control', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ burner: burner, action: on ? 'on' : 'off' }),
  });
  const d = await r.json();
  // 안전 정책으로 거부될 수 있다. 조용히 실패시키지 않고 이유를 보여준다.
  if (d && d.success === false) setStatus(d.error || '인덕션 제어에 실패했습니다.');
  refreshDeviceState();
}


// 설정 화면의 인덕션 안전 토글
async function saveInductionPolicy(allow) {
  const err = $('safetyError');
  err.textContent = '';
  const r = await fetch('/api/settings', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ induction_allow_remote_on: !!allow }),
  });
  const d = await r.json();
  if (!r.ok || d.success === false) {
    err.textContent = d.error || '저장하지 못했습니다. 마스터 계정으로 로그인했는지 확인하세요.';
    return;
  }
  refreshDeviceState();
}

// ===================== 건조기 제어 =====================
async function toggleDryer(on) {
  const r = await fetch('/api/dryer/control', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ action: on ? 'on' : 'off' }),
  });
  const d = await r.json();
  if (d && d.success === false) setStatus(d.error || '건조기 제어에 실패했습니다.');
  refreshDeviceState();
}

// ===================== 능동 제안 =====================
// 에이전트가 먼저 말을 거는 자리. 수락해야만 실행된다(기획서 §6.1 "제안").
let lastSuggestionId = null;

async function pollSuggestion() {
  let data;
  try {
    const r = await fetch('/api/suggestion', { cache: 'no-store' });
    if (!r.ok) return;
    data = await r.json();
  } catch (e) {
    return;
  }
  const card = $('suggestionCard');
  const s = data.suggestion;

  if (!s) { card.hidden = true; lastSuggestionId = null; return; }
  if (s.id === lastSuggestionId && !card.hidden) return;   // 이미 보여주는 중

  lastSuggestionId = s.id;
  $('suggestionText').textContent = s.text;
  $('suggestionReason').textContent = '근거: ' + s.reason;

  // 수락하면 무엇이 실행되는지 미리 보여준다. 모르고 누르는 일이 없게.
  const list = $('suggestionActions');
  list.innerHTML = (s.actions || []).map((a) =>
    `<div class="suggestion-action"><code>${escapeHtml(a.tool)}</code> ${escapeHtml(JSON.stringify(a.args))}</div>`
  ).join('');

  // 알림(kind=notify)은 기기를 건드리지 않으므로 수락할 것이 없다.
  // 닫기는 ✕ 아이콘이라 글자를 넣지 않는다. 수락 버튼만 감춘다.
  const notify = s.kind === 'notify';
  if ($('suggestionAccept')) $('suggestionAccept').hidden = notify;

  card.hidden = false;
}

async function respondToSuggestion(accept) {
  const path = accept ? '/api/suggestion/accept' : '/api/suggestion/dismiss';
  try {
    const r = await fetch(path, { method: 'POST' });
    const d = await r.json();
    if (accept && d.success) setStatus('제안을 실행했습니다.');
  } catch (e) {
    setStatus('제안 처리에 실패했습니다.', true);
  }
  $('suggestionCard').hidden = true;
  lastSuggestionId = null;
  refreshDeviceState();
}

$('suggestionAccept').addEventListener('click', () => respondToSuggestion(true));
$('suggestionNo').addEventListener('click', () => respondToSuggestion(false));
$('suggestionDismiss').addEventListener('click', () => respondToSuggestion(false));

setInterval(pollSuggestion, 10000);
pollSuggestion();

// ===================== 호출어 시험 =====================
// 어떤 이름이 잘 들리는지는 발음해 봐야 안다. "호스"처럼 짧고 ㅎ 으로 시작하는
// 말은 받아쓰기가 "호수"·"오스"로 적는 일이 잦은데, 그러면 불러도 아무 일이
// 없을 뿐 **왜 안 되는지가 화면에 안 나온다.** 들린 글을 그대로 보여 준다.
if ($('wakeTestBtn')) {
  $('wakeTestBtn').addEventListener('click', async () => {
    const note = $('wakeTestNote');
    const name = ($('setAgentName').value || '').trim();
    note.classList.remove('error');
    if (!name) { setNote(note, '먼저 이름을 적어 주세요.', true); return; }

    const SR = window.SpeechRecognition || window.webkitSpeechRecognition;
    if (!SR) {
      setNote(note, '이 브라우저에서는 받아쓰기를 쓸 수 없습니다. 크롬에서 해보세요.', true);
      return;
    }
    // '항상 듣기'가 켜져 있으면 받아쓰기가 **이미 하나 돌고 있다.**
    // 그 위에 또 띄우면 브라우저가 둘 중 하나를 network 오류로 떨어뜨린다.
    // 눌러 말하기와 같은 규칙이다 — 마이크를 놓을 때까지 기다렸다가 시작한다.
    const wasListening = wake.on;
    if (wasListening) await wake.pause();
    note.textContent = `“${name}” 라고 말해 보세요…`;

    let heard = '';
    try {
      heard = await new Promise((resolve, reject) => {
        const rec = new SR();
        rec.lang = 'ko-KR';
        rec.continuous = false;
        rec.interimResults = true;
        let last = '';
        const stop = setTimeout(() => { try { rec.stop(); } catch (e) {} }, 6000);
        rec.onresult = (ev) => {
          for (let i = ev.resultIndex; i < ev.results.length; i++) {
            const t = (ev.results[i][0] && ev.results[i][0].transcript || '').trim();
            if (!t) continue;
            last = t;
            if (ev.results[i].isFinal) { clearTimeout(stop); try { rec.stop(); } catch (e) {} resolve(t); return; }
            note.textContent = `“${t}”`;
          }
        };
        rec.onerror = (e) => { clearTimeout(stop); reject(new Error(e.error)); };
        rec.onend = () => { clearTimeout(stop); resolve(last); };
        rec.start();
      });
    } catch (e) {
      // 오류 코드를 그대로 보여주면(network, not-allowed...) 무엇을 해야 할지
      // 알 수 없다. 할 수 있는 일을 적어 준다.
      const why = {
        'network': '받아쓰기 서버에 닿지 못했습니다 — 이 기기의 인터넷을 확인하세요.',
        'not-allowed': '마이크 권한이 없습니다 — 주소창의 자물쇠에서 허용해 주세요.',
        'service-not-allowed': '이 브라우저에서 받아쓰기를 쓸 수 없습니다.',
        'no-speech': '아무 말도 못 들었습니다. 다시 해보세요.',
        'audio-capture': '마이크를 열지 못했습니다 — 위에서 마이크를 골라 보세요.',
      }[e.message] || ('받아쓰기 오류: ' + e.message);
      setNote(note, why, true);
      return;
    } finally {
      if (wasListening) wake.resume();
    }
    if (!heard) { setNote(note, '아무 말도 못 들었습니다. 다시 해보세요.', true); return; }

    // 맞는지는 서버가 판정한다 — 실제 호출과 **같은 규칙**이어야 의미가 있다.
    try {
      const r = await fetch('/api/settings/wake-test', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text: heard, name }),
      });
      const d = await r.json();
      if (!r.ok || !d.success) { setNote(note, d.error || '시험 실패', true); return; }
      setNote(note,
        d.matched
          ? `들린 말: “${d.heard}” → 호출어 맞음 ✓`
          : `들린 말: “${d.heard}” → “${name}” 로 안 들렸습니다. 다른 이름을 생각해 보세요.`,
        !d.matched);
    } catch (e) {
      setNote(note, '서버 통신 실패', true);
    }
  });
}

// ===================== 마이크 고르기 =====================
// 크롬은 사이트마다 입력 장치를 따로 기억한다. 가상 오디오 장치가 잡혀 있으면
// 녹음이 통째로 무음이 되는데(실제로 겪었다), 화면에는 아무 표시도 없다.
// 그래서 고르는 자리와 **들어오는지 확인하는 버튼**을 함께 둔다.

async function loadMicDevices() {
  const sel = $('setMicDevice');
  if (!sel) return;
  let devs = [];
  try {
    devs = (await navigator.mediaDevices.enumerateDevices()).filter((d) => d.kind === 'audioinput');
  } catch (e) { /* 권한 전이면 목록이 비어 있다 */ }
  const saved = window.hosMicId();
  sel.innerHTML = '';
  sel.add(new Option('브라우저가 고른 기본 마이크', ''));
  for (const d of devs) {
    // 권한을 주기 전에는 이름이 비어 있다. 그때는 번호라도 보여 준다.
    sel.add(new Option(d.label || ('입력 ' + (sel.options.length)), d.deviceId));
  }
  sel.value = [...sel.options].some((o) => o.value === saved) ? saved : '';
}

if ($('setMicDevice')) {
  $('setMicDevice').addEventListener('change', (e) => {
    window.setHosMicId(e.target.value);
    setNote($('micTestNote'), '저장했습니다. 시험해 보세요.', false);
  });

  // 고른 마이크로 2초만 들어 보고, 실제로 소리가 들어오는지 숫자로 보여 준다.
  // "되는 것 같다"가 아니라 "들어온다/안 들어온다"를 말해야 한다.
  $('micTestBtn').addEventListener('click', async () => {
    const note = $('micTestNote');
    note.classList.remove('error');
    note.textContent = '2초간 들어봅니다 — 말해 보세요…';
    let stream, ctx;
    try {
      stream = await window.hosGetUserMedia({
        echoCancellation: true, noiseSuppression: true, autoGainControl: false,
      });
      ctx = new (window.AudioContext || window.webkitAudioContext)();
      const an = ctx.createAnalyser();
      an.fftSize = 2048;
      ctx.createMediaStreamSource(stream).connect(an);
      const buf = new Float32Array(an.fftSize);
      let peak = 0, sum = 0, n = 0;
      for (let i = 0; i < 40; i++) {
        await new Promise((r) => setTimeout(r, 50));
        an.getFloatTimeDomainData(buf);
        for (const v of buf) { peak = Math.max(peak, Math.abs(v)); sum += v * v; n++; }
      }
      const rms = Math.sqrt(sum / n);
      const name = stream.getAudioTracks()[0] ? stream.getAudioTracks()[0].label : '알 수 없음';
      if (rms < 0.0008) {
        setNote(note, `${name} — 소리가 전혀 들어오지 않습니다. 다른 장치를 골라 보세요.`, true);
      } else if (rms < 0.01) {
        setNote(note, `${name} — 들어오긴 하는데 작습니다 (rms ${rms.toFixed(4)}). 더 가까이서 말해 보세요.`, false);
      } else {
        setNote(note, `${name} — 잘 들립니다 (rms ${rms.toFixed(4)} · 최대 ${peak.toFixed(3)})`, false);
      }
      // 이름이 비어 있다가 권한을 받은 뒤에 채워지는 경우가 있다.
      await loadMicDevices();
    } catch (e) {
      setNote(note, '마이크를 열지 못했습니다: ' + e.name, true);
    } finally {
      if (stream) stream.getTracks().forEach((t) => t.stop());
      if (ctx) ctx.close();
    }
  });

  loadMicDevices();
  // 장치를 꽂거나 뽑으면 목록을 다시 그린다.
  if (navigator.mediaDevices && navigator.mediaDevices.addEventListener) {
    navigator.mediaDevices.addEventListener('devicechange', loadMicDevices);
  }
}

// ===================== 팝업 =====================
// 추가 양식은 평소에 접혀 있다가 누를 때만 열린다. 목록을 밀어내지 않기 위해서다.
function openModal(id) {
  const m = document.getElementById(id);
  if (!m) return;
  m.hidden = false;
  // 첫 칸에 바로 쓸 수 있게 한다. 팝업을 열고 또 눌러야 하면 팝업이 걸림돌이 된다.
  const first = m.querySelector('input');
  if (first) setTimeout(() => first.focus(), 0);
}

function closeModal(id) {
  const m = document.getElementById(id);
  if (m) m.hidden = true;
}

document.addEventListener('click', (e) => {
  const opener = e.target.closest('[data-open-modal]');
  if (opener) { openModal(opener.dataset.openModal); return; }
  if (e.target.closest('[data-close-modal]')) {
    const back = e.target.closest('.modal-backdrop');
    if (back) back.hidden = true;
    return;
  }
  // 바깥을 누르면 닫는다. 안쪽(.modal)을 누른 것은 지나간다.
  if (e.target.classList && e.target.classList.contains('modal-backdrop')) {
    e.target.hidden = true;
  }
});

document.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape') return;
  document.querySelectorAll('.modal-backdrop:not([hidden])').forEach((m) => { m.hidden = true; });
});

// ===================== 일정 =====================
// 캘린더 id 가 있으면 구글 달력을 띄우고, 목록에는 **달력에 없는 것만** 남긴다.
// 둘 다 전부 보여주면 같은 일정이 두 번 나와서 어느 쪽이 진짜인지 헷갈린다.
let calendarEmbedId = '';
/// 이 화면에서 달력 대신 목록을 보기로 했는가. 브라우저마다 따로 기억한다 —
/// 전시장 키오스크는 목록, 내 노트북은 달력으로 둘 수 있어야 한다.
function calListOnly() {
  try { return localStorage.getItem('hosCalList') === '1'; } catch (e) { return false; }
}
function setCalListOnly(v) {
  try { localStorage.setItem('hosCalList', v ? '1' : '0'); } catch (e) { /* 저장 못 해도 동작은 한다 */ }
}
document.addEventListener('click', (e) => {
  if (!e.target.closest('#calToggle')) return;
  setCalListOnly(!calListOnly());
  loadSettings();
});

function renderCalendar(id) {
  const box = $('calendarEmbed');
  if (!box) return;
  const changed = id !== calendarEmbedId;
  calendarEmbedId = id;
  // 비공개 캘린더는 그 계정으로 로그인된 브라우저에서만 보인다. 로그인되지 않은
  // 화면(전시장 키오스크 같은)에서는 흰 칸만 남는데, 건너편 iframe 안에서
  // 무슨 일이 났는지는 이쪽에서 읽을 수 없다(다른 출처라 막혀 있다).
  // 그래서 자동으로 알아채는 대신 **사람이 끌 수 있는 길**을 둔다.
  //
  // 2026-11-04: 전시용으로 공개 캘린더(HOS_Demo)를 따로 파서 쓰기로 했다.
  // 공개면 로그인 없이 그대로 보이므로 키오스크에서도 달력이 뜬다 — 실측 확인.
  // 이 토글은 비공개 캘린더로 되돌릴 때를 위해 남겨 둔다.
  if (calListOnly()) calendarEmbedId = '';
  if (!calendarEmbedId) {
    box.hidden = true;
    box.innerHTML = '';
    if ($('calNote')) $('calNote').hidden = !id;
    if ($('calToggle')) $('calToggle').textContent = '달력으로 보기';
    loadEvents();
    return;
  }
  if ($('calNote')) $('calNote').hidden = false;
  if ($('calToggle')) $('calToggle').textContent = '목록으로 보기';
  box.hidden = false;
  // 이미 같은 달력이 떠 있으면 다시 만들지 않는다 — 설정을 저장할 때마다
  // 달력이 깜빡이고 보던 주가 이번 주로 되돌아간다.
  if (changed || !box.firstChild) {
    // 설정에서 온 id 는 주소에서 떼어 온 것이라 **이미 인코딩돼 있다**.
    // 그대로 또 인코딩하면 %40 이 %2540 이 되고 구글이 400 으로 돌려보낸다.
    // 손으로 적어 넣은 id 도 받을 수 있게, 한 번 풀고 한 번만 감싼다.
    let raw = id;
    try { raw = decodeURIComponent(id); } catch (e) { /* 이상한 값이면 그대로 쓴다 */ }
    const src =
      'https://calendar.google.com/calendar/embed?src=' + encodeURIComponent(raw) +
      '&ctz=Asia%2FSeoul&mode=AGENDA&showTitle=0&showPrint=0&showTabs=0&showCalendars=0&showTz=0&wkst=1';
    box.innerHTML = '<iframe src="' + src + '" height="420" loading="lazy" title="구글 캘린더"></iframe>';
  }
  loadEvents();
}

async function loadEvents() {
  const el = $('eventList');
  if (!el) return;
  let data;
  try {
    const r = await fetch('/api/events', { cache: 'no-store' });
    data = await r.json();
  } catch (e) { return; }

  const events = (data.events || []).slice().sort((a, b) => (a.date + (a.time || '')).localeCompare(b.date + (b.time || '')));
  if (events.length === 0) {
    el.innerHTML = '<div class="empty-hint">등록된 일정이 없습니다. 일정을 넣으면 에이전트가 그걸 근거로 먼저 제안합니다.</div>';
    return;
  }

  // 달력을 띄우고 있으면 목록은 **달력에 없는 것만** 맡는다.
  // 말로 넣은 일정은 구글 캘린더에 올라가지 않으므로, 이 목록이 없으면
  // "치과 예약 넣어줘"라고 말한 것이 화면에서 통째로 사라진다.
  const manualOnly = !!calendarEmbedId;
  const shown = manualOnly ? events.filter((e) => e.source !== 'calendar') : events;
  if ($('manualTitle')) $('manualTitle').hidden = !manualOnly;
  if ($('manualHint')) $('manualHint').hidden = !manualOnly;
  if (shown.length === 0) {
    el.innerHTML = manualOnly
      ? '<div class="empty-hint">말로 넣은 일정이 아직 없습니다.</div>'
      : '<div class="empty-hint">등록된 일정이 없습니다.</div>';
    return;
  }

  // 지난 일정은 접어 둔다. 캘린더를 들여오면 작년 생일까지 따라 들어와서,
  // 정작 "다음에 무엇이 있나"가 목록 아래로 밀려난다. 지우지는 않는다 —
  // 사용자가 넣은 것을 화면이 마음대로 없애면 안 된다.
  const d = new Date();
  const p = (n) => String(n).padStart(2, '0');
  const today = `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  const past = shown.filter((e) => e.date < today);
  const upcoming = shown.filter((e) => e.date >= today);

  el.innerHTML = '';
  for (const ev of upcoming) el.appendChild(eventRow(ev));

  if (past.length) {
    const more = document.createElement('button');
    more.type = 'button';
    more.className = 'list-more';
    more.textContent = `지난 일정 ${past.length}개 보기`;
    let open = false;
    const box = document.createElement('div');
    box.hidden = true;
    for (const ev of past) box.appendChild(eventRow(ev));
    more.addEventListener('click', () => {
      open = !open;
      box.hidden = !open;
      more.textContent = open ? '지난 일정 접기' : `지난 일정 ${past.length}개 보기`;
    });
    el.appendChild(more);
    el.appendChild(box);
  }
}

/// 일정 한 줄. 날짜는 자리를 고정해서 눈으로 훑을 수 있게 한다.
function eventRow(ev) {
  const row = document.createElement('div');
  row.className = 'list-row';

  const when = document.createElement('div');
  when.className = 'list-when';
  when.textContent = ev.date.slice(5) + (ev.time ? ' ' + ev.time : '');
  when.title = ev.date;
  row.appendChild(when);

  const main = document.createElement('div');
  main.className = 'list-main';
  // 캘린더에서 온 것은 읽기 전용 사본이다. 어디서 온 일정인지 보여 준다.
  main.innerHTML =
    '<div class="list-title"><span class="name">' + escapeHtml(ev.title) + '</span>' +
    (ev.source === 'calendar' ? '<span class="tag">캘린더</span>' : '') + '</div>' +
    (ev.note ? '<div class="list-sub">' + escapeHtml(ev.note) + '</div>' : '');
  row.appendChild(main);

  const actions = document.createElement('div');
  actions.className = 'list-actions';
  if (ev.source === 'calendar') {
    // 구글에서 읽어 온 사본이라 여기서는 못 지운다. 눌리는 삭제 버튼을 두면
    // 지워졌다가 10분 뒤 되살아나는 것처럼 보인다 — 아예 안 눌리게 한다.
    const where = document.createElement('span');
    where.className = 'list-note';
    where.textContent = '구글에서 수정';
    where.title = '구글 캘린더에서 넣거나 빼면 10분 안에 여기에도 반영됩니다.';
    actions.appendChild(where);
  } else {
    const del = document.createElement('button');
    del.className = 'icon-btn';
    del.textContent = '삭제';
    del.addEventListener('click', async () => {
      await fetch('/api/events/' + encodeURIComponent(ev.id), { method: 'DELETE' });
      loadEvents();
    });
    actions.appendChild(del);
  }
  row.appendChild(actions);
  return row;
}

$('addEventBtn').addEventListener('click', async () => {
  const err = $('eventError');
  const note = $('eventNote');
  err.textContent = ''; note.textContent = '';
  const body = {
    title: $('newEventTitle').value.trim(),
    date: $('newEventDate').value.trim(),
    time: $('newEventTime').value.trim() || null,
  };
  const r = await fetch('/api/events', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  const d = await r.json();
  if (!r.ok || !d.success) { err.textContent = d.error || '일정을 추가하지 못했습니다.'; return; }
  $('newEventTitle').value = ''; $('newEventDate').value = ''; $('newEventTime').value = '';
  closeModal('modalEvent');
  note.textContent = '추가했습니다';
  loadEvents();
});

const reloadAutomationsBtn = $('reloadAutomations');
if (reloadAutomationsBtn) reloadAutomationsBtn.addEventListener('click', loadAutomations);

// 기기 관리 섹션 접기/펼치기. 평소엔 접혀 있어야 기기 화면이 주인공이 된다.
(() => {
  const sec = document.getElementById('deviceManageSection');
  const head = sec && sec.querySelector('.card-head');
  if (head) head.addEventListener('click', () => sec.classList.toggle('collapsed'));
})();

// ===== 집 컴퓨터 명령 수락 =====
// 변경 명령은 에이전트가 실행하지 않고 여기로 올라온다. 사용자가 눌러야 돈다.
async function pollPendingCommand() {
  const card = $('commandCard');
  if (!card) return;
  let d;
  try {
    const r = await fetch('/api/command/pending', { cache: 'no-store' });
    d = await r.json();
  } catch (e) { return; }

  const p = d.pending;
  if (!p) { card.hidden = true; return; }
  $('commandPurpose').textContent = p.purpose || '집 컴퓨터에서 명령을 실행하려고 합니다.';
  $('commandReason').textContent = p.reason || '';
  $('commandLine').textContent = (p.argv || []).join(' ');
  $('commandOutput').hidden = true;
  card.hidden = false;
}

async function respondToCommand(approve) {
  const card = $('commandCard');
  const out = $('commandOutput');
  const btns = [$('commandApprove'), $('commandNo')];
  btns.forEach((b) => b && (b.disabled = true));
  try {
    const r = await fetch(approve ? '/api/command/approve' : '/api/command/dismiss', { method: 'POST' });
    const d = await r.json();
    if (approve) {
      // 실행 결과를 그 자리에서 보여준다. "눌렀는데 뭐가 됐는지 모르겠다"가 제일 나쁘다.
      const res = d.result || {};
      const text = [res.stdout, res.stderr].filter((x) => x && x.trim()).join('\n') ||
                   (d.success ? '(출력 없음)' : (d.error || '실행하지 못했습니다.'));
      out.textContent = text;
      out.hidden = false;
      setTimeout(() => { card.hidden = true; }, 6000);
    } else {
      card.hidden = true;
    }
  } catch (e) {
    out.textContent = '서버에 연결할 수 없습니다.';
    out.hidden = false;
  } finally {
    btns.forEach((b) => b && (b.disabled = false));
  }
}

(() => {
  const a = $('commandApprove'), n = $('commandNo'), x = $('commandDismiss');
  if (a) a.addEventListener('click', () => respondToCommand(true));
  if (n) n.addEventListener('click', () => respondToCommand(false));
  if (x) x.addEventListener('click', () => respondToCommand(false));
  if (a) setInterval(pollPendingCommand, 4000);
})();

// ===================== 음성 호출 (항상 듣기) =====================
//
// 마이크를 계속 열어두되, Whisper에는 **소리가 났을 때만** 보낸다.
// 매 순간 받아쓰기를 돌리면 젯슨이 버티지 못하고, 전기도 아깝다.
// 말의 시작과 끝을 가려내는 일은 wake-gate.js 가 맡는다 — 폰 앱과 같은 파일이다.
// (예전에는 패널과 폰이 같은 코드를 각각 복사해 갖고 있어서 같은 버그를 둘 다
//  갖고 있었다. 전시장 소음을 못 버티는 고정 임계값과, 48000Hz 에서 "8초"가
//  2.7초로 동작해 긴 명령이 잘리던 문제다.)
//
// 서버는 받아적은 문장이 호출어로 시작할 때만 반응한다. 지나가는 말소리는
// 조용히 버려지므로, 옆 사람 대화에 집이 반응하지 않는다.

// 브라우저가 직접 받아쓸 수 있으면 그 길로(깨어나는 데 5.6초 → 즉시),
// 아니면 지금까지 쓰던 길로 — 소리를 잘라 서버에 올린다.
// 듣는 도중에 실시간 받아쓰기가 막혀도 wake 가 알아서 갈아탄다.
const wake = createVoiceGate({
  onText: sendWakeText,
  onSegment: sendWakeChunk,
  onLevel: paintWakeLevel,
  onModeChange: (mode, why) => {
    // 조용히 바뀌면 안 된다 — 왜 갑자기 느려졌는지 운영자가 알아야 한다.
    console.warn('[호출] 받아쓰기 방식 전환:', mode, why || '');
    if (mode === 'off') setStatus('마이크를 쓸 수 없습니다: ' + (why || ''), true);
    else setStatus('실시간 받아쓰기를 쓸 수 없어 서버 받아쓰기로 바꿨습니다.');
    updateWakeUi();
  },
});

function startWakeListening() { return wake.start(); }
function stopWakeListening() { wake.stop(); updateWakeUi(); }

// 이름을 부르면 집이 "네, 말씀하세요"라고 답한다. 그 뒤 이 시간 안에 하는 말은
// 이름을 다시 붙이지 않아도 명령으로 본다 — 매번 "호스"를 붙여야 하면
// 비서가 아니라 리모컨이다.
const FOLLOWUP_MS = 9000;
let followUntil = 0;

async function sendWakeText(text) {
  try {
    // 이름을 부른 직후라면 이름 없이도 명령으로 받는다.
    const followUp = Date.now() < followUntil;
    followUntil = 0;
    const res = followUp
      ? await fetch('/api/text', {
          method: 'POST', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ text }),
        })
      : await fetch('/api/voice/wake-text', {
          method: 'POST', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ text }),
        });
    // 거절당한 것과 '호출어가 아니었다'는 전혀 다른 일이다.
    // 둘 다 조용히 넘기면, 집 밖에서 접속해 로그인이 필요한 상태인데도
    // "불러도 아무 반응이 없다"로만 보인다.
    if (res.status === 401 || res.status === 403) {
      setStatus('집 밖에서 접속 중입니다 — 음성 호출에는 로그인이 필요합니다.', true);
      return;
    }
    const d = await res.json();
    if (!followUp && !d.woke) return;   // 호출어가 아니었다 — 조용히 무시
    if (d.listening) followUntil = Date.now() + FOLLOWUP_MS;
    showConversation(d.transcript || text, d.reply || '');
    setStatus('');
    await playTts(d.audio_base64);
    refreshDeviceState();
    refreshLogs();
  } catch (e) {
    console.warn('호출 전송 실패', e);
  }
  await new Promise((ok) => setTimeout(ok, 300));
}

async function sendWakeChunk(audio, rate) {
  try {
    // 이름을 부른 직후라면 이름 없이도 명령으로 받는다. 실시간 받아쓰기 쪽과
    // 같은 규칙이다 — 느린 길이라고 "호스"를 두 번 부르게 할 이유가 없다.
    const followUp = Date.now() < followUntil;
    followUntil = 0;
    const url = followUp ? '/api/voice' : '/api/voice/wake';
    const res = await fetch(url, { method: 'POST', body: encodeWAV(audio, rate) });
    if (res.status === 401 || res.status === 403) {
      setStatus('집 밖에서 접속 중입니다 — 음성 호출에는 로그인이 필요합니다.', true);
      return;
    }
    const d = await res.json();
    if (!followUp && !d.woke) return;   // 호출어가 아니었다 — 조용히 무시
    if (d.listening) followUntil = Date.now() + FOLLOWUP_MS;
    showConversation(d.transcript || '', d.reply || '');
    setStatus('');
    await playTts(d.audio_base64);
    refreshDeviceState();
    refreshLogs();
  } catch (e) {
    console.warn('호출 전송 실패', e);
  }
  // 스피커 잔향이 가시도록 조금 더 쉰다. 이 약속이 끝날 때까지 게이트는 멈춰 있다.
  await new Promise((ok) => setTimeout(ok, 300));
}

// TTS 재생이 끝날 때까지 기다린다. 고정 시간으로 쉬면 답이 길 때 자기 목소리의
// 끝부분에 스스로 깨어난다.
function playTts(b64) {
  if (!b64) return Promise.resolve();
  ttsAudio.src = 'data:audio/wav;base64,' + b64;
  return new Promise((done) => {
    let settled = false;
    const finish = () => { if (!settled) { settled = true; done(); } };
    ttsAudio.onended = finish;
    ttsAudio.onerror = finish;
    setTimeout(finish, 15000);
    ttsAudio.play().catch(finish);
  });
}

// 음량 계기. 막대가 기준 표식을 넘어야 말로 인식된다.
function paintWakeLevel(d) {
  const bar = $('wakeFill'), mark = $('wakeMark'), txt = $('wakeLevelTxt');
  if (!bar) return;
  // 브라우저가 직접 받아쓸 때는 음량 막대가 뜻이 없다. 대신 **지금 들리는 말**을
  // 그대로 보여 준다 — 관람객이 자기 말이 글자로 생기는 것을 보는 쪽이,
  // 막대가 흔들리는 것보다 무슨 일이 일어나는지 훨씬 잘 말해 준다.
  if (d.speech) {
    bar.style.width = d.interim ? '100%' : '0%';
    bar.classList.toggle('hot', !!d.interim);
    mark.style.left = '0%';
    txt.classList.toggle('warn', !!d.error);
    txt.textContent = d.error
      ? d.error
      : d.interim
        ? '“' + d.interim + '”'
        : d.busy
          ? '처리 중…'
          : d.listening ? '듣는 중 — 이름을 불러 보세요' : '잠시 멈춤';
    return;
  }
  const toPct = (v) => Math.max(0, Math.min(100, (Math.log10(Math.max(v, 1e-4)) + 4) / 4 * 100));
  bar.style.width = toPct(d.rms) + '%';
  bar.classList.toggle('hot', d.rms > d.threshold);
  mark.style.left = toPct(d.threshold) + '%';
  txt.classList.toggle('warn', !d.calibrating && d.tooNoisy);
  txt.textContent = d.calibrating
    ? '주변 소음을 재는 중…'
    : d.tooNoisy
      ? '주변이 너무 시끄럽습니다 — 마이크를 누르고 말하세요'
      : (d.fixed ? '기준 고정 ' : '기준 ') + d.threshold.toFixed(3) + ' · 소음 ' + d.floor.toFixed(3);
}

function updateWakeUi() {
  const btn = $('wakeToggle');
  if (!btn) return;
  btn.classList.toggle('on', wake.on);
  btn.textContent = wake.on ? '항상 듣는 중' : '항상 듣기';
  const hint = $('wakeHint');
  if (hint) hint.hidden = !wake.on;
  if (hint && wake.on) {
    hint.textContent = wake.mode === 'speech'
      ? '브라우저가 바로 받아씁니다 — 이름을 부르면 즉시 반응합니다.'
      : '서버가 받아씁니다 — 이름을 부르고 잠시 기다려 주세요.';
  }
  const meter = $('wakeMeter');
  if (meter) meter.hidden = !wake.on;
}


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

(() => {
  const btn = $('wakeToggle');
  if (!btn) return;
  btn.addEventListener('click', async () => {
    try {
      if (wake.on) { stopWakeListening(); rememberWake(false); }
      else { await startWakeListening(); rememberWake(true); updateWakeUi(); }
    } catch (e) {
      setStatus('마이크를 쓸 수 없습니다: ' + e.message, true);
    }
  });

  // 켜 둔 채로 떠났으면 다시 켠다.
  if (!wakeWasOn()) return;
  (async () => {
    try {
      await startWakeListening();
      updateWakeUi();
    } catch (e) {
      // **켜진 척하지 않는다.** 브라우저가 손짓(클릭) 없이는 마이크를 안 주는
      // 경우가 있어서, 조용히 실패하면 "듣는 중"으로 보이면서 안 듣는다.
      setStatus('항상 듣기를 스스로 켜지 못했습니다(' + (e.name || e.message)
                + '). 단추를 한 번 눌러주세요.', true);
      updateWakeUi();
    }
  })();
})();

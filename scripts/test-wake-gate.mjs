// wake-gate.js 를 합성 오디오로 검증한다.
//
// 왜 이 시험이 있나:
//   호출어 감시는 전시 중 가장 깨지기 쉬운 부분인데 Rust 쪽 시험이 닿지 않는다.
//   그리고 "전시장이 시끄러울 때"는 마이크를 들고 재현할 수가 없다. 그래서 소음을
//   합성해 넣는다. 실제로 이 시험이 버그 둘을 잡았다 — 선행 버퍼 때문에 기침이
//   통과한 것과, 소음이 상한을 넘으면 영원히 붙잡히던 것.
//
// 실행:
//   node scripts/test-wake-gate.mjs static/wake-gate.js
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';

const SRC = process.argv[2] || 'static/wake-gate.js';
const RATE = 48000;          // 브라우저 AudioContext 의 실제 레이트
const FRAME = 4096;
const FRAME_SEC = FRAME / RATE;

// --- 브라우저 흉내 ---
let proc = null;
globalThis.window = globalThis;
Object.defineProperty(globalThis, 'location', {
  configurable: true, writable: true, value: { search: '' },
});
let store = {};
globalThis.localStorage = {
  getItem: (k) => (k in store ? store[k] : null),
  setItem: (k, v) => { store[k] = v; },
  removeItem: (k) => { delete store[k]; },
};
globalThis.AudioContext = class {
  constructor() { this.sampleRate = RATE; this.destination = {}; }
  createMediaStreamSource() { return { connect() {}, disconnect() {} }; }
  createScriptProcessor() {
    proc = { connect() {}, disconnect() {}, onaudioprocess: null };
    return proc;
  }
  close() {}
};
// node 25 의 navigator 는 getter 만 있어 대입이 안 된다.
Object.defineProperty(globalThis, 'navigator', {
  configurable: true, writable: true,
  value: { mediaDevices: { getUserMedia: async () => ({ getTracks: () => [] }) } },
});

new Function(readFileSync(SRC, 'utf8'))();

// RMS 가 정확히 amp 인 블록. 부호를 번갈아 주면 제곱평균이 amp 가 된다.
function block(amp) {
  const b = new Float32Array(FRAME);
  for (let i = 0; i < FRAME; i++) b[i] = i % 2 ? amp : -amp;
  return b;
}

async function run(name, script, { fixed } = {}) {
  store = fixed ? { hosWakeRms: String(fixed) } : {};
  const segments = [];
  const gate = window.createWakeGate({
    onSegment: (audio, rate) => { segments.push({ len: audio.length, rate }); },
    onLevel: () => {},
  });
  await gate.start();
  const feed = (amp, frames) => {
    for (let i = 0; i < frames; i++) {
      proc.onaudioprocess({ inputBuffer: { getChannelData: () => block(amp) } });
    }
  };
  const sec = (s) => Math.round(s / FRAME_SEC);
  script({ feed, sec, gate, segments });
  gate.stop();
  return { name, segments, gate };
}

const results = [];
function check(name, fn) {
  try { fn(); results.push(['PASS', name, '']); }
  catch (e) { results.push(['FAIL', name, e.message]); }
}

// ───────── 1. 전시장 소음만 있을 때 깨지 않는다 ─────────
// 예전 고정 임계값(0.018)이면 소음 0.05 가 늘 그걸 넘어 몇 초마다 업로드가 돈다.
{
  const r = await run('noisy', ({ feed, sec }) => {
    feed(0.05, sec(1.5));    // 보정
    feed(0.05, sec(30));     // 30초 동안 웅성거림만
  });
  check('전시장 소음 30초 → 업로드 0건', () => {
    assert.equal(r.segments.length, 0, `${r.segments.length}건 올라갔다`);
  });
  check('소음에 맞춰 기준이 올라간다', () => {
    assert.ok(r.gate.info.threshold > 0.05,
      `기준 ${r.gate.info.threshold.toFixed(3)} 이 소음 0.05 보다 낮다`);
  });
}

// ───────── 2. 소음 위에서 사람 말은 잡는다 ─────────
{
  const r = await run('speech-over-noise', ({ feed, sec }) => {
    feed(0.05, sec(1.5));    // 시끄러운 방에서 보정
    feed(0.05, sec(3));
    feed(0.30, sec(2));      // 사람이 마이크 가까이에서 말한다
    feed(0.05, sec(1.5));    // 조용해짐 → 말 끝
  });
  check('시끄러운 방에서도 말은 잡는다', () => {
    assert.equal(r.segments.length, 1, `${r.segments.length}건`);
  });
  check('잡은 길이가 말한 길이와 비슷하다', () => {
    const s = r.segments[0].len / RATE;
    assert.ok(s > 1.8 && s < 3.6, `${s.toFixed(2)}초`);
  });
}

// ───────── 3. 긴 명령이 잘리지 않는다 ─────────
// 예전 코드의 MAX_SAMPLES = 16000*8 은 48000Hz 에서 2.67초였다.
{
  const r = await run('long', ({ feed, sec }) => {
    feed(0.01, sec(1.5));
    // "하이 호스, 에어컨이랑 세탁기 건조기 다 켜줘" — 숨 쉬는 틈이 섞인 4초
    for (let i = 0; i < 4; i++) { feed(0.30, sec(0.9)); feed(0.01, sec(0.1)); }
    feed(0.01, sec(1.5));
  });
  check('4초 명령이 한 덩어리로 나간다', () => {
    assert.equal(r.segments.length, 1, `${r.segments.length}건으로 쪼개졌다`);
  });
  check('4초 명령이 2.7초에서 잘리지 않는다', () => {
    const s = r.segments[0].len / RATE;
    assert.ok(s > 3.5, `${s.toFixed(2)}초 — 잘렸다`);
  });
}

// ───────── 4. 상한은 8초다 (2.7초가 아니다) ─────────
{
  const r = await run('cap', ({ feed, sec }) => {
    feed(0.01, sec(1.5));
    for (let i = 0; i < 20; i++) { feed(0.30, sec(0.9)); feed(0.01, sec(0.1)); }
    feed(0.01, sec(1.5));
  });
  check('첫 덩어리가 8초 가까이 된다', () => {
    const s = r.segments[0].len / RATE;
    assert.ok(s > 7.0 && s < 8.6, `${s.toFixed(2)}초`);
  });
}

// ───────── 5. 끝나지 않는 소음은 올려보내지 않는다 ─────────
// 한 번도 조용해지지 않고 상한에 닿으면 말이 아니라 방이 시끄러운 것이다.
{
  const r = await run('latch', ({ feed, sec }) => {
    feed(0.01, sec(1.5));    // 조용한 방에서 보정 → 기준이 낮다
    feed(0.20, sec(40));     // 그 뒤 갑자기 공사 소리처럼 40초 내내 시끄럽다
  });
  check('끊김 없는 소음 40초 → 업로드 0건', () => {
    assert.equal(r.segments.length, 0, `${r.segments.length}건 올라갔다`);
  });
  check('그 뒤 기준이 소음 위로 올라가 있다', () => {
    assert.ok(r.gate.info.threshold > 0.20,
      `기준 ${r.gate.info.threshold.toFixed(3)}`);
  });
}

// ───────── 6. 기침·문소리는 버린다 ─────────
{
  const r = await run('cough', ({ feed, sec }) => {
    feed(0.01, sec(1.5));
    feed(0.40, sec(0.3));    // 0.3초 — 0.45초 미만
    feed(0.01, sec(1.5));
  });
  check('0.3초 소리는 버린다', () => {
    assert.equal(r.segments.length, 0, `${r.segments.length}건`);
  });
}

// ───────── 7. 호출어의 첫 음절이 살아 있다 ─────────
// 말이 시작됐다고 판단하기까지 0.25초가 걸린다. 선행 버퍼가 없으면 그만큼
// 잘려 "하이 호스"가 "이 호스"가 되고 호출어 비교가 실패한다.
{
  const r = await run('preroll', ({ feed, sec }) => {
    feed(0.01, sec(1.5));
    feed(0.30, sec(1.0));    // 정확히 1.0초만 말한다
    feed(0.01, sec(1.5));
  });
  check('말한 1.0초가 거의 그대로 담긴다', () => {
    const s = r.segments[0].len / RATE;
    // 뒤에 침묵 유예(1초)가 붙으므로 1.0 + 1.0 안팎. 앞이 잘렸다면 1.9초 아래로 떨어진다.
    assert.ok(s > 1.9, `${s.toFixed(2)}초 — 앞부분이 잘렸다`);
  });
}

// ───────── 8. 수동 고정이 먹는다 ─────────
{
  const r = await run('fixed', ({ feed, sec }) => {
    feed(0.002, sec(1.5));
  }, { fixed: 0.09 });
  check('localStorage 로 기준을 고정할 수 있다', () => {
    assert.equal(r.gate.info.fixed, true);
    assert.ok(Math.abs(r.gate.info.threshold - 0.09) < 1e-9,
      `기준 ${r.gate.info.threshold}`);
  });
}

// ───────── 9. 조용한 방에서 바닥이 0 으로 내려가지 않는다 ─────────
{
  const r = await run('silent', ({ feed, sec }) => {
    feed(0.0002, sec(3));
  });
  check('무음에서도 최소 기준이 유지된다', () => {
    assert.ok(r.gate.info.threshold >= 0.012,
      `기준 ${r.gate.info.threshold}`);
  });
  check('무음 3초 → 업로드 0건', () => {
    assert.equal(r.segments.length, 0);
  });
}

// ───────── 10. 상한을 넘는 소음: 붙잡히지 않고, 못 한다고 말한다 ─────────
{
  let flagged = false;
  store = {};
  const segments = [];
  const gate = window.createWakeGate({
    onSegment: (a) => segments.push(a.length),
    onLevel: (d) => { if (d.tooNoisy) flagged = true; },
  });
  await gate.start();
  const feedN = (amp, frames) => {
    for (let i = 0; i < frames; i++)
      proc.onaudioprocess({ inputBuffer: { getChannelData: () => block(amp) } });
  };
  feedN(0.35, Math.round(1.5 / FRAME_SEC));   // 0.35 — 상한 0.20 을 훌쩍 넘는 방
  feedN(0.35, Math.round(30 / FRAME_SEC));
  gate.stop();
  check('상한을 넘는 소음 30초 → 업로드 0건', () => {
    assert.equal(segments.length, 0, `${segments.length}건`);
  });
  check('기준을 깎지 않아 소음 위에 있다', () => {
    assert.ok(gate.info.threshold > 0.35, `기준 ${gate.info.threshold.toFixed(3)}`);
  });
  check('너무 시끄럽다고 화면에 알린다', () => {
    assert.ok(flagged, 'tooNoisy 가 올라오지 않았다');
  });
}

// ───────── 보고 ─────────
let bad = 0;
for (const [st, name, msg] of results) {
  if (st === 'FAIL') bad++;
  console.log(`${st === 'PASS' ? ' ok ' : 'FAIL'}  ${name}${msg ? '  — ' + msg : ''}`);
}
console.log(`\n${results.length - bad}/${results.length} 통과`);
process.exit(bad ? 1 : 0);

// HOS 음성 호출 — 말의 시작과 끝을 잡아내는 게이트.
//
// 왜 공용 파일인가:
//   패널(app.js)과 폰 앱(app-mobile.js)이 같은 로직을 각각 복사해 갖고 있었다.
//   한쪽만 손보면 다른 쪽이 조용히 어긋난다. 실제로 둘 다 아래 버그를 함께 갖고
//   있었다 — 복사본이 둘이라 두 번 틀린 것이다. 그래서 한 군데로 모았다.
//
// 왜 고정 임계값을 버렸나:
//   전시장은 웅성거림이 끊이지 않는다. 고정값(예전 0.018)을 주변 소음이 넘으면
//   '지금 말이 시작됐다'가 **항상** 참이 되어, 최대 길이를 꽉 채운 녹음을 서버로
//   올린다. 호출어가 아니니 버려지고, 곧바로 다시 녹음한다. 전시 내내 몇 초마다
//   무의미한 업로드가 반복된다. 그래서 절대 음량이 아니라 **소음 바닥보다 얼마나
//   큰지**로 판단한다. 방이 시끄러워지면 기준도 같이 올라간다.
//
// 왜 autoGainControl 을 끄나:
//   AGC 는 조용한 소음을 끌어올려 채운다. 그러면 '조용함'의 절대 음량이 시간에
//   따라 변해서 어떤 절대 기준도 의미를 잃는다. 바닥을 재는 이 방식과 정면으로
//   충돌한다. echoCancellation·noiseSuppression 은 도움이 되니 그대로 둔다.
//
// 왜 길이를 전부 '초'로 쓰나:
//   예전 코드는 16000Hz 를 전제로 샘플 수를 박아두었다(MAX_SAMPLES = 16000 * 8).
//   그런데 브라우저 AudioContext 의 실제 레이트는 보통 48000Hz 다. 그래서 "8초"가
//   2.7초로 동작해 긴 명령의 끝이 잘려 나갔고, "0.5초 미만은 버린다"는 0.17초가
//   되어 기침도 통과했다. 이제 실제 레이트로 환산한다.

(function () {
  'use strict';

  var FRAME = 4096;                  // ScriptProcessor 한 덩어리

  var CALIB_SEC = 1.2;               // 시작 직후 이만큼은 방 소음만 재고 판단을 미룬다
  var VOICE_SEC = 0.25;              // 이만큼 연속으로 커야 말이 시작된 것으로 본다
  var HANG_SEC = 1.0;                // 이만큼 조용하면 말이 끝난 것으로 본다
  var MIN_SEC = 0.45;                // 이보다 짧으면 기침·문소리로 보고 버린다
  var MAX_SEC = 8.0;                 // 이보다 길면 거기서 끊어 보낸다

  var MARGIN = 3.2;                  // 목소리는 방 소음보다 이 정도는 크다
  var MIN_THRESHOLD = 0.012;         // 완전히 조용한 방에서 無에 반응하지 않도록
  // 이 위로 기준이 올라가야 할 방은 호출어로 깨우기가 사실상 불가능하다.
  // 기준을 여기서 '깎아버리면' 소음이 기준을 넘어 영원히 붙잡히므로(녹음-폐기 반복),
  // 깎지 않고 그대로 올린 뒤 '너무 시끄럽다'고 화면에 알린다. 못 하는 걸
  // 조용히 못 하는 척하면 운영자가 원인을 못 찾는다.
  var NOISY_THRESHOLD = 0.20;
  var FLOOR_ALPHA = 0.05;            // 조용한 프레임마다 바닥을 이 비율로 따라간다
  var FLOOR_PERCENTILE = 0.2;        // 보정 중 사람이 말해도 조용한 쪽이 이기도록
  var LEVEL_MS = 100;                // 화면 계기 갱신 주기

  // 쓸 마이크를 **HOS 가 직접 고른다.**
  //
  // 왜 필요한가: 크롬은 사이트마다 입력 장치를 따로 기억한다. 실제로 가상
  // 오디오 장치(Background Music)가 잡혀 있어서 **녹음이 통째로 무음**이었고,
  // 크롬 전역 설정을 바꿔도 이 사이트에는 적용되지 않았다. 전시장에서 설정
  // 깊숙한 곳을 뒤지게 할 수는 없으므로, 고르는 자리를 집 안에 둔다.
  //
  // (브라우저 실시간 받아쓰기는 이 선택을 따르지 않는다 — 그쪽은 브라우저가
  //  고른 장치를 쓰고 페이지가 바꿀 수 없다. wake-speech.js 머리말 참고.)
  window.hosMicId = function () {
    try { return localStorage.getItem('hosMicId') || ''; } catch (e) { return ''; }
  };
  window.setHosMicId = function (id) {
    try {
      if (id) localStorage.setItem('hosMicId', id);
      else localStorage.removeItem('hosMicId');
    } catch (e) {}
  };
  // 쓰던 제약에 고른 장치만 얹어 준다. 고른 것이 없으면 그대로 둔다.
  //
  // **exact 여야 한다.** ideal 로 주면 크롬이 사이트에 기억해 둔 장치를 그대로
  // 쓴다(실측: 내장 마이크를 ideal 로 달라고 했는데 가상 장치를 돌려줬다).
  // ideal 은 '되도록'이라서 거절당해도 알 수 없고, 그러면 또 조용히 무음이 된다.
  window.hosAudioConstraints = function (base) {
    var a = {};
    for (var k in base) if (Object.prototype.hasOwnProperty.call(base, k)) a[k] = base[k];
    var id = window.hosMicId();
    if (id) a.deviceId = { exact: id };
    return { audio: a };
  };

  // 고른 마이크로 연다. 그 장치가 사라졌으면(뽑았거나 이름이 바뀌었으면)
  // 기본 장치로라도 연다 — 마이크가 통째로 안 열리는 것보다는 낫다.
  // 고른 값은 지우지 않는다. 다시 꽂으면 그대로 돌아와야 하기 때문이다.
  window.hosGetUserMedia = async function (base) {
    var id = window.hosMicId();
    if (id) {
      try {
        return await navigator.mediaDevices.getUserMedia(window.hosAudioConstraints(base));
      } catch (e) {
        console.warn('[마이크] 골라 둔 장치를 열지 못해 기본 장치로 갑니다:', e.name);
      }
    }
    return navigator.mediaDevices.getUserMedia({ audio: base });
  };

  function rmsOf(block) {
    var sum = 0;
    for (var i = 0; i < block.length; i++) sum += block[i] * block[i];
    return Math.sqrt(sum / block.length);
  }

  // 부스에서 코드를 못 고치는 상황을 위한 탈출구.
  // ?wakeRms=0.05 또는 localStorage.hosWakeRms 로 기준을 고정할 수 있다.
  function manualThreshold() {
    var raw = null;
    try { raw = new URLSearchParams(location.search).get('wakeRms'); } catch (e) {}
    if (!raw) { try { raw = localStorage.getItem('hosWakeRms'); } catch (e) {} }
    var v = parseFloat(raw);
    return isFinite(v) && v > 0 ? v : null;
  }

  // onSegment(float32, sampleRate) — 말 한 덩어리. Promise 를 돌려주면 그동안 쉰다.
  // onLevel({...})               — 화면에 보여줄 현재 음량·기준. 100ms 마다.
  window.createWakeGate = function (opts) {
    opts = opts || {};
    var onSegment = opts.onSegment || function () {};
    var onLevel = opts.onLevel || function () {};

    var g = {
      on: false, ctx: null, stream: null, src: null, proc: null,
      rate: 48000, busy: false, paused: false,
      floor: 0, threshold: MIN_THRESHOLD, fixed: manualThreshold(),
      tooNoisy: false,               // 호출어로 깨우기 어려운 방인가
      calib: null,                   // 보정 중 모은 RMS 값들
      calibLeft: 0,                  // 남은 보정 프레임 수
      buf: [], pre: [], speaking: false, voice: 0, silence: 0,
      sawQuiet: false, segSum: 0, segFrames: 0, loudFrames: 0,
      lastLevel: 0,
    };

    // 프레임 수로 환산해 두면 매 프레임 나눗셈을 하지 않는다.
    var nVoice = 1, nHang = 1, nCalib = 1, nMinLoud = 1, nMax = 1, nPre = 2;
    function recomputeLengths() {
      var perFrame = FRAME / g.rate;
      nVoice = Math.max(1, Math.round(VOICE_SEC / perFrame));
      nHang = Math.max(1, Math.round(HANG_SEC / perFrame));
      nCalib = Math.max(1, Math.round(CALIB_SEC / perFrame));
      nMinLoud = Math.max(1, Math.round(MIN_SEC / perFrame));
      nMax = Math.round(MAX_SEC * g.rate);
      nPre = nVoice + 2;
    }

    function applyFloor(floor) {
      g.floor = floor;
      g.threshold = g.fixed !== null
        ? g.fixed
        : Math.max(floor * MARGIN, MIN_THRESHOLD);
      var noisy = g.fixed === null && g.threshold > NOISY_THRESHOLD;
      // 상태가 뒤집히는 순간은 갱신 주기를 기다리지 않는다. 운영자가 보는 글귀가
      // 바뀌는 바로 그 순간이 중요하기 때문이다.
      var changed = noisy !== g.tooNoisy;
      g.tooNoisy = noisy;
      if (changed) emitLevel(true);
    }

    function beginCalibration() {
      g.calib = [];
      g.calibLeft = nCalib;
      g.speaking = false;
      g.voice = 0;
      g.silence = 0;
      g.buf = [];
    }

    function finishCalibration() {
      var s = g.calib.slice().sort(function (a, b) { return a - b; });
      // 평균이 아니라 낮은 분위를 쓴다. 보정하는 1.2초 동안 누군가 말을 걸어도
      // 조용한 프레임이 다수이므로 바닥이 엉뚱하게 높아지지 않는다.
      var floor = s.length ? s[Math.floor(s.length * FLOOR_PERCENTILE)] : 0;
      g.calib = null;
      g.calibLeft = 0;
      applyFloor(floor);
      emitLevel(true);     // 보정이 끝난 결과는 바로 보여준다
    }

    function resetSegment() {
      g.speaking = false;
      g.voice = 0;
      g.silence = 0;
      g.buf = [];
      g.pre = [];
      g.sawQuiet = false;
      g.segSum = 0;
      g.segFrames = 0;
      g.loudFrames = 0;
    }

    function emitLevel(force) {
      var now = Date.now();
      if (!force && now - g.lastLevel < LEVEL_MS) return;
      g.lastLevel = now;
      onLevel({
        rms: g.lastRms || 0,
        floor: g.floor,
        threshold: g.threshold,
        speaking: g.speaking,
        calibrating: g.calib !== null,
        fixed: g.fixed !== null,
        tooNoisy: g.tooNoisy,
      });
    }

    function flush() {
      var total = 0;
      for (var i = 0; i < g.buf.length; i++) total += g.buf[i].length;
      var merged = new Float32Array(total);
      var off = 0;
      for (var j = 0; j < g.buf.length; j++) { merged.set(g.buf[j], off); off += g.buf[j].length; }
      g.buf = [];
      return merged;
    }

    function handle(e) {
      if (g.paused || g.busy) return;
      var block = e.inputBuffer.getChannelData(0);
      var level = rmsOf(block);
      g.lastRms = level;

      // --- 방 소음 재기 ---
      if (g.calib !== null) {
        g.calib.push(level);
        if (--g.calibLeft <= 0) finishCalibration();
        emitLevel();
        return;
      }

      var loud = level > g.threshold;

      // --- 말이 시작되길 기다리는 중 ---
      if (!g.speaking) {
        // 조용한 프레임으로 바닥을 천천히 따라간다. 관람객이 몰려 방이 시끄러워지면
        // 기준도 같이 올라가고, 한가해지면 다시 내려온다.
        if (!loud) applyFloor(g.floor * (1 - FLOOR_ALPHA) + level * FLOOR_ALPHA);

        // 말이 시작된 것을 알아차리기까지 nVoice 프레임이 지난다. 그 프레임을 버리면
        // 호출어의 첫 음절이 날아간다 — "하이 호스"가 "이 호스"로 들어가 호출어
        // 비교가 실패한다. 그래서 최근 몇 프레임을 늘 들고 있다가 앞에 붙인다.
        g.pre.push(new Float32Array(block));
        if (g.pre.length > nPre) g.pre.shift();

        g.voice = loud ? g.voice + 1 : 0;
        if (g.voice >= nVoice) {
          var pre = g.pre;
          resetSegment();
          g.speaking = true;
          g.buf = pre;
          for (var m = 0; m < pre.length; m++) { g.segSum += rmsOf(pre[m]); g.segFrames++; }
          // 방금 판단을 끌어낸 nVoice 프레임은 정의상 '소리 난' 프레임이고
          // 선행 버퍼 안에 들어 있다. 길이 계산에 포함해야 한다.
          g.loudFrames = nVoice;
        }
        emitLevel();
        return;
      }

      // --- 말하는 중 ---
      g.buf.push(new Float32Array(block));
      g.segSum += level;
      g.segFrames++;
      if (loud) {
        g.silence = 0;
        g.loudFrames++;
      } else {
        g.silence++;
        g.sawQuiet = true;
      }

      var total = 0;
      for (var k = 0; k < g.buf.length; k++) total += g.buf[k].length;

      var ended = g.silence >= nHang;
      var tooLong = total >= nMax;
      if (!ended && !tooLong) { emitLevel(); return; }

      // 끝까지 한 번도 조용해지지 않고 최대 길이에 닿았다면 그건 말이 아니라
      // 방이 계속 시끄러운 것이다. 올려보내지 않고, 바닥을 그 수준으로 끌어올려
      // 같은 일이 반복되지 않게 한다. (이게 없으면 전시 내내 업로드가 돈다.)
      if (tooLong && !g.sawQuiet) {
        var mean = g.segFrames ? g.segSum / g.segFrames : g.floor;
        resetSegment();
        applyFloor(Math.max(g.floor, mean * 0.9));
        emitLevel(true);
        return;
      }

      // 길이는 '소리가 난 구간'으로 센다. 버퍼 전체 길이로 재면 앞의 선행 버퍼와
      // 뒤의 침묵 유예(1초)가 늘 얹히므로 어떤 짧은 소리도 이 검사를 통과한다
      // (실제로 기침 0.3초가 통과했다).
      var voiced = g.loudFrames;
      var audio = flush();
      resetSegment();
      emitLevel(true);
      if (voiced < nMinLoud) return;   // 기침·문소리·박수

      var r = onSegment(audio, g.rate);
      if (r && typeof r.then === 'function') {
        g.busy = true;
        r.catch(function () {}).then(function () { g.busy = false; });
      }
    }

    return {
      get on() { return g.on; },
      get info() {
        return { floor: g.floor, threshold: g.threshold, rate: g.rate,
                 fixed: g.fixed !== null, calibrating: g.calib !== null,
                 tooNoisy: g.tooNoisy };
      },

      async start() {
        if (g.on) return;
        // autoGainControl 은 반드시 꺼야 한다 — 위 주석 참고.
        g.stream = await window.hosGetUserMedia({
          echoCancellation: true, noiseSuppression: true, autoGainControl: false,
        });
        g.ctx = new (window.AudioContext || window.webkitAudioContext)();
        g.rate = g.ctx.sampleRate;
        recomputeLengths();
        applyFloor(0);
        beginCalibration();
        g.src = g.ctx.createMediaStreamSource(g.stream);
        g.proc = g.ctx.createScriptProcessor(FRAME, 1, 1);
        g.proc.onaudioprocess = handle;
        g.src.connect(g.proc);
        g.proc.connect(g.ctx.destination);
        g.on = true;
        g.paused = false;
        g.busy = false;
        emitLevel(true);
      },

      stop() {
        if (!g.on) return;
        try { g.proc && (g.proc.onaudioprocess = null, g.proc.disconnect()); } catch (e) {}
        try { g.src && g.src.disconnect(); } catch (e) {}
        try { g.ctx && g.ctx.close(); } catch (e) {}
        if (g.stream) g.stream.getTracks().forEach(function (t) { t.stop(); });
        g.on = false; g.ctx = null; g.stream = null; g.src = null; g.proc = null;
        g.busy = false; g.paused = false;
        resetSegment();
        g.calib = null;
      },

      // 눌러서 말하기나 TTS 재생 중에는 쉰다. 자기 목소리에 반응하면 안 된다.
      pause() { g.paused = true; resetSegment(); },
      resume() { g.paused = false; },

      // 방 분위기가 바뀌었을 때 운영자가 다시 재게 한다.
      recalibrate() { if (g.on) { beginCalibration(); emitLevel(true); } },
    };
  };

  // 숫자를 고정하고 싶을 때 쓰는 보조 함수. 콘솔에서 바로 부를 수 있다.
  window.setWakeRms = function (v) {
    try {
      if (v === null || v === undefined || v === '') localStorage.removeItem('hosWakeRms');
      else localStorage.setItem('hosWakeRms', String(v));
    } catch (e) {}
    return '새로고침하면 적용됩니다.';
  };
})();

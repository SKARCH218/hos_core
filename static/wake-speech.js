// HOS 음성 호출 — 브라우저가 직접 받아쓰는 길.
//
// 왜 이게 따로 있나:
//   wake-gate.js 는 소리 덩어리를 잘라 서버로 올리고, 서버가 받아쓴다.
//   그런데 받아쓰기 한 번에 5.6초가 든다(실측). 그래서 **호출어인지 아닌지를
//   알아내는 데만 5.6초**가 걸렸다. 지나가는 말소리도 전부 그 과정을 거치므로,
//   전시장처럼 웅성거리는 곳에서는 쉬지 않고 올리고, 받아쓰고, 버린다.
//   깨어나는 데 5.6초 걸리는 비서는 "먼저 말을 거는 집"의 반대쪽이다.
//
//   브라우저에는 말하는 **중에** 글자를 만들어 주는 받아쓰기가 들어 있다.
//   그걸 쓰면 말이 끝나는 순간 글이 이미 있다. 호출어 판정이 즉시 끝나고,
//   호출어가 아닌 말은 서버까지 가지도 않는다(실측 5.6초 → 26ms).
//
// 왜 호출어 판정을 여기서 하지 않나:
//   같은 규칙을 두 언어로 적어 두면 조용히 어긋난다(wake-gate.js 머리말이 바로
//   그 얘기다 — 복사본이 둘이라 같은 버그를 두 번 가졌다). 그래서 이 파일은
//   **글자만 보내고** 판정은 서버의 match_wake_word 한 곳에 그대로 둔다.
//
// 왜 들을 때마다 멈추나:
//   답을 말하는 동안에도 듣고 있으면 **자기 목소리에 스스로 깨어난다.**
//   그래서 명령을 넘기는 순간 받아쓰기를 끊고(abort), 답과 소리가 다 끝난 뒤에
//   다시 켠다. 결과를 버리는 것만으로는 부족하다 — 브라우저가 자기 소리를
//   계속 글자로 만들어 쌓아 두기 때문이다.
//
// 아이폰(WebKit) 이 까다로운 지점 — 전부 겪은 사람들이 적어 둔 것이다:
//   1. 연속 모드가 모바일에서 특히 공격적으로 끊긴다. 그래서 애플 기기에서는
//      continuous 를 아예 끄고 **끝날 때마다 다시 켜는** 쪽으로 간다.
//   2. 마이크는 열려 있는데 **최종 글자를 영영 주지 않는** 일이 있다.
//      중간 글자가 떠 있는데 한동안 최종이 안 오면 stop() 으로 짜낸다.
//   3. 다시 켜기가 막히는 판이 있다(사용자 동작 없이는 start 가 안 되는 경우).
//      그러면 **듣는 척하면서 아무것도 못 듣는** 상태가 된다 — 가장 나쁜 모양이다.
//      그래서 연달아 실패하면 예전 길(소리를 올려 서버가 받아쓰기)로 되돌아간다.
//   iOS 의 모든 브라우저는 WebKit 이라 크롬이든 사파리든 같게 동작한다.

(function () {
  'use strict';

  var SR = window.SpeechRecognition || window.webkitSpeechRecognition;

  var LANG = 'ko-KR';
  var RESTART_MS = 250;        // 한 번 끝난 뒤 다시 켜기까지
  var RESTART_MAX_MS = 5000;   // 연달아 실패하면 이만큼까지 늦춘다
  var EMIT_MS = 150;           // 화면 갱신 주기
  var FLUSH_MS = 3500;         // 중간 글자가 멈춘 뒤 이만큼이면 최종을 강제로 짜낸다
  var DEAD_STARTS = 4;         // 바로 끝나는 일이 이만큼 이어지면 이 길을 포기한다
  var DEAD_START_MS = 400;     // 켜자마자 이 안에 끝나면 '바로 끝났다'로 센다

  var ua = navigator.userAgent || '';
  // iOS 의 모든 브라우저와 맥 사파리. 엔진이 같아 제약도 같다.
  var APPLE =
    /iPad|iPhone|iPod/.test(ua) ||
    (/Safari/.test(ua) && !/Chrome|Chromium|Edg|CriOS|FxiOS|OPR/.test(ua));

  // onText(text) -> Promise   말 한 덩어리(최종 글자). 약속이 끝날 때까지 듣지 않는다.
  // onLevel({...})            화면에 보여줄 상태. 음량 대신 '지금 들리는 말'을 준다.
  // onDead()                  이 길로는 못 듣겠다고 판단했을 때. 부르는 쪽이 되돌아간다.
  window.createSpeechGate = function (opts) {
    opts = opts || {};
    var onText = opts.onText || function () {};
    var onLevel = opts.onLevel || function () {};
    var onDead = opts.onDead || function () {};

    var g = {
      on: false,         // 사용자가 켜 둔 상태인가
      running: false,    // 지금 실제로 받아쓰는 중인가
      paused: false,
      busy: false,       // 명령을 처리하는 중(이때는 듣지 않는다)
      rec: null,
      interim: '',
      error: '',
      backoff: RESTART_MS,
      timer: null,
      flushTimer: null,
      startedAt: 0,
      deadStarts: 0,
      netErrors: 0,
      heardAnything: false,   // 한 번이라도 말을 알아들은 적이 있는가
      emitAt: 0,
    };

    function emit(force) {
      var now = Date.now();
      if (!force && now - g.emitAt < EMIT_MS) return;
      g.emitAt = now;
      onLevel({
        speech: true,
        on: g.on,
        listening: g.running && !g.paused && !g.busy,
        busy: g.busy,
        interim: g.interim,
        error: g.error,
      });
    }

    function clearFlush() {
      if (g.flushTimer) { clearTimeout(g.flushTimer); g.flushTimer = null; }
    }

    // 아이폰에서 마이크만 열린 채 최종 글자가 안 오는 일이 있다.
    // 중간 글자가 떠 있는데 한동안 조용하면 stop() 으로 끝을 짜낸다.
    // (abort 가 아니다 — abort 는 모은 것을 버린다.)
    function armFlush() {
      if (!APPLE) return;
      clearFlush();
      g.flushTimer = setTimeout(function () {
        g.flushTimer = null;
        if (!g.rec || !g.interim) return;
        try { g.rec.stop(); } catch (e) {}
      }, FLUSH_MS);
    }

    function startRec() {
      if (!g.on || g.paused || g.busy || g.running) return;
      var rec;
      try {
        rec = new SR();
      } catch (e) {
        g.error = '받아쓰기를 시작할 수 없습니다';
        emit(true);
        giveUp();
        return;
      }
      rec.lang = LANG;
      // 애플 기기에서는 연속 모드가 제멋대로 끊긴다. 아예 끄고 매번 다시 켠다.
      rec.continuous = !APPLE;
      rec.interimResults = true;
      rec.maxAlternatives = 1;

      rec.onresult = function (ev) {
        var interim = '';
        for (var i = ev.resultIndex; i < ev.results.length; i++) {
          var res = ev.results[i];
          var txt = ((res[0] && res[0].transcript) || '').trim();
          if (!txt) continue;
          if (res.isFinal) {
            g.heardAnything = true;
            g.deadStarts = 0;
            g.netErrors = 0;
            clearFlush();
            deliver(txt);
            return;           // 넘기는 순간 듣기를 끊으므로 나머지는 볼 필요가 없다
          }
          interim += txt;
        }
        if (interim) {
          g.heardAnything = true;
          g.deadStarts = 0;
          armFlush();
        }
        g.interim = interim;
        emit();
      };

      rec.onerror = function (ev) {
        var kind = ev && ev.error;
        if (kind === 'no-speech' || kind === 'aborted') {
          // 흔한 일이다. 조용했거나 우리가 끊은 것뿐이라 알릴 것이 없다.
          return;
        }
        if (kind === 'not-allowed' || kind === 'service-not-allowed') {
          // 받아쓰기 서비스가 막혔다. 마이크 자체는 될 수 있으니 예전 길로.
          g.error = '브라우저 받아쓰기를 쓸 수 없습니다';
          emit(true);
          giveUp();
          return;
        }
        if (kind === 'network') {
          // 브라우저 받아쓰기는 **브라우저 쪽에서** 구글 서버로 나간다.
          // 젯슨 핫스팟에 붙은 폰·키오스크에는 바깥 인터넷이 없으므로 여기서 막힌다
          // (젯슨 자신은 인터넷이 있어서 서버 받아쓰기는 된다).
          //
          // 그래서 이건 기다리면 풀리는 오류가 아니다. 다시 켜 봐야 같은 자리를
          // 돌며 같은 말만 반복한다 — 실제로 그렇게 됐다. 두 번이면 접고 간다.
          g.netErrors += 1;
          g.error = '이 기기에서 바깥 인터넷에 닿지 못합니다';
          emit(true);
          if (g.netErrors >= 2) giveUp();
          return;
        }
        g.error = '받아쓰기 오류: ' + kind;
        emit(true);
      };

      rec.onend = function () {
        var lived = Date.now() - g.startedAt;
        g.running = false;
        g.rec = null;
        clearFlush();
        // 켜자마자 끝나는 일이 이어지면, 듣는 척만 하는 상태다.
        // 한 번이라도 알아들은 적이 있으면 그냥 끊긴 것이므로 세지 않는다.
        if (lived < DEAD_START_MS && !g.heardAnything) {
          g.deadStarts += 1;
          if (g.deadStarts >= DEAD_STARTS) {
            g.error = '이 브라우저에서는 실시간 받아쓰기가 이어지지 않습니다';
            emit(true);
            giveUp();
            return;
          }
        }
        if (g.on && !g.paused && !g.busy) schedule();
        emit(true);
      };

      try {
        rec.start();
        g.rec = rec;
        g.running = true;
        g.startedAt = Date.now();
        g.error = '';
        g.backoff = RESTART_MS;
      } catch (e) {
        // 이미 돌고 있을 때 start() 를 부르면 던진다. 조금 뒤에 다시.
        g.running = false;
        g.deadStarts += 1;
        if (g.deadStarts >= DEAD_STARTS) { giveUp(); return; }
        schedule();
      }
      emit(true);
    }

    function schedule() {
      if (g.timer) return;
      var wait = g.backoff;
      g.backoff = Math.min(g.backoff * 2, RESTART_MAX_MS);
      g.timer = setTimeout(function () {
        g.timer = null;
        startRec();
      }, wait);
    }

    // **마이크를 정말로 놓을 때까지 기다릴 수 있게** 약속을 돌려준다.
    //
    // 이게 없어서 사고가 났다: 눌러 말하기가 시작되기 전에 pause() 를 부르긴
    // 했는데, abort() 는 즉시 끝나지 않는다. 받아쓰기가 아직 마이크를 쥔 채로
    // getUserMedia 가 열리면 **소리가 비어 있는 녹음**이 만들어진다.
    // 그러면 게이트웨이도 빈 글을 주고 집 안 whisper 는 무음에서 나오는
    // "감사합니다"를 적어서, 두 엔진이 똑같이 고장 난 것처럼 보인다.
    function stopRec() {
      if (g.timer) { clearTimeout(g.timer); g.timer = null; }
      clearFlush();
      var rec = g.rec;
      g.rec = null;
      g.running = false;
      g.interim = '';
      if (!rec) return Promise.resolve();
      rec.onresult = null;
      rec.onerror = null;
      return new Promise(function (resolve) {
        var settled = false;
        var finish = function () { if (!settled) { settled = true; resolve(); } };
        rec.onend = finish;
        // 끝났다는 신호가 안 와도 영원히 붙잡고 있지는 않는다.
        setTimeout(finish, 600);
        // abort 는 그때까지 모은 것을 버리고 즉시 끊는다. stop 은 마지막 결과를
        // 한 번 더 뱉으므로, 답을 말하려는 참에 자기 말이 또 들어온다.
        try { rec.abort(); } catch (e) {
          try { rec.stop(); } catch (e2) { finish(); }
        }
      });
    }

    var gaveUp = false;
    function giveUp() {
      if (gaveUp) return;
      gaveUp = true;
      g.on = false;
      stopRec();
      // 듣는 척하며 아무것도 못 듣는 것보다, 느려도 들리는 쪽이 낫다.
      onDead(g.error || '실시간 받아쓰기를 쓸 수 없습니다');
    }

    function deliver(text) {
      if (g.busy) return;
      g.busy = true;
      g.interim = '';
      stopRec();              // 답하는 동안 자기 목소리를 듣지 않게 끊는다
      emit(true);
      var r;
      try {
        r = onText(text);
      } catch (e) {
        r = null;
      }
      var done = function () {
        g.busy = false;
        g.backoff = RESTART_MS;
        if (g.on && !g.paused) startRec();
        emit(true);
      };
      if (r && typeof r.then === 'function') r.catch(function () {}).then(done);
      else done();
    }

    return {
      get on() { return g.on; },
      get info() {
        return { speech: true, listening: g.running, interim: g.interim, error: g.error };
      },

      // 오디오 게이트와 같은 모양으로 맞춘다 — 부르는 쪽이 둘을 구별하지 않아도 되게.
      async start() {
        if (!SR) throw new Error('이 브라우저는 실시간 받아쓰기를 지원하지 않습니다');
        if (g.on) return;
        gaveUp = false;
        g.on = true;
        g.paused = false;
        g.busy = false;
        g.error = '';
        g.deadStarts = 0;
        g.netErrors = 0;
        g.heardAnything = false;
        g.backoff = RESTART_MS;
        startRec();
      },

      stop() {
        g.on = false;
        g.paused = false;
        g.busy = false;
        stopRec();
        emit(true);
      },

      // 약속을 돌려준다. 부르는 쪽은 이걸 기다린 뒤에 녹음을 시작해야 한다.
      // 크롬이 마이크를 완전히 놓는 데 신호 뒤로도 잠깐이 더 걸려서,
      // 조금 더 쉬었다가 돌려준다.
      pause() {
        g.paused = true;
        var p = stopRec();
        emit(true);
        return p.then(function () {
          return new Promise(function (ok) { setTimeout(ok, 120); });
        });
      },
      resume() {
        g.paused = false;
        if (g.on) startRec();
      },

      // 오디오 게이트에만 뜻이 있는 동작. 모양을 맞추려고 둔다.
      recalibrate() {},
    };
  };

  window.createSpeechGate.supported = function () {
    // 보안 컨텍스트가 아니면 마이크 자체가 열리지 않는다.
    if (!SR || !window.isSecureContext) return false;
    // 부스에서 코드를 못 고칠 때 쓰는 탈출구.
    try {
      if (localStorage.getItem('hosSpeechOff') === '1') return false;
    } catch (e) {}
    return true;
  };

  // ── 두 길을 하나로 ───────────────────────────────────────────────
  //
  // 부르는 쪽이 "지금 어느 길인가"를 신경 쓰지 않아도 되게 감싼다.
  // 실시간 받아쓰기로 시작하고, 그 길이 막히면 **듣는 도중에도** 예전 길로
  // 갈아탄다. 아이폰에서 조용히 먹통이 되는 것이 가장 나쁜 결말이라서다.
  //
  // onText(text)             실시간 받아쓰기가 알아들은 말
  // onSegment(audio, rate)   예전 길이 잘라낸 소리 덩어리
  // onLevel(d)               둘 다 쓴다. d.speech 로 어느 쪽인지 구별한다.
  // onModeChange(mode, why)  길이 바뀌었을 때(화면에 알리라고)
  window.createVoiceGate = function (opts) {
    opts = opts || {};
    var mode = window.createSpeechGate.supported() ? 'speech' : 'audio';
    var inner = null;
    var wantOn = false;

    function build() {
      if (mode === 'speech') {
        return window.createSpeechGate({
          onText: opts.onText,
          onLevel: opts.onLevel,
          onDead: function (why) { fallBack(why); },
        });
      }
      return window.createWakeGate({
        onSegment: opts.onSegment,
        onLevel: opts.onLevel,
      });
    }

    function fallBack(why) {
      if (mode === 'audio') return;
      mode = 'audio';
      try { inner && inner.stop(); } catch (e) {}
      inner = build();
      if (opts.onModeChange) opts.onModeChange(mode, why);
      if (wantOn) {
        // 예전 길은 마이크 권한이 필요하다. 실패하면 꺼진 채로 둔다 —
        // 되는 척하지 않는다.
        inner.start().catch(function (e) {
          if (opts.onModeChange) opts.onModeChange('off', e && e.message);
        });
      }
    }

    // 브라우저 받아쓰기가 **들을 수 있는 상태인지** 먼저 확인한다.
    //
    // 실시간 받아쓰기는 브라우저가 고른 마이크를 쓰고, 페이지는 그걸 바꿀 수 없다.
    // 그래서 브라우저 기본 마이크가 가상 장치(무음)로 잡혀 있으면 — 실제로
    // 그랬다 — 이름을 불러도 영영 아무 일도 일어나지 않는다. 화면에는 '듣는 중'
    // 이라고 떠 있으니 더 나쁘다.
    //
    // 디지털 무음은 표본이 전부 정확히 0이다. 진짜 마이크는 아무리 조용해도
    // 0이 아닌 값이 섞인다. 그 차이로 가른다.
    async function browserMicCanHear() {
      var stream = null, ctx = null;
      try {
        // 일부러 deviceId 를 주지 않는다 — 받아쓰기가 쓸 **그 장치**를 봐야 한다.
        stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        ctx = new (window.AudioContext || window.webkitAudioContext)();
        var an = ctx.createAnalyser();
        an.fftSize = 2048;
        ctx.createMediaStreamSource(stream).connect(an);
        var buf = new Float32Array(an.fftSize);
        for (var i = 0; i < 14; i++) {
          await new Promise(function (r) { setTimeout(r, 50); });
          an.getFloatTimeDomainData(buf);
          for (var j = 0; j < buf.length; j++) if (buf[j] !== 0) return true;
        }
        return false;
      } catch (e) {
        // 확인하지 못했으면 막지 않는다. 되는 것을 못 쓰게 하는 쪽이 더 나쁘다.
        return true;
      } finally {
        if (stream) stream.getTracks().forEach(function (t) { t.stop(); });
        if (ctx) try { ctx.close(); } catch (e) {}
      }
    }

    inner = build();

    return {
      get on() { return inner.on; },
      get mode() { return mode; },
      get info() { return inner.info; },
      async start() {
        if (mode === 'speech' && !(await browserMicCanHear())) {
          // 길만 바꾸고 시작은 아래에서 한 번만 한다.
          mode = 'audio';
          inner = build();
          if (opts.onModeChange) {
            opts.onModeChange(mode, '브라우저가 쓰는 마이크에서 소리가 들어오지 않습니다');
          }
        }
        wantOn = true;
        return inner.start();
      },
      stop() { wantOn = false; inner.stop(); },
      // 약속을 그대로 흘려보낸다. 예전 게이트는 아무것도 안 돌려주는데,
      // await 로 받으면 그냥 지나가므로 부르는 쪽은 둘을 구별하지 않아도 된다.
      pause() { return inner.pause(); },
      resume() { inner.resume(); },
      recalibrate() { inner.recalibrate(); },
    };
  };

  // 콘솔에서 바로 끄고 켤 수 있게. 전시장에서 실시간 받아쓰기가 말썽이면
  // 이걸 끄고 새로고침하면 예전 길(서버 받아쓰기)로 돌아간다.
  window.setSpeechGate = function (onoff) {
    try {
      if (onoff) localStorage.removeItem('hosSpeechOff');
      else localStorage.setItem('hosSpeechOff', '1');
    } catch (e) {}
    return '새로고침하면 적용됩니다.';
  };
})();

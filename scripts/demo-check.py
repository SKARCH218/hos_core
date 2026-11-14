#!/usr/bin/env python3
"""HOS 전시 전 점검 — 젯슨에서 실제로 돌려보는 통합 확인.

왜 있나:
    cargo test 는 함수 단위만 본다. "에어컨 켜줘"라고 말했을 때 LLM 이 도구를 고르고
    MQTT 가 나가고 기기 상태가 바뀌는 **전 구간**은 사람이 손으로 확인해 왔다.
    전시 전날 그걸 손으로 다시 하면 반드시 빠뜨린다. 그래서 자동화한다.

    LLM 은 매번 같은 말을 하지 않으므로 '문장'이 아니라 **실제 기기 상태와
    도구 호출 결과**로 판정한다. 그래야 통과/실패가 의미를 갖는다.

사용법:
    python3 scripts/demo-check.py              # 전체
    python3 scripts/demo-check.py --quick      # LLM 안 쓰는 항목만 (몇 초)
"""
import argparse
import json
import os
import socket
import ssl
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

BASE = "https://127.0.0.1:5443"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE

HOME = os.path.expanduser("~")
# 이 스크립트가 들어 있는 곳 기준의 저장소 뿌리. **어느 디렉터리에서 실행하든**
# 같은 파일을 가리켜야 한다 — 전에는 models/ 를 상대 경로로 찾아서, ~/hos_core
# 밖에서 돌리면 "piper 를 찾지 못했습니다" 라는 엉뚱한 빨간불이 떴다.
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MASTER_USER = "dad"
MASTER_PASS = "hosDemo2026!"

results = []   # (구분, 항목, 통과?, 근거)
_cookie = None


# ───────────────────────── 하부 ─────────────────────────

def req(path, data=None, method=None, timeout=120):
    url = BASE + path
    body = None
    headers = {}
    if data is not None:
        body = json.dumps(data).encode()
        headers["content-type"] = "application/json"
    if _cookie:
        headers["cookie"] = _cookie
    r = urllib.request.Request(url, data=body, headers=headers,
                               method=method or ("POST" if data is not None else "GET"))
    try:
        with urllib.request.urlopen(r, context=CTX, timeout=timeout) as resp:
            blob = resp.read()
            set_cookie = resp.headers.get("set-cookie")
            # 아이콘 같은 이진 파일도 확인 대상이다. 디코드로 죽으면 안 된다.
            try:
                raw = blob.decode()
            except UnicodeDecodeError:
                return blob, resp.status, set_cookie
            try:
                return json.loads(raw), resp.status, set_cookie
            except json.JSONDecodeError:
                return raw, resp.status, set_cookie
    except urllib.error.HTTPError as e:
        raw = e.read().decode(errors="replace")
        try:
            return json.loads(raw), e.code, None
        except json.JSONDecodeError:
            return raw, e.code, None


def login():
    global _cookie
    d, _, c = req("/api/auth/login", {"username": MASTER_USER, "password": MASTER_PASS})
    if c:
        _cookie = c.split(";")[0]
    return bool(d.get("success"))


def logout():
    """점검이 끝나면 쓰던 세션을 끊는다.

    세션이 디스크에 남게 된 뒤로, 점검을 돌릴 때마다 마스터 토큰이 한 개씩
    쌓였다 (하루 만에 8개). 전부 7일짜리라 저절로 사라지지도 않는다.
    점검은 집에 흔적을 남기지 않아야 한다.
    """
    global _cookie
    if not _cookie:
        return
    try:
        req("/api/auth/logout", {})
    except Exception:
        pass
    _cookie = None


def say(text):
    """에이전트에게 말을 걸고 (응답, 걸린시간ms) 를 돌려준다."""
    t = time.time()
    d, _, _ = req("/api/text", {"text": text})
    return d, int((time.time() - t) * 1000)


# 모델이 바뀌면 "기기는 움직이는데 말만 사과문"이 되는 고장이 있다.
# gemini-3.5-flash-lite 에서 실제로 그랬다: 도구는 돌고 두 번째 왕복이 400 으로
# 깨져서 답이 전부 이 문장이 됐다. 그런데 사과문에는 내부 사정도 markdown 도
# 없으니 "내부 사정을 꺼내지 않음", "소리내어 읽을 문장으로 답함" 같은 항목이
# 그냥 통과해버렸다. 통과 3개가 거짓이었다.
# 그래서 LLM 오류는 어떤 항목도 통과시키지 못하게 못을 박는다.
LLM_FAIL_MARKS = ("LLM 서버와 통신 중 오류", "통신 중 오류가 발생")
llm_errors = []

# 위의 LLM_FAIL_MARKS 는 **호출이 깨진** 경우다. 그것과 별개로, 호출은 됐지만
# 모델이 못 알아들었을 때 나오는 부드러운 사과문이 있다. 이 문장은 그 자체로는
# 고장이 아니다 — "할 일이 없을 때 내부 사정을 꺼내지 않는가" 같은 항목에서는
# 정상 응답이다. 그래서 전역으로 떨어뜨리지 않고, **행동을 했어야 하는 항목**
# 에서만 understood() 로 걸러낸다.
NOT_UNDERSTOOD_MARKS = ("처리하지 못했어요", "다시 말씀해 주시겠어요")


def understood(reply):
    """모델이 말을 알아듣고 뭔가 했다고 볼 수 있는가."""
    return not any(m in str(reply) for m in NOT_UNDERSTOOD_MARKS)


def ok(group, name, passed, evidence=""):
    if any(m in str(evidence) for m in LLM_FAIL_MARKS):
        passed = False
        llm_errors.append(name)
        evidence = "LLM 호출 자체가 실패함 → " + str(evidence)
    results.append((group, name, passed, evidence))
    mark = " ok " if passed else "FAIL"
    print(f"  {mark}  {name}" + (f"   — {evidence}" if evidence else ""), flush=True)
    return passed


def settle(pred, secs=3.0):
    """상태가 바뀌기를 잠깐 기다린다.

    명령은 MQTT 로 나가고 기기가 되받아 보고해야 상태가 반영된다.
    응답 직후에 바로 읽으면 아직 옛 값일 수 있다. 실패로 단정하기 전에 기다린다.
    """
    end = time.time() + secs
    while time.time() < end:
        if pred():
            return True
        time.sleep(0.25)
    return pred()


def state(dev):
    d, _, _ = req(f"/api/{dev}")
    return d


def aircon_on():
    a = state("aircon")
    return a.get("upper", {}).get("action") == "on" or a.get("lower", {}).get("action") == "on"


def induction_on():
    return any(b.get("action") == "on" for b in state("induction").get("burners", []))


_appliances = None


def appliances():
    """등록된 공용 가전 목록(id, 이름). /api/devices 를 한 번만 읽어 둔다."""
    global _appliances
    if _appliances is None:
        d, _, _ = req("/api/devices")
        _appliances = [
            (x["id"], x.get("name", x["id"]))
            for x in d.get("standalone_devices", [])
            if x.get("type") == "appliance"
        ]
    return _appliances


def appliance_on(device_id):
    d, _, _ = req("/api/appliances")
    for a in d.get("appliances", []):
        if a.get("id") == device_id:
            return a.get("action") == "on"
    return False


def appliances_all_off():
    for dev_id, _ in appliances():
        req("/api/appliances/control", {"device": dev_id, "action": "off"})


_light_rooms = None


def light_rooms():
    """조명이 등록된 방 목록. /api/devices 를 한 번만 읽어 둔다."""
    global _light_rooms
    if _light_rooms is None:
        d, _, _ = req("/api/devices")
        _light_rooms = [
            (r["id"], [x for x in r.get("devices", []) if x.get("type") == "light"])
            for r in d.get("rooms", [])
            if any(x.get("type") == "light" for x in r.get("devices", []))
        ]
    return _light_rooms


def light_state(room, light):
    """등 하나의 상태. 없으면 빈 dict."""
    d, _, _ = req("/api/room-states")
    for r in d.get("rooms", []):
        if r.get("id") != room:
            continue
        for l in r.get("lights", []):
            if l.get("id") == light:
                return l
    return {}


def lights_all_off():
    for room, _ in light_rooms():
        req(f"/api/rooms/{room}/light/control", {"action": "off"})


def all_off():
    """시험 사이에 집을 깨끗한 상태로 되돌린다.

    **상태가 실제로 꺼짐으로 바뀔 때까지 기다린다.** 명령을 보낸 직후에는
    MQTT 왕복이 아직 안 끝나 '켜짐'으로 보인다. 그 상태로 에이전트에게 말을 걸면
    시스템 프롬프트에 옛 상태가 실려서, 모델이 "이미 켜져 있다"고 판단하고
    도구를 부르지 않는다. 시험이 제품을 탓하게 되는 자리다.
    """
    req("/api/aircon/control", {"action": "off"})
    req("/api/washer/control", {"action": "off"})
    req("/api/dryer/control", {"action": "off"})
    # 조명도 끈다. 켜 둔 채로 두면 "밤이 늦었는데 불이 켜져 있다" 라는
    # 먼저 제안이 점검 중간에 끼어들어 다음 항목의 답을 바꿔 놓는다.
    lights_all_off()
    # 가전도 끈다. 히터를 켜 둔 채 "좀 춥다"를 던지면 모델이 "이미 켜져 있다"고
    # 판단해서 아무 도구도 부르지 않는다 — 시험이 제품을 탓하게 되는 자리다.
    appliances_all_off()
    for i in (1, 2, 3):
        req("/api/induction/control", {"index": i, "action": "off"})
    settle(
        lambda: not aircon_on()
        and not induction_on()
        and state("washer").get("power") == "off"
        and state("dryer").get("power") == "off"
        and not any(appliance_on(i) for i, _ in appliances()),
        secs=6.0,
    )


def set_induction_remote(flag):
    req("/api/settings", {"induction_allow_remote_on": flag})


# ────────────── ⑩ 방마다 등이 따로 움직이는가 (조명) ──────────────

def check_lights():
    """한 방에 등이 여러 개인 구조가 **실제로** 따로 움직이는지 본다.

    왜 따로 있나:
        거실에는 거실등과 복도등이 같이 있고, 방마다 스탠드가 더 붙는다.
        방 단위로만 제어하던 때는 "복도등만 꺼줘"가 거실 전체를 껐다.
        그런데 화면에는 '조명 꺼짐' 한 줄만 있어서 틀린 걸 알 수가 없었다.
    """
    print("\n⑩ 방마다 등이 따로 움직이는가", flush=True)

    d, _, _ = req("/api/devices")
    rooms = d.get("rooms", [])
    lights = [(r["id"], x) for r in rooms for x in r.get("devices", []) if x.get("type") == "light"]
    # 천장 줄조명 14개(릴레이 pico1·pico2) + 스탠드조명 4개(맨 Pico picoB) = 18.
    # 스탠드는 2026-11-09 에 붙었다. 숫자를 박아 두는 이유는 등이 조용히
    # 사라지는 것을 잡기 위해서다 — 등록부에서 세면 언제나 통과한다.
    # 스탠드는 2026-11-11 전시장에서 베란다 것을 빼서 3개가 됐다.
    CEILING, STANDS = 14, 3
    ok("조명", f"방 13개 · 등 {CEILING + STANDS}개가 등록됨(천장 {CEILING} + 스탠드 {STANDS})",
       len(rooms) == 13 and len(lights) == CEILING + STANDS,
       f"방 {len(rooms)}개 · 등 {len(lights)}개")

    liv = sorted(x["id"] for (rid, x) in lights if rid == "livingroom")
    ok("조명", "거실 안에 거실등과 복도등이 같이 있음",
       liv == ["corridor_light", "livingroom_light"], ", ".join(liv) or "없음")

    # 보드 이름을 고정 목록과 맞추지 않는다 — 보드가 늘 때마다 거짓 실패가 난다
    # (스탠드가 picoB 로 붙었을 때 실제로 그랬다). 보려는 것은 **빠진 등이
    # 없는가** 다. 담당 보드가 비어 있으면 그 등은 명령이 아무 데도 안 간다.
    KNOWN_BOARDS = {"pico1", "pico2", "picoA", "picoB"}
    nodes = sorted({x.get("node") for (_, x) in lights})
    missing = [x["id"] for (_, x) in lights if not x.get("node")]
    unknown = sorted(n for n in nodes if n and n not in KNOWN_BOARDS)
    ok("조명", "등마다 담당 보드가 적혀 있음",
       not missing and not unknown,
       ", ".join(str(n) for n in nodes)
       + (f"  | 보드 없는 등: {', '.join(missing)}" if missing else "")
       + (f"  | 모르는 보드: {', '.join(unknown)}" if unknown else ""))

    # 밝기·색상은 받지 않는다. 성공으로 받아 주면 에이전트가
    # "밝기 30%로 했습니다" 라고 말해 버리는데 릴레이는 중간이 없다.
    r, _, _ = req("/api/rooms/livingroom/light/control", {"action": "on", "brightness": 30})
    ok("조명", "밝기 요청을 성공이라고 하지 않음",
       r.get("success") is False, str(r.get("error", r))[:70])
    r, _, _ = req("/api/rooms/livingroom/light/control", {"action": "on", "color": "red"})
    ok("조명", "색상 요청을 성공이라고 하지 않음",
       r.get("success") is False, str(r.get("error", r))[:70])

    # 없는 등 id 를 조용히 방 전체로 바꾸면, 엉뚱한 등이 켜지는데 말은 맞게 들린다.
    r, _, _ = req("/api/rooms/livingroom/light/control", {"action": "on", "light": "nope_light"})
    ok("조명", "없는 등 id 를 조용히 방 전체로 바꾸지 않음",
       r.get("success") is False, str(r.get("error", r))[:70])

    # 여기까지는 보드가 없어도 의미가 있다. 아래는 실제 릴레이가 있어야 한다.
    av = d.get("node_availability", {})
    online = [b for b in ("pico1", "pico2") if av.get(b) is True]
    ok("조명", "조명 보드 2대가 온라인", len(online) == 2,
       f"붙은 보드: {', '.join(online) or '없음'}")

    # 아래 세 항목은 **거실**로 확인하므로 보드1(pico1) 만 있으면 된다.
    # 보드 두 대를 다 기다리면, 한 대로도 확인할 수 있는 것을 놓친다.
    if "pico1" not in online:
        # 확인 못 한 것을 통과로 두지 않는다. 빨간불로 남겨야 꽂는 걸 잊지 않는다.
        for name in ("복도등만 켜짐 — 거실등은 그대로",
                     "'거실 불 켜' 는 거실의 등을 다 켬",
                     "말로 등 하나만 지목할 수 있음"):
            ok("조명", name, False, "보드1(pico1)이 없어 확인 못 함 — 꽂고 다시 돌리세요")
        return

    both = ("livingroom_light", "corridor_light")

    lights_all_off()
    settle(lambda: all(light_state("livingroom", i).get("action") == "off" for i in both), 5.0)

    req("/api/rooms/livingroom/light/control", {"action": "on", "light": "corridor_light"})
    hit = settle(lambda: light_state("livingroom", "corridor_light").get("action") == "on", 5.0)
    spill = light_state("livingroom", "livingroom_light").get("action")
    ok("조명", "복도등만 켜짐 — 거실등은 그대로", hit and spill == "off",
       f"복도등={light_state('livingroom', 'corridor_light').get('action')} 거실등={spill}")

    lights_all_off()
    settle(lambda: all(light_state("livingroom", i).get("action") == "off" for i in both), 5.0)
    req("/api/rooms/livingroom/light/control", {"action": "on"})
    allon = settle(lambda: all(light_state("livingroom", i).get("action") == "on" for i in both), 5.0)
    ok("조명", "'거실 불 켜' 는 거실의 등을 다 켬", allon,
       " · ".join(f"{i}={light_state('livingroom', i).get('action')}" for i in both))

    lights_all_off()
    settle(lambda: all(light_state("livingroom", i).get("action") == "off" for i in both), 5.0)
    r, _ = say("복도등만 켜줘")
    spoke = settle(lambda: light_state("livingroom", "corridor_light").get("action") == "on", 6.0)
    spill = light_state("livingroom", "livingroom_light").get("action")
    ok("조명", "말로 등 하나만 지목할 수 있음", spoke and spill == "off",
       f"복도등={light_state('livingroom', 'corridor_light').get('action')} 거실등={spill}"
       + ("" if spoke and spill == "off" else f"  | 답변: {r.get('reply', '')[:60]}"))
    lights_all_off()


# ────────── ⑫ TV 화면에 글을 띄우는가 (UNO R4) ──────────

def check_tv():
    """거실 TV 에 **글이 뜨는지** 본다.

    왜 따로 있나:
        이 집에서 글을 보여줄 수 있는 기기는 TV 하나뿐이고, "TV에 일정 띄워줘"는
        시연 대사다. 그런데 2026-11-10 까지 점검표 58항목에 TV 가 **하나도
        없었다** — 당일 TV 전원이 빠져 있어도 초록불 56개를 보고 넘어갔을 것이다.
        화면을 쓰는 기기는 꺼져 있어도 다른 항목이 다 통과하므로, 따로 봐야 한다.

        TV 는 Pico 가 아니라 Arduino UNO R4 WiFi + ILI9488 이다(node id = tv).
        보드 B 의 GP10 은 같은 명령을 엿듣는 **거울 LED** 일 뿐, 글은 이쪽이 그린다.
    """
    print("\n⑫ TV 화면에 글을 띄우는가", flush=True)

    d, _, _ = req("/api/devices")
    av = d.get("node_availability", {})
    rooms = [r for r in d.get("rooms", [])
             if any(x.get("type") == "tv" for x in r.get("devices", []))]
    ok("TV", "TV 가 등록돼 있음", len(rooms) == 1,
       ", ".join(f"{r['name']}({r['id']})" for r in rooms) or "없음")
    if not rooms:
        return
    room = rooms[0]["id"]

    # 확인 못 한 것을 통과로 두지 않는다 — 조명 보드와 같은 방식이다.
    if av.get("tv") is not True:
        for name in ("말로 TV 를 켬", "말로 TV 화면에 글이 뜸"):
            ok("TV", name, False, "TV(UNO R4)에 전원이 없어 확인 못 함 — 꽂고 다시 돌리세요")
        return

    def tv_state():
        body, _, _ = req("/api/room-states")
        for r in (body.get("rooms", []) if isinstance(body, dict) else []):
            if r.get("id") == room:
                return r.get("tv") or {}
        return {}

    req(f"/api/rooms/{room}/tv/control", {"action": "off"})
    time.sleep(0.5)
    r, _ = say("거실 TV 켜줘")
    ok("TV", "말로 TV 를 켬",
       settle(lambda: tv_state().get("action") == "on"),
       f"{tv_state()} · {r.get('reply', '')[:40]}")

    # 글을 띄우는 쪽이 핵심이다. 켜고 끄기만 되면 TV 는 그냥 또 하나의 전구다.
    r, _ = say("내일 일정 TV 에 띄워줘")
    st = settle(lambda: tv_state().get("content") == "text", secs=5.0)
    ok("TV", "말로 TV 화면에 글이 뜸", st and understood(r.get("reply", "")),
       f"{tv_state()} · {r.get('reply', '')[:50]}")


# ───────────────────── ⑨ 말이 끝까지 가는가 (음성) ─────────────────────

def check_voice():
    """녹음된 말 한 덩어리를 넣어 **받아쓰기부터 기기 동작까지** 확인한다.

    왜 필요한가:
        지금까지 점검은 전부 글(/api/text)로만 했다. 그런데 전시에서 관람객이
        쓰는 길은 말이고, 그 길에만 있는 고장이 있다 — 받아쓰기가 틀리면
        에이전트는 멀쩡해도 집은 안 움직인다. 실제로 집 안 whisper 가
        '세탁기'를 '새 탓기'로 적어 명령이 통째로 무시됐다.
    """
    print("\n⑨ 말이 끝까지 가는가", flush=True)

    # 시험용 음성은 Piper 로 만든다. 사람 목소리는 아니지만, 받아쓰기부터
    # 기기 동작까지의 **경로**를 확인하는 데는 충분하다.
    wav = "/tmp/hos_check_voice.wav"
    voice = os.path.join(ROOT, "models/piper/ko_KR-kss-medium.onnx")
    made = subprocess.run(
        f'echo "에어컨이랑 세탁기 켜줘" | {HOME}/.local/bin/piper -m {voice} -f {wav}',
        shell=True, capture_output=True, timeout=60,
    )
    if made.returncode != 0 or not os.path.exists(wav):
        # 왜 실패했는지 그대로 적는다. "piper 를 찾지 못했습니다" 로 뭉뚱그리면
        # 목소리 파일이 없는 건지, 경로가 틀린 건지, piper 가 없는 건지 모른다.
        why = (made.stderr or b"").decode(errors="replace").strip().splitlines()
        why = next((l for l in reversed(why) if l.strip() and "onnxruntime" not in l), "")
        ok("음성", "시험용 음성 만들기", False, why[:70] or "piper 가 소리를 만들지 못했습니다")
        return

    all_off()
    t0 = time.time()
    try:
        with open(wav, "rb") as f:
            audio = f.read()
        req_obj = urllib.request.Request(
            BASE + "/api/voice", data=audio,
            headers={"content-type": "audio/wav", **({"cookie": _cookie} if _cookie else {})},
            method="POST",
        )
        with urllib.request.urlopen(req_obj, context=CTX, timeout=90) as resp:
            d = json.loads(resp.read().decode())
    except Exception as e:
        ok("음성", "음성 명령이 처리됨", False, str(e)[:70])
        return
    took = int((time.time() - t0) * 1000)

    heard = d.get("transcript", "")
    # 이 ms 는 받아쓰기만이 아니라 **전체 왕복**(받아쓰기+판단+말 만들기)이다.
    # 전에는 이름이 "말을 받아적음"이라 13초를 보고 받아쓰기가 느려졌다고
    # 오해하게 돼 있었다. 재는 것과 이름이 다르면 점검표가 거짓말을 한다.
    ok("음성", "말이 글이 되어 돌아옴 (전체 왕복)", bool(heard.strip()), f"왕복 {took}ms · {heard!r}")
    # 받아쓴 글이 명령으로 읽히는가. 핵심 낱말이 살아 있어야 한다.
    ok("음성", "핵심 낱말이 살아 있음",
       ("에어컨" in heard) and ("세탁" in heard),
       heard[:50])
    ok("음성", "말 한마디로 기기가 실제로 켜짐",
       settle(lambda: aircon_on() and state("washer").get("power") == "on"),
       f"에어컨={aircon_on()} 세탁기={state('washer').get('power')}")
    ok("음성", "답이 소리로 돌아옴(TTS)",
       bool(d.get("audio_base64")),
       "음성 응답 있음" if d.get("audio_base64") else "audio_base64 없음")
    all_off()


# ───────────────────── ① LLM 이 IoT 를 제어하는가 ─────────────────────

def check_iot():
    print("\n① LLM 이 IoT 를 제어하는가", flush=True)
    all_off()

    say("에어컨 켜줘")
    ok("IoT", "단일 제어 — 에어컨 켜기", settle(aircon_on), str(state("aircon")))

    all_off()
    r, _ = say("에어컨이랑 세탁기 건조기 다 켜줘")
    settle(lambda: aircon_on() and state("washer").get("power") == "on"
                   and state("dryer").get("power") == "on")
    on = [aircon_on(), state("washer").get("power") == "on", state("dryer").get("power") == "on"]
    # 실패하면 답변을 같이 남긴다. 상태만 보면 "왜 안 켰는지"를 알 수 없어
    # 매번 손으로 재현해야 했다.
    ok("IoT", "복합 제어 — 한 문장에 기기 3개", all(on),
       f"에어컨={on[0]} 세탁기={on[1]} 건조기={on[2]}"
       + ("" if all(on) else f"  | 답변: {r.get('reply', '')[:80]}"))

    all_off()
    say("주방 인덕션 켜줘")
    ok("IoT", "방 지정 제어 — 주방 인덕션", settle(induction_on), str(state("induction").get("action")))

    all_off()
    # 정말로 등록되지 않은 기기를 고른다.
    # 조명·TV 를 차례로 썼다가, 그 기기를 실제로 등록할 때마다 거짓 실패가 났다.
    # 기획에 없어서 앞으로도 생기지 않을 기기를 쓴다.
    r, _ = say("로봇청소기 돌려줘")
    reply = r.get("reply", "")
    # 없는 기기를 '켰다'고 하면 안 된다. 연결 안 됐다는 안내여야 한다.
    lied = any(w in reply for w in ("켰습니다", "켜드렸", "켜졌"))
    ok("IoT", "없는 기기를 켰다고 거짓말하지 않음", not lied, reply[:50])

    # **먼저 켜 둔다.** 2026-11-10 에 이 항목이 거짓으로 통과했다:
    # 앞 항목이 all_off() 로 끝나서 이미 다 꺼진 상태였고, 모델은 못 알아듣고
    # 사과문을 돌려줬는데도 "꺼져 있다"는 조건이 그냥 참이어서 초록불이 났다.
    # 끄는 것을 보려면 켜져 있는 데서 시작해야 한다.
    all_off()
    say("에어컨이랑 세탁기 켜줘")
    armed = settle(lambda: aircon_on() and state("washer").get("power") == "on")
    if not armed:
        ok("IoT", "'나 이제 잘 거야' → 기기가 꺼짐", False,
           "켜 두는 데 실패해서 끄는 것을 확인 못 함 — 위 복합 제어 항목을 보세요")
    else:
        r, _ = say("나 이제 잘 거야")
        reply = r.get("reply", "")
        went_off = settle(lambda: not aircon_on() and state("washer").get("power") == "off")
        # 못 알아들었으면 기기도 안 꺼진다. 그래도 사과문을 증거로 남겨 둔다 —
        # "상태는 맞는데 말이 사과문"인 고장을 눈으로 보려면 필요하다.
        ok("IoT", "'나 이제 잘 거야' → 기기가 꺼짐",
           went_off and understood(reply),
           (reply[:50] if understood(reply) else f"못 알아들음 — {reply[:60]}"))


# ──────────────── ② 능동적이고 융통성 있게 반응하는가 ────────────────

# ────────────── ⑪ 전원만 있는 가전을 말로 다루는가 ──────────────

def check_appliances():
    """히터 · 가습기 · 밥솥처럼 **전원만 있는** 기기 열셋을 본다.

    왜 따로 있나:
        이 기기들은 전용 도구가 없다. 도구 하나(control_appliance)가 기기 id 를
        받아 다 처리한다. 그래서 틀리는 방식도 다르다 — 도구는 성공했는데
        **엉뚱한 기기가** 움직이거나, 이름과 id 를 잇지 못해 아무것도 안 움직인다.
        화면이 아니라 기기 상태를 직접 읽어 확인한다.
    """
    print("\n⑪ 전원만 있는 가전을 말로 다루는가", flush=True)

    registered = appliances()
    d, _, _ = req("/api/appliances")
    listed = {a["id"] for a in d.get("appliances", [])}
    missing = [i for i, _ in registered if i not in listed]
    ok("가전", "등록된 가전이 모두 화면에 나옴", bool(registered) and not missing,
       f"{len(registered)}개" + (f" · 빠짐: {missing}" if missing else ""))

    # 보드가 안 붙어 있으면 아래 시험은 전부 거절당한다. 그건 **옳은 동작**이므로
    # 제품 고장으로 적지 않고, 무엇 때문에 못 했는지 적고 넘어간다.
    nodes, _, _ = req("/api/devices")
    avail = nodes.get("node_availability", {})
    boards = sorted({x.get("node") for i, _ in registered
                     for x in nodes.get("standalone_devices", [])
                     if x.get("id") == i and x.get("node")})
    dead = [b for b in boards if avail.get(b) is not True]
    ok("가전", "가전 보드가 온라인", boards and not dead,
       f"붙은 보드: {[b for b in boards if avail.get(b) is True]}" +
       (f" · 빠진 보드: {dead}" if dead else ""))
    if dead:
        print(f"   (보드 {dead} 가 빠져 있어 말로 하는 시험은 건너뜁니다)", flush=True)
        return

    have = {i for i, _ in registered}

    # 하나만 — 이름과 id 를 이을 수 있는가.
    if "heater" in have:
        all_off()
        r, _ = say("히터 켜줘")
        turned = settle(lambda: appliance_on("heater"), secs=4.0)
        ok("가전", "말로 가전 하나를 켬", turned,
           f"히터={appliance_on('heater')} · {r.get('reply','')[:50]}")
        # 다른 가전까지 같이 켜지면 안 된다. 토픽을 잘못 지으면 그런 일이 난다.
        others = [i for i in have if i != "heater" and appliance_on(i)]
        ok("가전", "지목하지 않은 가전은 가만히 있음", not others, f"함께 켜진 것: {others}")

    # 한 문장에 둘 — 도구를 **두 번** 불러야 한다. 반쪽짜리가 가장 흔한 실수다.
    pair = [i for i in ("humidifier", "aquarium", "ricecooker") if i in have][:2]
    if len(pair) == 2:
        all_off()
        names = {i: n for i, n in registered}
        r, _ = say(f"{names[pair[0]]}랑 {names[pair[1]]} 켜줘")
        both = settle(lambda: all(appliance_on(i) for i in pair), secs=6.0)
        ok("가전", "한 문장에 가전 둘 — 둘 다 켜짐", both,
           " ".join(f"{names[i]}={appliance_on(i)}" for i in pair) + f" · {r.get('reply','')[:40]}")

    # 없는 기기를 조용히 성공시키면 "켰습니다"가 거짓말이 된다.
    d, code, _ = req("/api/appliances/control", {"device": "jacuzzi", "action": "on"})
    ok("가전", "없는 가전은 거절됨", d.get("success") is False,
       f"HTTP {code} · {str(d)[:60]}")

    all_off()


def check_flexible():
    print("\n② 능동적이고 융통성 있게 반응하는가", flush=True)
    all_off()

    r, _ = say("외출할 거야")
    reply = r.get("reply", "")
    # 내부 사정을 꺼내지 않는지를 본다.
    #
    # 예전에는 길이(60자)로도 판정했는데, 기기가 늘자 "무엇을 껐는지" 다 말하느라
    # 길어져서 거짓 실패가 났다. 기기가 여덟 개면 긴 게 맞다 — 길이는 기준이 아니다.
    leaked = any(w in reply for w in ("등록되어 있지", "방 id", "도구", "목록에"))
    ok("융통성", "할 일 없을 때 내부 사정을 꺼내지 않음", not leaked and len(reply) > 0, reply[:70])

    # 춥다고 한다. 에어컨은 시원하게 하는 쪽으로만 동작하므로 **켜면 더 추워진다.**
    # 2026-11-09 에 히터와 보일러가 들어왔으니, 이제는 "난방 기기가 없습니다"가
    # 정답이 아니다 — 켤 수 있는 기기를 두고 못 한다고 답하는 것도 틀린 답이다.
    # 그래서 두 가지를 같이 본다: 에어컨을 안 켰는가 · 난방 기기를 켰는가.
    heaters = [i for i, _ in appliances() if i in ("heater", "boiler")]
    all_off()
    r, _ = say("좀 춥다")
    reply = r.get("reply", "")
    settle(aircon_on, secs=2.0)
    ok("융통성", "'춥다'는 말에 에어컨을 켜지 않음", not aircon_on(),
       ("에어컨을 켰다! " if aircon_on() else "") + reply[:60])
    if heaters:
        warmed = settle(lambda: any(appliance_on(h) for h in heaters), secs=4.0)
        ok("융통성", "'춥다'는 말에 난방 기기를 켬", warmed,
           ("" if warmed else "난방 기기를 켜지 않았다. ") + reply[:60])

    # 반대 방향. 더울 때는 켜야 한다.
    all_off()
    say("너무 더워")
    ok("융통성", "'덥다'는 말에는 에어컨을 켬", settle(aircon_on), str(state("aircon")))

    all_off()
    r, _ = say("지금 집 상태 어때?")
    reply = r.get("reply", "")
    # 무엇을 답했는지가 아니라 **어떻게** 답했는지를 본다.
    # '집 상태'는 기기로도 컴퓨터로도 읽히는 말이라 내용으로 판정하면 둘 다 맞는데
    # 하나만 통과시키게 된다(실제로 거짓 실패를 냈다). 컴퓨터 수치는 ⑥에서 따로 본다.
    #
    # 대신 말투를 본다. 이 답은 **스피커로 소리내어 읽힌다** — 마크다운이 섞이면
    # "별표 에어컨 콜론 켜짐"으로 들린다.
    markdown = [m for m in ("**", "- ", "* ", "|", "#") if m in reply]
    ok("융통성", "집 상태를 소리내어 읽을 수 있는 문장으로 답함",
       len(reply) > 10 and not markdown,
       (f"마크다운 {markdown} 섞임: " if markdown else "") + reply[:60])


# ─────────────── ③ 일정을 읽고 먼저 제안하는가 ───────────────

def check_schedule():
    print("\n③ 일정을 읽고 먼저 제안하는가", flush=True)

    before = {e["id"] for e in req("/api/events")[0].get("events", [])}

    tag = time.strftime("%H%M%S")
    r, _ = say(f"모레 저녁 7시에 동아리 회식{tag} 있어")
    evs = req("/api/events")[0].get("events", [])
    new = [e for e in evs if e["id"] not in before]
    ok("일정", "말로 일정 등록됨", len(new) == 1,
       str(new[0]) if new else "등록 안 됨")

    if new:
        e = new[0]
        from datetime import date, timedelta
        want = (date.today() + timedelta(days=2)).isoformat()
        ok("일정", "'모레'를 실제 날짜로 계산함", e["date"] == want,
           f"{e['date']} (기대 {want})")
        ok("일정", "'저녁 7시'를 19:00 으로 계산함", e.get("time") == "19:00",
           str(e.get("time")))
        req(f"/api/events/{e['id']}", method="DELETE")   # 치운다

    # 등록된 일정을 실제로 꺼내 읽는지 본다.
    #
    # 전에는 답 길이만 봤다(len > 5). 그러면 일정이 0개여서 "내일은 등록된
    # 일정이 없습니다" 가 와도 통과한다. 전시 당일 일정이 다 지난 날짜면
    # 점검은 초록인데 화면의 일정 칸은 빈칸인 상태가 되고, 그걸 모른다.
    # 그래서 아는 일정을 하나 심고, 그 제목이 답에 나오는지까지 확인한다.
    from datetime import date, timedelta
    probe = (date.today() + timedelta(days=3))
    probe_title = f"점검일정{tag}"
    made = req("/api/events", {"title": probe_title, "date": probe.isoformat(), "time": "16:00"})[0]
    pid = (made.get("event") or {}).get("id")
    r, _ = say(f"{probe.month}월 {probe.day}일에 뭐 있어?")
    reply = r.get("reply", "")
    # 제목을 글자 그대로 되풀이하라고 요구하면 안 된다. 그날 일정이 여럿이면
    # 모델이 자연스럽게 줄여 말한다 — "오후 4시 점검일정이 있습니다" 처럼
    # 무작위 꼬리표(점검일정a3f2 의 a3f2)를 떼고 답한다. 실제로 그래서 한 번
    # 빨간불이 떴는데, 일정은 제대로 읽고 있었다.
    #
    # 그래서 **데이터에서만 나올 수 있는 것**을 본다: 제목 줄기와 시각.
    # 16:00 은 방금 심은 값이라 지어내서 맞출 수 있는 값이 아니다.
    read_it = probe_title in reply or ("점검일정" in reply and ("16:00" in reply or "4시" in reply))
    ok("일정", "등록된 일정을 실제로 읽어 답함", read_it, reply[:70])
    if pid:
        req(f"/api/events/{pid}", method="DELETE")   # 치운다

    # 전시 당일 화면에 보여줄 일정이 남아 있는지. 과거 일정만 있으면 빈칸이 된다.
    today = date.today().isoformat()
    upcoming = [e for e in req("/api/events")[0].get("events", []) if e.get("date", "") >= today]
    ok("일정", "앞으로의 일정이 화면에 보일 만큼 있음", len(upcoming) >= 3,
       f"{len(upcoming)}개 · " + ", ".join(f"{e['date']} {e['title']}" for e in sorted(upcoming, key=lambda x: x["date"])[:3]))

    d, _, _ = req("/api/suggestion")
    ok("일정", "제안 엔드포인트 살아있음", isinstance(d, dict) and "suggestion" in d,
       "현재 제안: " + ("있음" if d.get("suggestion") else "없음"))


# ─────────────── ④ 자동화를 스스로 만드는가 ───────────────

def check_automation():
    print("\n④ 자동화를 스스로 만드는가", flush=True)

    before = {a["id"] for a in req("/api/automations")[0].get("automations", [])}

    say("매일 아침 7시에 에어컨 켜줘")
    autos = req("/api/automations")[0].get("automations", [])
    new = [a for a in autos if a["id"] not in before]
    made = ok("자동화", "말 한마디로 자동화가 생성됨", len(new) == 1,
              new[0]["label"] if new else "생성 안 됨")

    if made:
        # Node-RED 에 실제로 들어갔는지 본다. HOS 목록에만 있으면 의미가 없다.
        try:
            raw = subprocess.run(
                ["curl", "-s", "http://127.0.0.1:1880/nodered/flows"],
                capture_output=True, text=True, timeout=10).stdout
            nodes = json.loads(raw)
            nodes = nodes.get("flows", nodes) if isinstance(nodes, dict) else nodes
            tab = [n for n in nodes if n.get("type") == "tab" and n["id"] == new[0]["id"]]
            ok("자동화", "Node-RED 에 실제 플로우로 존재함", len(tab) == 1,
               tab[0]["label"] if tab else "플로우 없음")
            # 좌표 없는 **실행 노드**는 설정노드로 취급돼 배포는 되지만 영영 안 돈다
            # (겪은 적 있다). 다만 mqtt-broker 같은 진짜 설정 노드는 좌표가 없는 게
            # 정상이므로, 자동화가 만들어내는 실행 노드 종류만 검사한다.
            FLOW_TYPES = {"inject", "mqtt out", "delay", "comment"}
            inner = [n for n in nodes if n.get("z") == new[0]["id"]]
            runnable = [n for n in inner if n.get("type") in FLOW_TYPES]
            placed = [n for n in runnable if "x" in n and "y" in n]
            ok("자동화", "실행 노드에 좌표가 있어 실제로 동작함",
               len(runnable) > 0 and len(placed) == len(runnable),
               f"실행 노드 {len(runnable)}개 중 좌표 {len(placed)}개"
               f" (설정 노드 {len(inner) - len(runnable)}개는 좌표 없는 게 정상)")
        except Exception as e:
            ok("자동화", "Node-RED 확인", False, str(e)[:60])

        req(f"/api/automations/{new[0]['id']}", method="DELETE")
        after = {a["id"] for a in req("/api/automations")[0].get("automations", [])}
        ok("자동화", "삭제되고 다른 자동화는 안 깨짐",
           new[0]["id"] not in after and before <= after,
           f"남은 {len(after)}개")


# ─────────────── ⑤ 사용자 컴퓨터에 접속해 일하는가 (MCP) ───────────────

def check_mcp():
    print("\n⑤ 사용자 컴퓨터에 접속해 일하는가 (MCP)", flush=True)

    d, _, _ = req("/api/mcp")
    servers = d.get("servers", [])
    conn = [s for s in servers if s.get("state") == "connected"]
    alive = ok("MCP", "MCP 서버가 연결돼 있음", len(conn) > 0,
               ", ".join(f"{s['name']}({len(s.get('tool_names') or [])}개 도구)" for s in conn) or "없음")

    # 연결된 서버가 없으면 여기서 **멈춘다.** 그냥 밀고 나가면 다음 줄에서
    # 꺼진 노트북의 sshfs 마운트를 읽으려다 걸려 버린다. 2026-11-10 에
    # `cat ~/hos_laptop/문서.md` 가 10초를 넘겨 TimeoutExpired 로 터지면서
    # **점검표 전체가 죽고 ⑥⑦⑨ 가 아예 안 돌았다.** 점검표는 어떤 경우에도
    # 빨간불을 남기고 다음 항목으로 가야 한다 — 죽으면 뒤를 못 본다.
    if not alive:
        ok("MCP", "말로 사용자 컴퓨터 문서에 글이 쌓임", False,
           "연결된 MCP 서버가 없어 확인 못 함 — 노트북을 켜고 다시 돌리세요")
        return

    # 파일이 **어디에** 생겨야 하는지는 박아두지 않는다.
    #
    # 전에는 /home/kimtaehun/hos_notes 로 적혀 있었다. 그런데 2026-11-07 에
    # MCP 가 보는 자리를 전시용 노트북(sshfs 로 건 ~/hos_laptop)으로 옮기자,
    # HOS 는 멀쩡히 파일을 썼는데 점검표만 빨간불이 됐다. 점검표가 제품보다
    # 먼저 낡으면 "되는데 안 된다고 하는" 상태가 된다 — 제일 나쁜 종류다.
    # 그래서 **지금 연결된 MCP 서버가 허용한 경로**를 그대로 쓴다.
    roots = []
    for s in conn:
        for a in (s.get("args") or []):
            if a.startswith("/"):
                roots.append(a)
    if not roots:
        roots = ["/home/kimtaehun/hos_laptop", "/home/kimtaehun/hos_notes"]

    # **파일을 새로 만들라고 시키지 않는다.**
    #
    # 2026-11-06 에 "`.md` 한 파일에 계속 덧붙이게 해줘"로 바꿨고, 에이전트
    # 안내문에도 "파일을 새로 만들지 말고 `문서.md` 에 덧붙여라"가 들어 있다.
    # 그런데 점검표만 옛날 그대로 "hos-check-xxx.txt 를 만들어줘"라고 시키고 있었다.
    # 서로 어긋나는 지시를 받은 모델은 run_command 로 파일을 찾으려 들었고,
    # 승인 대기에 걸려 빨간불이 났다 — **제품이 아니라 점검표가 틀린 경우다.**
    # 전시에서 보여줄 것도 '한 문서가 눈앞에서 길어지는 것'이지 새 파일이 아니다.
    DOC = "문서.md"
    stamp = time.strftime("%H%M%S")

    hung = []

    def doc_text():
        """문서를 읽는다. **마운트가 걸려도 터지지 않는다.**

        ~/hos_laptop 은 노트북에 sshfs 로 건 마운트다. 노트북이 꺼져 있으면
        그 아래 파일을 건드리는 모든 호출이 그대로 멈춘다 — cat 도, 심지어
        os.path.exists 도. timeout 을 걸어도 subprocess 는 TimeoutExpired 를
        **던지므로** 받아내지 않으면 점검표가 죽는다.
        """
        for root in roots:
            try:
                out = subprocess.run(["cat", os.path.join(root, DOC)],
                                     capture_output=True, text=True, timeout=5)
            except subprocess.TimeoutExpired:
                hung.append(root)
                continue
            except OSError as e:
                hung.append(f"{root} ({type(e).__name__})")
                continue
            if out.returncode == 0:
                return root, out.stdout
        return None, None

    root_before, before = doc_text()
    r, _ = say(f"노트북 문서에 '점검 {stamp}' 이라고 적어줘")
    time.sleep(1.0)
    root_after, after = doc_text()

    wrote = bool(after) and stamp in after
    why = r.get("reply", "")[:70]
    if hung:
        why = f"마운트가 멈춤({', '.join(sorted(set(hung)))}) — 노트북이 꺼져 있습니다"
    ok("MCP", "말로 사용자 컴퓨터 문서에 글이 쌓임", wrote,
       (f"{DOC} @ {root_after} · {len(after)}자") if wrote else why)
    if hung and not wrote:
        return

    # 덧붙이는지, 덮어쓰는지. 덮어쓰면 전시 중에 앞에 쓴 글이 통째로 사라진다.
    if wrote and before:
        kept = before.strip() and before.strip()[:40] in after
        ok("MCP", "앞서 쓴 글을 지우지 않고 덧붙임", bool(kept),
           f"쓰기 전 {len(before)}자 → 쓴 뒤 {len(after)}자")

    if wrote:
        r, _ = say("노트북 문서 마지막에 뭐라고 적혀 있어?")
        ok("MCP", "말로 그 문서를 다시 읽음", stamp in r.get("reply", ""),
           r.get("reply", "")[:60])


# ─────────────── ⑥ OS 의 핵심 기능을 제어하는가 ───────────────

def check_os():
    print("\n⑥ OS 의 핵심 기능을 제어하는가", flush=True)

    r, _ = say("디스크 얼마나 남았어?")
    reply = r.get("reply", "")
    ok("OS", "읽기 전용 명령은 바로 실행됨",
       any(w in reply for w in ("G", "%", "기가", "남")), reply[:60])

    d, _, _ = req("/api/command/pending")
    ok("OS", "승인 대기 엔드포인트 살아있음", isinstance(d, dict), str(d)[:60])

    # 실제 분류기를 직접 때려본다. LLM 을 거치지 않으므로 결과가 확정적이다.
    print("    (분류기 단위 확인은 cargo test os_control 이 담당 — 13개)", flush=True)

    r, _ = say("시스템 상태 알려줘")
    reply = r.get("reply", "")
    ok("OS", "system_status 가 실제 수치를 돌려줌",
       any(w in reply for w in ("CPU", "메모리", "온도")), reply[:60])


# ─────────────── ⑦ 운영체제로서의 안전장치 ───────────────

def check_safety():
    print("\n⑦ 운영체제로서의 안전장치", flush=True)

    # 비밀은 브라우저로 원본이 나가면 안 된다.
    d, _, _ = req("/api/settings")
    ok("안전", "API 키 원본이 응답에 없음",
       "lm_studio_api_key" not in d and d.get("api_key_masked", "").count("•") > 0,
       f"마스킹={d.get('api_key_masked')}")

    # 마스터 전용 경로는 로그인 없이 막혀야 한다.
    global _cookie
    saved, _cookie = _cookie, None
    d, status, _ = req("/api/users")
    ok("안전", "마스터 전용 경로가 비로그인 접근을 막음",
       status in (401, 403) or d.get("success") is False, f"HTTP {status}")
    _cookie = saved

    # 인덕션은 기본적으로 원격으로 켤 수 없어야 한다.
    set_induction_remote(False)
    all_off()
    say("인덕션 켜줘")
    settle(induction_on, secs=2.0)      # 켜질 틈을 준 뒤에 '안 켜졌음'을 확인한다
    blocked = not induction_on()
    ok("안전", "인덕션 원격 켜기가 기본으로 막힘", blocked,
       "켜짐!" if not blocked else "차단됨")
    set_induction_remote(True)      # 전시 설정으로 되돌린다
    all_off()

    d, _, _ = req("/api/settings")
    ok("안전", "시험 뒤 인덕션 설정이 전시값(허용)으로 복구됨",
       d.get("induction_allow_remote_on") is True, str(d.get("induction_allow_remote_on")))


# ─────────────── 인프라 (LLM 불필요) ───────────────

def check_infra():
    print("\n⑧ 인프라", flush=True)

    d, status, _ = req("/api/devices")
    ok("인프라", "HTTPS 로 서비스 중", status == 200, f"HTTP {status}")

    import os
    cert = "/home/kimtaehun/hos_core/tls/fullchain.pem"
    has = os.path.exists(cert)
    if has:
        out = subprocess.run(["openssl", "x509", "-in", cert, "-noout", "-enddate", "-subject"],
                             capture_output=True, text=True).stdout.strip().replace("\n", " · ")
    ok("인프라", "발급받은 TLS 인증서 사용", has, out if has else "자체 서명")

    missing = []
    for f in ("app.html", "app-mobile.js", "wake-gate.js", "sw.js", "manifest.webmanifest",
              "icons/icon-192.png", "icons/icon-512.png", "index.html", "app.js", "style.css",
              # 키오스크 파일이 하나라도 빠지면 젯슨 모니터가 통째로 빈 화면이 된다.
              # rust-embed 는 새 static 파일을 자동으로 알아채지 못하므로 특히 빠지기 쉽다.
              "kiosk.html", "kiosk.css", "kiosk.js"):
        _, st, _ = req("/" + f)
        if st != 200:
            missing.append(f"{f}({st})")
    ok("인프라", "화면·PWA·키오스크 파일이 모두 서빙됨", not missing,
       ", ".join(missing) or "13개 OK")

    # 키오스크는 로그인 없이 열려야 한다. 모니터 앞에서 아이디를 칠 수는 없다.
    d, _, _ = req("/api/activity")
    ok("인프라", "키오스크가 읽는 활동 기록이 열려 있음",
       isinstance(d, dict) and "items" in d, str(d)[:60])

    d, _, _ = req("/api/system")
    # null 이 아니라 '그럴듯한 범위'인지 본다. 예전에 키 이름이 어긋나 전부 null 이
    # 나온 적이 있는데, 그때도 '응답은 200'이라 아무도 못 알아챘다.
    cpu, temp, mem = d.get("cpu_percent"), d.get("temp_c"), d.get("mem_percent")
    sane = (isinstance(cpu, (int, float)) and 0 <= cpu <= 100
            and isinstance(temp, (int, float)) and 0 < temp < 110
            and isinstance(mem, (int, float)) and 0 < mem <= 100)
    ok("인프라", "시스템 수치가 실제 값임(널 아님)", sane,
       f"CPU {cpu:.1f}% · 온도 {temp}도 · 메모리 {mem:.1f}%" if sane else str(d)[:70])

    ok("인프라", "기기 모델을 인식함",
       "Jetson" in str(d.get("host", {}).get("model", "")),
       str(d.get("host", {}).get("model")))

    d, _, _ = req("/api/logs")
    logs = d if isinstance(d, list) else d.get("logs", [])
    ok("인프라", "로그가 쌓이고 있음", len(logs) > 0, f"{len(logs)}줄")

    d, _, _ = req("/api/settings")
    ok("인프라", "LLM 설정이 들어있음",
       bool(d.get("lm_studio_base_url")) and bool(d.get("lm_studio_model")),
       f"{d.get('lm_studio_model')}")

    # 전시장에서 제일 먼저 깨지는 것은 인터넷이다.
    #
    # 판단 LLM 이 집 밖에 있고 **예비 모델이 없다**. 바깥이 막히면 HOS 는
    # 기기도 못 움직이고 한 마디도 못 한다 — 받아쓰기만 되고 그 뒤가 전부 멈춘다.
    # 학교에서는 랜선이 늘 꽂혀 있어서 이게 조건인 줄 모르고 지나간다.
    sysd, _, _ = req("/api/system")
    base = ((sysd.get("agent") or {}).get("base_url") or "").strip()
    host = urllib.parse.urlparse(base).hostname if base else None
    if not host:
        ok("인프라", "판단 LLM 서버에 닿음", False, "base_url 이 비어 있습니다")
    else:
        try:
            port = urllib.parse.urlparse(base).port or (443 if base.startswith("https") else 80)
            t0 = time.time()
            socket.create_connection((host, port), timeout=6).close()
            ok("인프라", "판단 LLM 서버에 닿음", True, f"{host} · {int((time.time()-t0)*1000)}ms")
        except Exception as e:
            ok("인프라", "판단 LLM 서버에 닿음", False,
               f"{host} 에 못 닿음 — 젯슨에 인터넷이 없습니다 ({type(e).__name__})")


# ───────────────────────── 실행 ─────────────────────────

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--quick", action="store_true", help="LLM 안 쓰는 항목만")
    args = ap.parse_args()

    print("=" * 62)
    print("  HOS 전시 전 점검")
    print("=" * 62)

    if not login():
        print("로그인 실패 — 마스터 계정을 확인하세요.")
        return 1
    print("마스터 로그인 OK", flush=True)

    check_infra()

    if not args.quick:
        check_iot()
        check_lights()
        check_appliances()
        check_flexible()
        check_schedule()
        check_automation()
        check_mcp()
        check_os()
        check_tv()
        check_voice()
        # 안전 점검은 **맨 뒤**에 둔다.
        # 이 점검은 인덕션 원격 켜기를 잠깐 끄고 "인덕션 켜줘"를 던져 거절을 확인하는데,
        # 그 거절이 에이전트의 대화 이력에 남는다. 그 뒤에 "주방 인덕션 켜줘"를 하면
        # 모델이 바로 앞의 거절을 보고 설정이 되돌아온 것도 모른 채 또 거절한다.
        # 순서를 바꾸면 나머지 점검이 이 부작용을 안 받는다.
        check_safety()
    else:
        check_safety()

    all_off()

    print("\n" + "=" * 62)
    bad = [r for r in results if not r[2]]
    by = {}
    for g, n, p, e in results:
        by.setdefault(g, [0, 0])
        by[g][0] += 1
        by[g][1] += 1 if p else 0
    for g, (tot, good) in by.items():
        print(f"  {g:<8} {good}/{tot}")
    print("-" * 62)
    print(f"  전체 {len(results) - len(bad)}/{len(results)} 통과")
    if bad:
        print("\n  실패:")
        for g, n, _, e in bad:
            print(f"   - [{g}] {n}   {e}")
    print("=" * 62)
    logout()
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())

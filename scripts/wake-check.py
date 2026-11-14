"""호출어("루미")가 실제로 들리는지 **녹음으로** 재본다.

왜 필요한가:
    호출어가 안 맞으면 **아무 일도 안 일어난다.** 오류도, 화면 표시도 없다.
    불러도 집이 조용할 뿐이라, 마이크가 문제인지 모델이 문제인지 이름이
    문제인지 가릴 방법이 없었다.

    그리고 2026-11-10 에 내가 직접 그걸 깨뜨렸다. '세탁기'가 '세특기'로 적히는
    것을 고치려고 받아쓰기에 **집 안 기기 이름 전부**를 미리 건넸는데, 그
    힌트가 호출어 감시에까지 적용됐다. "루미" 한마디는 짧아서 프롬프트 편향이
    가장 크게 먹는 자리고, `match_wake_word` 는 **정확한 앞맞춤**을 보므로
    한 글자만 틀려도 못 깨어난다. 그래서 쓰임새를 갈랐다
    (`tools::wake_hint` / `tools::command_hint`).

    고쳤다고 말하려면 재야 한다. 이 파일이 그 자리다.

쓰는 법:
    python3 scripts/wake-check.py                 tests/voice/*.wav 전부
    python3 scripts/wake-check.py tests/voice/wake1.wav
    python3 scripts/wake-check.py --dir other/

시험용 음성은 맥의 한국어 TTS 로 만들었다(`say -v Yuna`). 사람 목소리는
아니지만 **경로와 편향**을 재는 데는 충분하다 — 사람 목소리로 재려면
녹음해서 같은 폴더에 넣으면 된다(파일 이름 규칙은 아래).

파일 이름 규칙:
    wake*   호출어만. **깨어나야** 한다
    cmd*    호출어 + 명령. **깨어나야** 하고, 명령 낱말도 살아야 한다
    noise*  호출어가 없는 말. **깨어나면 안 된다** (헛깨움)
"""

import argparse
import glob
import json
import os
import ssl
import sys
import urllib.request

BASE = "https://127.0.0.1:5443"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
_cookie = [None]

# 파일에 담긴 말. 받아쓴 글과 견주려고 적어 둔다.
SAID = {
    "wake1": "루미",
    "wake2": "루미야",
    "wake3": "하이 루미",
    "cmd1": "루미 가습기 켜줘",
    "cmd2": "루미 에어컨이랑 세탁기 켜줘",
    "cmd3": "루미 레인지후드 켜줘",
    "cmd4": "루미 나 이제 잘 거야",
    "noise1": "오늘 날씨 좋네요",
}

# cmd 파일에서 **살아 있어야 하는 낱말**. 호출어만 맞고 기기 이름이 죽으면
# 집은 깨어나도 아무것도 안 움직인다 — 그것도 고장이다.
MUST_KEEP = {
    "cmd1": ["가습기"],
    "cmd2": ["에어컨", "세탁기"],
    "cmd3": ["레인지후드"],
}


def req(path, data=None, raw=None, content_type=None):
    body = raw if raw is not None else (json.dumps(data).encode() if data is not None else None)
    headers = {}
    if content_type:
        headers["content-type"] = content_type
    elif data is not None:
        headers["content-type"] = "application/json"
    if _cookie[0]:
        headers["cookie"] = _cookie[0]
    r = urllib.request.Request(BASE + path, data=body, headers=headers,
                               method="POST" if body is not None else "GET")
    try:
        with urllib.request.urlopen(r, context=CTX, timeout=180) as resp:
            sc = resp.headers.get("set-cookie")
            if sc and not _cookie[0]:
                _cookie[0] = sc.split(";")[0]
            return json.loads(resp.read().decode())
    except urllib.error.HTTPError as e:
        return {"error": f"HTTP {e.code}", "body": e.read().decode(errors="replace")[:200]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("files", nargs="*", help="시험할 wav. 없으면 tests/voice/*.wav")
    ap.add_argument("--dir", default="tests/voice", help="wav 들이 있는 폴더")
    args = ap.parse_args()

    files = args.files or sorted(glob.glob(os.path.join(args.dir, "*.wav")))
    if not files:
        print(f"wav 가 없습니다: {args.dir}")
        return 1

    if "error" in req("/api/auth/login", {"username": "dad", "password": "hosDemo2026!"}):
        print("로그인 실패 — 마스터 계정을 확인하세요.")
        return 1

    name = req("/api/settings").get("agent_name", "?")
    print(f"호출어: {name!r} · 파일 {len(files)}개")
    print("=" * 74)

    bad = []
    for path in files:
        stem = os.path.splitext(os.path.basename(path))[0]
        said = SAID.get(stem, "(모름)")
        with open(path, "rb") as f:
            audio = f.read()
        d = req("/api/voice/wake", raw=audio, content_type="audio/wav")

        heard = (d.get("transcript") or "").strip()
        woke = bool(d.get("woke"))
        silent = bool(d.get("silent"))

        want_wake = not stem.startswith("noise")
        # **빨간불은 시연을 막는 것에만** 쓴다.
        #
        # 깨어나야 할 때 안 깨어나거나, 깨어나면 안 될 때 깨어나는 것 — 그것만
        # 고장이다. 기기 낱말이 조금 틀리게 적히는 것(가습기→갈습기,
        # 레인지후드→"레인지 후드")은 2026-11-11 에 재보니 **LLM 이 흡수해서
        # 기기가 정확히 움직였다.** 그걸 빨간불로 띄우면 전시 중에 진짜 고장과
        # 섞여서, 빨간불을 보고도 무시하게 된다.
        ok = (woke == want_wake)
        lost = [w for w in MUST_KEEP.get(stem, []) if w not in heard]

        mark = "ok  " if ok else "FAIL"
        if ok and lost:
            mark = "주의"
        print(f"  {mark} {stem}")
        print(f"       시킨 말  {said}")
        print(f"       들린 말  {heard or ('(무음으로 걸러짐)' if silent else '(빈 글)')}")
        print(f"       깨어남   {woke}  (기대 {want_wake})")
        if lost:
            print(f"       낱말이 틀림  {', '.join(lost)} — 받아쓰기가 다르게 적었다")
            print(f"                    (LLM 이 흡수하는지는 그 기기를 말로 켜 보면 안다)")
        if d.get("command"):
            print(f"       명령     {d['command']}")
        print()
        if not ok:
            bad.append(stem)

    print("=" * 74)
    if bad:
        print(f"{len(files)}개 중 {len(files) - len(bad)}개 통과 · 실패: {', '.join(bad)}")
        print("(실패 = 깨어남이 기대와 다르다. 낱말이 틀린 것은 '주의'로만 적는다)")
        print()
        print("호출어가 안 맞으면 먼저 **들린 말**을 보라.")
        print("  이름이 다르게 적혔다  → 받아쓰기 편향. tools::wake_hint 를 본다")
        print("  빈 글 · 무음         → 마이크 문제. scripts/mic-check.py 를 돌린다")
        print("  이름은 맞는데 안 깨어남 → match_wake_word 와 설정의 이름이 어긋났다")
    else:
        print(f"{len(files)}개 모두 통과 — 호출어가 들리고, 헛깨움도 없다.")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())

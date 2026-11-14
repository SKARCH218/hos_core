"""보드 A · B 의 모든 채널을 하나씩 켜고 끈다 — 배선 확인용.

왜 필요한가:
    선을 서른세 가닥 꽂고 나면 **어느 한 가닥이 옆 핀에 들어간 것**을 눈으로는
    못 찾는다. 하나씩 차례로 켜면서 "지금 켜는 것은 히터입니다"를 읽어 주면,
    모델하우스를 보면서 틀린 자리를 바로 짚을 수 있다.

    조명 14개는 relay-sweep.py 가 맡는다. 이 파일은 **그 뒤에 붙인 것들**이다.

쓰는 법:
    python3 scripts/pico-sweep.py            전부
    python3 scripts/pico-sweep.py A          보드 A 만
    python3 scripts/pico-sweep.py B          보드 B 만
    python3 scripts/pico-sweep.py --hold 2   하나당 2초 켜 둔다(기본 1.2초)
"""

import argparse
import json
import ssl
import sys
import time
import urllib.error
import urllib.request

BASE = "https://127.0.0.1:5443"
CTX = ssl.create_default_context()
CTX.check_hostname = False
CTX.verify_mode = ssl.CERT_NONE
cookie = None


def req(path, data=None):
    global cookie
    body = json.dumps(data).encode() if data is not None else None
    h = {"content-type": "application/json"} if body else {}
    if cookie:
        h["cookie"] = cookie
    r = urllib.request.Request(BASE + path, data=body, headers=h, method="POST" if body else "GET")
    try:
        with urllib.request.urlopen(r, context=CTX, timeout=60) as resp:
            sc = resp.headers.get("set-cookie")
            if sc and not cookie:
                cookie = sc.split(";")[0]
            return json.loads(resp.read().decode())
    except urllib.error.HTTPError as e:
        return {"success": False, "error": f"HTTP {e.code}"}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("board", nargs="?", default="AB", help="A · B · AB(기본)")
    ap.add_argument("--hold", type=float, default=1.2, help="하나당 켜 두는 초")
    args = ap.parse_args()
    want = args.board.upper()

    req("/api/auth/login", {"username": "dad", "password": "hosDemo2026!"})
    devs = req("/api/devices")
    avail = devs.get("node_availability", {})

    # (보드, 보여줄 이름, 켜기 호출, 끄기 호출)
    plan = []

    def add(node, label, path, on, off):
        plan.append((node, label, path, on, off))

    for d in devs.get("standalone_devices", []):
        node = d.get("node") or "?"
        if d["type"] == "appliance":
            add(node, d["name"], "/api/appliances/control",
                {"device": d["id"], "action": "on"}, {"device": d["id"], "action": "off"})
        elif d["type"] == "induction":
            # 화구는 하나씩 본다. 셋을 같이 켜면 한 구가 안 붙은 걸 못 본다.
            for i in (1, 2, 3):
                add(node, f"인덕션 {i}구", "/api/induction/control",
                    {"burner": i, "action": "on", "level": 5}, {"burner": i, "action": "off"})
        elif d["type"] == "washer":
            add(node, d["name"], "/api/washer/control", {"action": "on"}, {"action": "off"})
        elif d["type"] == "dryer":
            add(node, d["name"], "/api/dryer/control", {"action": "on"}, {"action": "off"})
        elif d["type"] == "aircon":
            for fan in ("upper", "lower"):
                add(node, f"에어컨 {'상단' if fan == 'upper' else '하단'}팬", "/api/aircon/control",
                    {"fan": fan, "action": "on"}, {"fan": fan, "action": "off"})

    for r in devs.get("rooms", []):
        for d in r.get("devices", []):
            node = d.get("node") or "?"
            if node not in ("picoA", "picoB"):
                continue   # 천장 조명은 relay-sweep.py 가 맡는다
            if d["type"] == "curtain":
                add(node, d["name"], f"/api/rooms/{r['id']}/curtain/control",
                    {"position": 100}, {"position": 0})
            elif d["type"] == "light":
                add(node, d["name"], f"/api/rooms/{r['id']}/light/control",
                    {"action": "on", "light": d["id"]}, {"action": "off", "light": d["id"]})

    plan = [p for p in plan if p[0].replace("pico", "") in want]
    if not plan:
        print(f"보드 {want} 에 해당하는 기기가 없습니다.")
        return 1

    boards = sorted({p[0] for p in plan})
    print(f"보드 {', '.join(boards)} · 채널 {len(plan)}개 · 하나당 {args.hold}초")
    for b in boards:
        mark = "온라인" if avail.get(b) is True else "오프라인 — 명령이 거절됩니다"
        print(f"   {b}: {mark}")
    print("-" * 56)

    bad = []
    for node, label, path, on, off in plan:
        print(f"  {node}  {label:<16} 켜기...", end="", flush=True)
        r1 = req(path, on)
        time.sleep(args.hold)
        r2 = req(path, off)
        good = r1.get("success") is not False and r2.get("success") is not False
        if good:
            print(" 껐다")
        else:
            why = r1.get("error") or r2.get("error") or "이유 모름"
            print(f" 거절됨 — {why}")
            bad.append(label)

    print("-" * 56)
    if bad:
        print(f"{len(plan)}개 중 {len(plan) - len(bad)}개가 명령을 받았다.")
        print("거절된 것: " + ", ".join(bad))
    else:
        print(f"{len(plan)}개 모두 명령을 받았다.")
    print()
    print("명령을 받았다는 것은 **보드까지 갔다**는 뜻이다. 불이 실제로 들어왔는지는")
    print("모델하우스를 보고 확인해야 한다 — 핀을 옆자리에 꽂았으면 명령은 성공하고")
    print("엉뚱한 불이 들어온다.")
    req("/api/auth/logout", {})
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())

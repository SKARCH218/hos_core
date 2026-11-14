import json, ssl, time, urllib.request
BASE="https://127.0.0.1:5443"
CTX=ssl.create_default_context(); CTX.check_hostname=False; CTX.verify_mode=ssl.CERT_NONE
cookie=None
def req(path, data=None):
    global cookie
    body=json.dumps(data).encode() if data is not None else None
    h={"content-type":"application/json"} if body else {}
    if cookie: h["cookie"]=cookie
    r=urllib.request.Request(BASE+path, data=body, headers=h, method="POST" if body else "GET")
    with urllib.request.urlopen(r, context=CTX, timeout=60) as resp:
        sc=resp.headers.get("set-cookie")
        if sc and not cookie: cookie=sc.split(";")[0]
        return json.loads(resp.read().decode())
req("/api/auth/login", {"username":"dad","password":"hosDemo2026!"})

devs = req("/api/devices")
lights = [(r["id"], r["name"], d["id"], d["name"], d.get("node"))
          for r in devs["rooms"] for d in r["devices"] if d["type"] == "light"]

def state(room, lid):
    for r in req("/api/room-states")["rooms"]:
        if r["id"] == room:
            for l in r.get("lights", []):
                if l["id"] == lid: return l["action"]
    return "?"

bad = []
for room, rname, lid, lname, node in lights:
    req(f"/api/rooms/{room}/light/control", {"action":"on", "light":lid})
    t=time.time(); 
    while time.time()-t < 4 and state(room,lid) != "on": time.sleep(0.2)
    on = state(room, lid)
    req(f"/api/rooms/{room}/light/control", {"action":"off", "light":lid})
    t=time.time()
    while time.time()-t < 4 and state(room,lid) != "off": time.sleep(0.2)
    off = state(room, lid)
    good = on=="on" and off=="off"
    if not good: bad.append(lname)
    print(f"  {'ok  ' if good else 'FAIL'} {node}  {rname:<8} {lname:<14} 켜기={on} 끄기={off}")
print()
# 숫자를 박아두면 안 된다. 스탠드조명 4개가 붙은 뒤에도 "14개 중" 이라고 적혀
# 있어서, 18줄을 찍어 놓고 "14개 중 14개"라고 말했다 — 실제로 쓸어 본 개수와
# 보고하는 개수가 달랐다. **찍은 줄 수를 그대로 센다.**
total = len(lights)
print(f"{total}개 중 {total - len(bad)}개가 켜지고 꺼졌다"
      + ("" if not bad else "  안 되는 것: " + ", ".join(bad)))
req("/api/auth/logout", {})

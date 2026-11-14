"""젯슨에 붙은 USB 마이크·스피커가 **실제로 소리를 주고받는지** 본다.

왜 필요한가:
    `arecord -l` 에 장치가 보이는 것과, 그 장치가 소리를 내주는 것은 다른 일이다.
    가상 오디오 장치나 쓰러진 USB 허브에 당하면 **장치는 멀쩡히 보이면서
    녹음이 전부 디지털 무음**이 된다. 그러면 받아쓰기가 빈 글이나 "감사합니다"
    같은 헛소리를 돌려줘서 **모델이 고장 난 것처럼 보인다.** 2026-11-03 에
    그랬고, 11-09 에 허브가 쓰러졌을 때도 같은 자리였다.

    그래서 숫자를 본다 — rms 가 0.0000 이면 모델이 아니라 장치 문제다.

쓰는 법:
    python3 scripts/mic-check.py            3초 녹음
    python3 scripts/mic-check.py --secs 5   5초 녹음
    python3 scripts/mic-check.py --speaker  녹음 뒤 스피커로 되들려준다
"""

import argparse
import math
import os
import subprocess
import sys
import tempfile
import wave

# 디지털 무음과 "조용한 방"을 가르는 선. 멀쩡한 USB 마이크는 아무 소리가
# 없어도 자기 잡음이 있어서 rms 가 1e-4 아래로는 잘 안 떨어진다.
SILENCE_RMS = 0.00005


def capture_cards():
    try:
        out = subprocess.run(["arecord", "-l"], capture_output=True, text=True, timeout=10).stdout
    except (OSError, subprocess.SubprocessError) as e:
        return [], f"arecord 를 못 돌렸습니다 ({type(e).__name__}: {e})"
    # 카드당 한 줄만 남긴다. 젯슨 내장 APE 는 하위 장치가 20개라 그대로 찍으면
    # USB 마이크 한 줄이 화면 밖으로 밀려난다 — 정작 보려던 것이 그 한 줄이다.
    cards, seen = [], set()
    for line in out.splitlines():
        if not line.startswith("card "):
            continue
        num = line.split()[1].rstrip(":")
        if num in seen:
            continue
        seen.add(num)
        cards.append((num, line.strip().split(", device")[0]))
    return cards, None


def rms_and_peak(path):
    with wave.open(path, "rb") as w:
        width = w.getsampwidth()
        frames = w.readframes(w.getnframes())
        rate, chans, n = w.getframerate(), w.getnchannels(), w.getnframes()
    if width != 2:
        return None, None, rate, chans, n
    total = 0
    peak = 0
    count = len(frames) // 2
    for i in range(0, count * 2, 2):
        v = int.from_bytes(frames[i:i + 2], "little", signed=True) / 32768.0
        total += v * v
        if abs(v) > peak:
            peak = abs(v)
    return (math.sqrt(total / count) if count else 0.0), peak, rate, chans, n


def main():
    ap = argparse.ArgumentParser()
    # arecord -d 는 **정수 초**만 받는다. 4.0 을 주면 invalid duration 으로 죽는다.
    ap.add_argument("--secs", type=int, default=3, help="녹음할 초 (정수, 기본 3)")
    ap.add_argument("--device", default=None, help="녹음 장치 (기본: USB 카드를 자동으로 고른다)")
    ap.add_argument("--speaker", action="store_true", help="녹음한 것을 스피커로 되들려준다")
    args = ap.parse_args()

    cards, err = capture_cards()
    if err:
        print(f"[실패] {err}")
        return 1
    if not cards:
        print("[실패] 녹음 장치가 하나도 없습니다.")
        print("       USB 마이크가 빠졌거나, 허브가 쓰러진 것입니다 —")
        print("       허브를 뽑았다 꽂아야 돌아옵니다(authorized 토글로는 안 됩니다).")
        return 1

    print("녹음 장치:")
    usb = None
    for num, line in cards:
        mark = ""
        if "USB" in line and usb is None:
            usb = num
            mark = "   ← 이것으로 녹음합니다"
        print(f"   {line}{mark}")
    if usb is None:
        print()
        print("[실패] USB 마이크가 목록에 없습니다. 보이는 것은 젯슨 내장 장치뿐입니다.")
        return 1

    dev = args.device or f"plughw:{usb},0"
    print()
    print(f"[녹음] {dev} 에서 {args.secs}초 — **지금 소리를 내 주세요** (말하거나 손뼉)")

    tmp = os.path.join(tempfile.mkdtemp(), "mic-check.wav")
    r = subprocess.run(
        ["arecord", "-D", dev, "-f", "S16_LE", "-r", "16000", "-c", "1",
         "-d", str(max(1, args.secs)), tmp],
        capture_output=True, text=True)
    if r.returncode != 0 or not os.path.exists(tmp):
        print(f"[실패] 녹음이 안 됐습니다: {r.stderr.strip()[:300]}")
        return 1

    rms, peak, rate, chans, n = rms_and_peak(tmp)
    if rms is None:
        print("[실패] 16비트 wav 가 아니어서 숫자를 못 냈습니다.")
        return 1

    print(f"[결과] {n}프레임 · {rate}Hz · {chans}채널 · rms {rms:.5f} · 최대 {peak:.5f}")
    print()
    if rms < SILENCE_RMS:
        print("✗ 디지털 무음입니다 — 장치 문제입니다. 모델이나 코드를 의심하지 마세요.")
        print("   USB 마이크를 다시 꽂거나, 허브를 뽑았다 꽂으세요.")
        verdict = 1
    elif peak > 0.95:
        print("△ 소리는 들어오는데 **찌그러졌습니다**(최대치에 붙었습니다).")
        print("   입력 음량을 낮추세요 — alsamixer 의 Capture.")
        verdict = 0
    else:
        print("✓ 소리가 들어옵니다. 장치는 멀쩡합니다.")
        print("   그래도 받아쓰기가 이상하면 브라우저 쪽 마이크 선택을 보세요 —")
        print("   눌러 말하기는 HOS 설정의 드롭다운, 항상 듣기는 브라우저 기본 장치입니다.")
        verdict = 0

    if args.speaker:
        print()
        print("[스피커] 방금 녹음한 것을 되들려줍니다")
        subprocess.run(["aplay", tmp], capture_output=True)

    os.remove(tmp)
    return verdict


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env bash
# 젯슨 모니터에 HOS 화면을 띄운다. 로그인하면 저절로 실행된다.
#
# 왜 필요한가:
#   젯슨에 1920×1080 모니터가 붙어 있는데 바탕화면만 띄워두고 있었다.
#   심사에서 "LED 세 개"로 보인 이유가 그거다 — HOS 가 무엇을 판단하는지는
#   화면에 띄워야 보이고, 그 화면이 켜져 있지 않으면 없는 것과 같다.
#
# 왜 전용 프로필을 쓰나:
#   기본 프로필로 띄우면 처음 실행 안내, 복구 탭, 업데이트 알림이 화면을 덮는다.
#   전시 중에 그게 뜨면 손쓸 방법이 없다. 그래서 이 용도만의 프로필을 따로 둔다.

set -euo pipefail

PROFILE="${HOME}/.hos-kiosk-profile"
HOS_DIR="${HOS_DIR:-$HOME/hos_core}"
PORT=5443

# 기기 이름으로 접속한다. IP 로 접속하면 인증서 이름이 안 맞아 경고가 뜨고,
# 그 경고 화면이 그대로 전시된다. /etc/hosts 가 이 이름을 127.0.0.1 로 돌린다.
NAME="$(journalctl -u hos-core --no-pager 2>/dev/null \
        | grep -o '기기 id = [a-z0-9]*' | tail -1 | awk '{print $4}')"
if [ -n "$NAME" ]; then
  URL="https://${NAME}.hos-skarch.duckdns.org:${PORT}/kiosk.html"
else
  # 이름을 못 찾으면 로컬 주소로라도 띄운다. 인증서 경고는 뜨지만
  # 아무것도 안 뜨는 것보다는 낫다.
  URL="https://127.0.0.1:${PORT}/kiosk.html"
fi

# 서비스가 뜨기 전에 브라우저가 먼저 열리면 오류 화면이 남는다. 기다린다.
for _ in $(seq 1 60); do
  if curl -sk -o /dev/null --max-time 2 "https://127.0.0.1:${PORT}/kiosk.html"; then
    break
  fi
  sleep 2
done

if [ ! -d "$PROFILE" ]; then
  mkdir -p "$PROFILE"
  # 전시 중에 끼어들 수 있는 것들을 전부 끈다.
  cat > "${PROFILE}/user.js" <<'PREFS'
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("app.update.auto", false);
user_pref("browser.sessionstore.resume_from_crash", false);
user_pref("browser.sessionstore.max_resumed_crashes", 0);
user_pref("browser.startup.page", 0);
user_pref("browser.tabs.warnOnClose", false);
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.newtabpage.enabled", false);
user_pref("toolkit.telemetry.enabled", false);
// 와이파이 로그인 감지. 전시장 망에서 이게 켜지면 "Sign Into Wi-Fi Network"
// 알림이 화면 위를 덮는다(실제로 덮었다).
user_pref("network.captive-portal-service.enabled", false);
user_pref("network.connectivity-service.enabled", false);
user_pref("browser.contentblocking.report.hide_vpn_banner", true);
// 전시장에서 화면이 꺼지거나 절전으로 들어가면 안 된다.
user_pref("media.autoplay.default", 0);
PREFS
fi

# 지난 세션 복구 막대("이전 탭을 여시겠습니까?")가 화면 위에 남는다. 설정만으로는
# 안 없어져서 기록 자체를 지우고 시작한다 — 키오스크에 복구할 세션이란 게 없다.
rm -rf "${PROFILE}/sessionstore-backups" "${PROFILE}/sessionstore.jsonlz4" 2>/dev/null || true

# 바탕화면 알림이 화면 위를 덮지 않게 한다. 전시 중에는 손쓸 수가 없다
# (전시장 와이파이 때문에 "Sign Into Wi-Fi Network" 알림이 실제로 덮었다).
#
# ssh 로 실행하면 DBUS 주소가 없어 gsettings 가 조용히 실패한다. 자동 실행
# (GNOME 세션의 자식)으로 돌 때는 멀쩡하지만, 손으로 띄울 때도 되게 찾아 둔다.
if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
  pid="$(pgrep -u "$(id -u)" -n gnome-shell || true)"
  if [ -n "$pid" ] && [ -r "/proc/$pid/environ" ]; then
    addr="$(tr '\0' '\n' < "/proc/$pid/environ" | grep '^DBUS_SESSION_BUS_ADDRESS=' || true)"
    [ -n "$addr" ] && export "${addr?}"
  fi
fi
gsettings set org.gnome.desktop.notifications show-banners false 2>/dev/null || true
gsettings set org.gnome.desktop.screensaver lock-enabled false 2>/dev/null || true
gsettings set org.gnome.desktop.session idle-delay 0 2>/dev/null || true

exec firefox --profile "$PROFILE" --kiosk "$URL"

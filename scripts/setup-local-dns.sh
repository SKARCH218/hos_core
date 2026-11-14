#!/usr/bin/env bash
# 집 안(핫스팟)에서 HOS 도메인이 로컬로 풀리게 한다.
#
# 왜 필요한가:
#   제조사 도메인으로 인증서를 받으면 주소가 이름(hXXXX.hos-….duckdns.org)이 된다.
#   그 이름이 공인 DNS를 거쳐야만 풀린다면 전시장 인터넷이 죽을 때 집이 멈춘다.
#   기획서 §8.3이 "전시장 네트워크 상황과 무관하게 동작"이라고 했으므로,
#   젯슨의 dnsmasq가 그 이름을 직접 답하게 해서 인터넷 없이도 접속되게 한다.
#
# 지금 상태의 문제:
#   hotspot.conf에 `port=0`이 있어 dnsmasq의 DNS가 꺼져 있고,
#   DHCP는 접속한 기기에 8.8.8.8을 알려준다. 즉 관람객 폰은 이름 해석을
#   인터넷에 의존한다 — 인터넷이 없으면 아무 주소도 못 찾는다.
#
# 53번 포트 충돌 걱정:
#   systemd-resolved는 127.0.0.53 / 127.0.0.54 에만 묶여 있다(확인함).
#   dnsmasq는 `bind-interfaces` + `interface=wlP1p1s0` 로 10.0.0.1 에만 묶이므로
#   둘은 겹치지 않는다. 그래서 port=0 을 걷어내도 된다.
#
# 사용법:
#   DUCKDNS_DOMAIN=hos-skarch ./scripts/setup-local-dns.sh

set -euo pipefail

: "${DUCKDNS_DOMAIN:?DUCKDNS_DOMAIN이 필요합니다 (예: hos-skarch)}"

BASE="${DUCKDNS_DOMAIN}.duckdns.org"
HOTSPOT_IP="${HOTSPOT_IP:-10.0.0.1}"
CONF=/etc/dnsmasq.d/hotspot.conf

echo "== 집 안 DNS 설정 =="
echo "   ${BASE} (및 모든 하위 도메인) → ${HOTSPOT_IP}"
echo

# 백업은 반드시 /etc/dnsmasq.d **바깥에** 둔다.
# dnsmasq는 그 디렉터리의 모든 파일을 읽고(.dpkg-* 만 제외), 확장자를 가리지 않는다.
# 같은 자리에 .bak 으로 두면 지운 줄(port=0 등)이 백업에서 되살아난다(실제로 겪었다).
BACKUP_DIR="${HOME}/hos_backups/dnsmasq"
mkdir -p "$BACKUP_DIR"
sudo cp "$CONF" "${BACKUP_DIR}/hotspot.conf.$(date +%Y%m%d-%H%M%S)"

# DNS 기능을 켠다. (port=0 은 DNS를 통째로 끄는 설정이다)
sudo sed -i '/^port=0$/d' "$CONF"

# 접속한 기기가 젯슨에게 이름을 묻게 한다.
# 기존 8.8.8.8 안내를 10.0.0.1 로 바꾼다 — 그래야 인터넷 없이도 집 주소가 풀린다.
sudo sed -i "s|^dhcp-option=6,.*|dhcp-option=6,${HOTSPOT_IP}|" "$CONF"

# 이미 들어 있으면 지우고 다시 넣는다(중복 방지).
sudo sed -i "\|^address=/${BASE}/|d" "$CONF"
sudo sed -i '\|^# HOS 로컬 응답|d' "$CONF"

sudo tee -a "$CONF" >/dev/null <<EOF

# HOS 로컬 응답 — 인터넷이 없어도 집 안에서 이름이 풀리게 한다.
address=/${BASE}/${HOTSPOT_IP}
# 바깥 이름은 평소대로 위로 넘긴다. 인터넷이 없으면 이것만 실패하고
# 집 안 주소는 계속 동작한다.
server=8.8.8.8
server=1.1.1.1
EOF

echo "-- 설정 확인"
sudo dnsmasq --test --conf-file="$CONF" || { echo "설정이 잘못됐습니다. 백업으로 되돌리세요."; exit 1; }

sudo systemctl restart dnsmasq
sleep 2

echo "-- 동작 확인"
if dig +short +time=3 "test.${BASE}" @"${HOTSPOT_IP}" | grep -q "${HOTSPOT_IP}"; then
  echo "   OK — test.${BASE} → ${HOTSPOT_IP}"
else
  echo "   실패 — dnsmasq 상태를 확인하세요: systemctl status dnsmasq"
  exit 1
fi

# 젯슨 **자신**은 위 dnsmasq 를 거치지 않는다(systemd-resolved 가 바깥으로 묻는다).
# 그래서 모니터에 띄운 브라우저가 자기 기기 주소를 공인 IP 로 풀고, 자기 자신에
# 닿지 못한다(실제로 겪었다 — 키오스크 화면이 안 떴다).
# IP 로 접속하면 되지만 그러면 인증서 이름이 안 맞아 경고 화면이 그대로 전시된다.
# 그래서 이름만 127.0.0.1 로 돌린다. 인증서는 그대로 유효하다.
DEVICE_ID="$(journalctl -u hos-core --no-pager 2>/dev/null \
             | grep -o '기기 id = [a-z0-9]*' | tail -1 | awk '{print $4}')"
if [ -n "$DEVICE_ID" ]; then
  SELF="${DEVICE_ID}.${BASE}"
  if grep -q "[[:space:]]${SELF}\$" /etc/hosts; then
    echo "-- /etc/hosts 에 이미 있음: ${SELF}"
  else
    echo "127.0.0.1 ${SELF}" | sudo tee -a /etc/hosts >/dev/null
    echo "-- /etc/hosts 에 추가: ${SELF} → 127.0.0.1 (젯슨 자신이 자기 화면을 열 수 있게)"
  fi
else
  echo "-- 기기 id 를 못 찾았습니다. hos-core 가 한 번은 떠 있어야 합니다."
fi

echo
echo "== 완료 =="
echo "핫스팟에 접속한 기기는 이제 https://<기기id>.${BASE}:5443 으로 들어올 수 있습니다."
echo "기기 id 확인: journalctl -u hos-core | grep '기기 주소'"

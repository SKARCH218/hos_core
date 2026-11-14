#!/usr/bin/env bash
# HOS 기기 인증서 발급 (제조사 도메인 방식)
#
# HOS는 집집마다 설치되는 제품이라 사용자가 도메인을 사서 등록하는 구조일 수 없다.
# 제품이 도메인을 하나 갖고, 기기마다 하위 도메인과 인증서를 발급한다.
# (Plex의 *.plex.direct, Tailscale의 *.ts.net과 같은 방식)
#
# 발급은 DNS-01 챌린지로 한다. 젯슨은 사설 IP(10.0.0.1 등)라 Let's Encrypt가
# 바깥에서 접속할 수 없기 때문이다. DNS에 TXT 레코드를 올려 소유를 증명하므로
# 젯슨을 인터넷에 노출할 필요가 전혀 없다.
#
# 사용법:
#   DUCKDNS_DOMAIN=hos-skarch DUCKDNS_TOKEN=xxxxxxxx ./scripts/issue-cert.sh
#
# 발급 결과는 ~/hos_core/tls/{fullchain,privkey}.pem 에 놓인다.
# HOS는 기동할 때 그 경로를 먼저 보고, 있으면 자체 서명 대신 그걸 쓴다.

set -euo pipefail

: "${DUCKDNS_DOMAIN:?DUCKDNS_DOMAIN이 필요합니다 (예: hos-skarch)}"
: "${DUCKDNS_TOKEN:?DUCKDNS_TOKEN이 필요합니다 (duckdns.org 로그인 후 상단에 표시)}"

HOS_DIR="${HOS_DIR:-$HOME/hos_core}"
BASE="${DUCKDNS_DOMAIN}.duckdns.org"
TLS_DIR="${HOS_DIR}/tls"
HOOK_DIR="${HOME}/.hos-certbot"

echo "== HOS 인증서 발급 =="
echo "   인증서 대상: *.${BASE} (기기는 <기기id>.${BASE} 로 접속)"
echo

# --- certbot 준비 ---
if ! command -v certbot >/dev/null 2>&1; then
  echo "-- certbot 설치"
  sudo apt-get update -qq
  sudo apt-get install -y certbot
fi

mkdir -p "$HOOK_DIR"

# --- DNS-01 훅 ---
# certbot이 "이 값을 TXT로 올려라"고 하면 DuckDNS API로 올리고,
# 끝나면 지운다. 토큰은 환경변수로만 전달하고 파일에 적지 않는다.
cat > "${HOOK_DIR}/auth.sh" <<'HOOK'
#!/usr/bin/env bash
set -euo pipefail
curl -sS "https://www.duckdns.org/update?domains=${DUCKDNS_DOMAIN}&token=${DUCKDNS_TOKEN}&txt=${CERTBOT_VALIDATION}" >/dev/null
# DuckDNS가 전파되는 데 잠깐 걸린다. 너무 빨리 검증하면 실패한다.
sleep 30
HOOK

cat > "${HOOK_DIR}/cleanup.sh" <<'HOOK'
#!/usr/bin/env bash
set -euo pipefail
curl -sS "https://www.duckdns.org/update?domains=${DUCKDNS_DOMAIN}&token=${DUCKDNS_TOKEN}&txt=removed&clear=true" >/dev/null
HOOK

chmod 700 "${HOOK_DIR}/auth.sh" "${HOOK_DIR}/cleanup.sh"

# --- 발급 ---
# **와일드카드만** 요청한다. apex(hos-….duckdns.org)를 같이 넣으면 안 된다.
#
# 둘을 함께 요청하면 Let's Encrypt가 같은 이름(_acme-challenge.hos-….duckdns.org)에
# 서로 다른 TXT 값을 두 개 요구하는데, DuckDNS는 도메인당 TXT를 하나만 저장한다.
# 두 번째 훅이 첫 번째를 덮어써서 검증이 반드시 실패한다(실제로 겪었다:
# "Incorrect TXT record ... found").
#
# 기기는 어차피 하위 도메인(<기기id>.hos-….duckdns.org)에 사니 와일드카드면 충분하다.
echo "-- 인증서 발급 요청 (DNS 전파 대기로 1~2분 걸립니다)"
sudo DUCKDNS_DOMAIN="$DUCKDNS_DOMAIN" DUCKDNS_TOKEN="$DUCKDNS_TOKEN" \
  certbot certonly \
    --manual \
    --preferred-challenges dns \
    --manual-auth-hook "${HOOK_DIR}/auth.sh" \
    --manual-cleanup-hook "${HOOK_DIR}/cleanup.sh" \
    --non-interactive \
    --agree-tos \
    --register-unsafely-without-email \
    --cert-name "${BASE}" \
    -d "*.${BASE}"

# --- HOS가 읽을 자리로 복사 ---
# certbot의 원본은 root 소유라 HOS(일반 사용자)가 못 읽는다.
mkdir -p "$TLS_DIR"
sudo cp "/etc/letsencrypt/live/${BASE}/fullchain.pem" "${TLS_DIR}/fullchain.pem"
sudo cp "/etc/letsencrypt/live/${BASE}/privkey.pem"   "${TLS_DIR}/privkey.pem"
sudo chown "$(id -u):$(id -g)" "${TLS_DIR}/fullchain.pem" "${TLS_DIR}/privkey.pem"
chmod 600 "${TLS_DIR}/privkey.pem"

echo
echo "== 완료 =="
echo "   인증서: ${TLS_DIR}/fullchain.pem"
echo "   유효기간: 90일 (갱신은 scripts/renew-cert.sh)"
echo
echo "다음 단계:"
echo "  1) sudo systemctl restart hos-core     # 새 인증서로 기동"
echo "  2) scripts/setup-local-dns.sh          # 집 안에서 이름이 풀리게"

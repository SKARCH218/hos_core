// HOS 코어(같은 젯슨의 127.0.0.1:5443)로 제어 요청을 보내는 공용 헬퍼.
//
// HOS는 자체 서명 인증서로 HTTPS만 서비스한다. 여기서는 루프백(127.0.0.1)으로만
// 접속하므로 인증서 검증을 끄더라도 중간자 위험이 없다. 외부 주소에는 절대 쓰지 말 것.
const https = require('https');

const HOS_HOST = '127.0.0.1';
const HOS_PORT = process.env.HOS_PORT ? Number(process.env.HOS_PORT) : 5443;

function callHos(path, payload) {
  const body = JSON.stringify(payload || {});
  const options = {
    host: HOS_HOST,
    port: HOS_PORT,
    path,
    method: 'POST',
    rejectUnauthorized: false, // 루프백 자체 서명 인증서
    headers: {
      'Content-Type': 'application/json',
      'Content-Length': Buffer.byteLength(body),
    },
  };

  return new Promise((resolve, reject) => {
    const req = https.request(options, (res) => {
      let data = '';
      res.on('data', (chunk) => { data += chunk; });
      res.on('end', () => {
        try {
          resolve({ status: res.statusCode, body: JSON.parse(data) });
        } catch (e) {
          reject(new Error(`HOS 응답을 해석할 수 없습니다 (HTTP ${res.statusCode}): ${data.slice(0, 200)}`));
        }
      });
    });
    req.on('error', (e) => reject(new Error(`HOS에 연결할 수 없습니다: ${e.message}`)));
    req.write(body);
    req.end();
  });
}

// 설정값과 들어온 msg.payload를 합친다. msg 쪽이 우선(런타임 오버라이드).
function merge(configFields, msgPayload) {
  const out = {};
  for (const [k, v] of Object.entries(configFields)) {
    if (v !== undefined && v !== null && v !== '') out[k] = v;
  }
  if (msgPayload && typeof msgPayload === 'object') {
    for (const [k, v] of Object.entries(msgPayload)) {
      if (v !== undefined && v !== null && v !== '') out[k] = v;
    }
  }
  return out;
}

// 노드 상태 표시 + 결과 전달을 공통 처리한다.
function runNode(node, msg, send, done, path, args) {
  node.status({ fill: 'blue', shape: 'dot', text: '요청 중' });
  callHos(path, args)
    .then(({ body }) => {
      msg.payload = body;
      if (body && body.success === false) {
        node.status({ fill: 'red', shape: 'ring', text: body.message || '실패' });
      } else {
        node.status({ fill: 'green', shape: 'dot', text: (body && body.message) || '완료' });
      }
      send(msg);
      done();
    })
    .catch((err) => {
      node.status({ fill: 'red', shape: 'ring', text: '오류' });
      done(err);
    });
}

module.exports = { callHos, merge, runNode };

// HOS 조명 제어 노드. HOS의 /api/rooms/{room}/light/control 을 호출한다.
const { merge, runNode } = require('./hos-api');

module.exports = function (RED) {
  function HosLightNode(config) {
    RED.nodes.createNode(this, config);
    const node = this;

    node.on('input', function (msg, send, done) {
      const args = merge(
        {
          room: config.room,
          action: config.action,
          brightness: config.brightness === '' ? undefined : Number(config.brightness),
          color: config.color,
        },
        msg.payload
      );

      if (!args.room) {
        done(new Error('방 id(room)가 지정되지 않았습니다.'));
        return;
      }
      const room = args.room;
      delete args.room; // 경로에 들어가므로 본문에서는 뺀다
      runNode(node, msg, send, done, `/api/rooms/${encodeURIComponent(room)}/light/control`, args);
    });
  }
  RED.nodes.registerType('hos-light', HosLightNode);
};

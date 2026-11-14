// HOS 세탁기(테스트 기기) 상태 제어 노드.
const { merge, runNode } = require('./hos-api');

module.exports = function (RED) {
  function HosWasherNode(config) {
    RED.nodes.createNode(this, config);
    const node = this;

    node.on('input', function (msg, send, done) {
      const args = merge(
        {
          action: config.action,
          course: config.course,
          door: config.door,
          progress: config.progress === '' ? undefined : Number(config.progress),
        },
        msg.payload
      );
      runNode(node, msg, send, done, '/api/washer/control', args);
    });
  }
  RED.nodes.registerType('hos-washer', HosWasherNode);
};

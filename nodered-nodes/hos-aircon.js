// HOS 에어컨(상단/하단 팬) 제어 노드.
const { merge, runNode } = require('./hos-api');

module.exports = function (RED) {
  function HosAirconNode(config) {
    RED.nodes.createNode(this, config);
    const node = this;

    node.on('input', function (msg, send, done) {
      const args = merge({ action: config.action, fan: config.fan }, msg.payload);
      runNode(node, msg, send, done, '/api/aircon/control', args);
    });
  }
  RED.nodes.registerType('hos-aircon', HosAirconNode);
};

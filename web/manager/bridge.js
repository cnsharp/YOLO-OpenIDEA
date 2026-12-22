/* Bridge between the copied YOLO-VSC `manage.js` and OpenIDEA's web view.
 * The manager page is a second web view; its messages carry the same VSC shape,
 * so this adapter only needs to translate postMessage/onMessage. */
(() => {
  'use strict';

  const toPanel = (obj) => window.dispatchEvent(new MessageEvent('message', { data: obj }));

  window.acquireVsCodeApi = () => ({
    postMessage(msg) {
      const op = msg && msg.type;
      if (!op) return;
      if (op === 'ready') {
        openidea.postMessage(JSON.stringify({ op: 'managerReady' }));
      } else if (op === 'refresh') {
        openidea.postMessage(JSON.stringify({ op: 'managerCheck' }));
      } else if (op === 'install' || op === 'upgrade') {
        openidea.postMessage(JSON.stringify({
          op: 'managerInstall', agentId: msg.agentId, upgrade: op === 'upgrade',
        }));
      } else if (op === 'upgradeAll') {
        openidea.postMessage(JSON.stringify({ op: 'managerUpgradeAll' }));
      } else if (op === 'openUrl') {
        openidea.postMessage(JSON.stringify({ op: 'navigate', kind: 'url', url: msg.url }));
      }
    },
    getState: () => ({}),
    setState: () => {},
  });

  openidea.onMessage((text) => {
    let msg;
    try { msg = JSON.parse(text); } catch { return; }
    // Rust manager messages are VSC-shaped already; forward them unchanged.
    if (msg.type) toPanel(msg);
  });
})();
